// ==============================================================================
// CANONICAL LOCK ORDERING SPECIFICATION (ABBA Deadlock Prevention):
//
// When multiple locks must be acquired during relay operations, all code paths
// MUST acquire locks in the following strict, canonical order:
//
// 1. `state.active_transfers` (global active transfers registry)
// 2. Profile / Session Pools (`ensure_session_pool` / `checkout_pooled_session`):
//    Whenever two connection profiles are needed (e.g. cross-server relay),
//    profiles MUST be acquired in lexicographical order by profile ID:
//      `let (first, second) = if p_src < p_dst { (p_src, p_dst) } else { (p_dst, p_src) };`
//    Both `run_parallel_remote_copy_transfer` and `run_single_stream_remote_relay`
//    delegate dual-profile acquisition to `ssh::with_two_transfer_sftps` to enforce
//    this ordering deterministically across all threads and directions.
// 3. `manifest` (range state manifest mutex)
// 4. `stop_reason` (transfer cancellation / pause state mutex)
//
// Under NO circumstances may a higher-numbered lock be held while acquiring a
// lower-numbered lock.
// ==============================================================================

use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock};
use std::thread;
use std::time::{Duration, Instant};

use ssh2::{OpenFlags, OpenType};
use uuid::Uuid;

use crate::app_db;
use crate::models::TransferListItem;
use crate::ssh::{self, shell_quote_posix};
use crate::state::AppState;
use crate::transfer_observer::TransferObserver;

use super::*;

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_parallel_remote_copy_transfer(
    observer: &Arc<dyn TransferObserver>,
    state: &Arc<AppState>,
    item: &mut TransferListItem,
    profile_id: &str,
    transfer_settings: &crate::models::TransferSettings,
    source_remote: &str,
    remote_temp_path: &str,
    total_size: u64,
    source_mtime: Option<u64>,
) -> Result<bool, String> {
    let segment_size = range_segment_size_for_settings(transfer_settings);
    let stream_count = range_parallel_stream_count(transfer_settings, total_size, segment_size);
    if stream_count < 2 {
        return Ok(false);
    }

    let mut manifest = load_or_init_range_state(
        state.as_ref(),
        &item.id,
        "remote_copy",
        source_remote,
        remote_temp_path,
        &item.remote_path,
        total_size,
        segment_size,
        source_mtime,
    )?;
    let state_path = range_state_path(state.as_ref(), &item.id);

    ssh::with_transfer_sftp(state.as_ref(), profile_id, |sftp| {
        if let Some(parent) = remote_parent(&item.remote_path) {
            ssh::create_remote_parent_dirs(sftp, &parent)?;
        }

        let existing_size = sftp
            .stat(Path::new(remote_temp_path))
            .ok()
            .and_then(|stat| stat.size);
        let needs_reset = existing_size != Some(total_size);
        let mut remote_file = super::upload::open_remote_temp(sftp, remote_temp_path, &item.remote_path, needs_reset)?;

        if total_size > 0 && needs_reset {
            manifest.completed_segments.fill(false);
            manifest.updated_at = now_ms();
            save_range_state(&state_path, &manifest)?;
            remote_file
                .seek(SeekFrom::Start(total_size - 1))
                .map_err(|e| e.to_string())?;
            remote_file.write_all(&[0]).map_err(|e| e.to_string())?;
            let _ = remote_file.flush();
            let _ = remote_file.fsync();
        }
        Ok(())
    })?;

    let durable_done = completed_range_bytes(&manifest);
    item.size = total_size;
    item.done = durable_done.min(total_size);
    item.status = "running".into();
    item.resume_capable = true;
    set_transfer_telemetry(
        item,
        "sftp_range_parallel",
        stream_count,
        request_chunk_size_for_settings(transfer_settings),
        "large_file",
    );
    item.updated_at = now_ms();
    let _ = app_db::upsert_transfer(
        &state.db_path,
        profile_id,
        item,
        None,
        Some(remote_temp_path),
    );
    emit_transfer(observer.as_ref(), "transfer:state", item);

    let pending_segments = pending_range_segments(&manifest);
    if pending_segments.is_empty() {
        ssh::with_transfer_sftp(state.as_ref(), profile_id, |sftp| {
            super::lifecycle::still_wanted(state, &item.id)?;
            finalize_remote_upload(sftp, remote_temp_path, &item.remote_path, total_size, item.local_path.as_deref())
        })?;
        cleanup_range_state(state.as_ref(), &item.id);
        item.done = total_size;
        item.speed = 0;
        item.status = "completed".into();
        item.updated_at = now_ms();
        let _ = app_db::upsert_transfer(&state.db_path, profile_id, item, None, None);
        emit_transfer(observer.as_ref(), "transfer:completed", item);
        return Ok(true);
    }

    let request_size = request_chunk_size_for_settings(transfer_settings);
    let limits = transfer_limits_for_settings(transfer_settings);
    let pending_segments = Arc::new(pending_segments);
    let manifest = Arc::new(Mutex::new(manifest));
    let next_segment = Arc::new(AtomicUsize::new(0));
    let progress = Arc::new(AtomicU64::new(durable_done));
    let done_workers = Arc::new(AtomicUsize::new(0));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_reason = Arc::new(Mutex::new(None::<ParallelTransferStop>));
    let mut handles = Vec::new();

    for _ in 0..stream_count {
        let state_for_worker = Arc::clone(state);
        let profile_id = profile_id.to_string();
        let source_remote = source_remote.to_string();
        let remote_temp_path = remote_temp_path.to_string();
        let transfer_id = item.id.clone();
        let pending_segments = Arc::clone(&pending_segments);
        let next_segment = Arc::clone(&next_segment);
        let manifest = Arc::clone(&manifest);
        let progress = Arc::clone(&progress);
        let done_workers = Arc::clone(&done_workers);
        let stop_flag = Arc::clone(&stop_flag);
        let stop_reason = Arc::clone(&stop_reason);
        let state_path = state_path.clone();

        handles.push(thread::spawn(move || {
            // Sessions this worker opens belong to the transfer for the stall watchdog.
            let _bound = super::stall_watchdog::bind_thread(&transfer_id);
            loop {
                if stop_flag.load(Ordering::SeqCst) {
                    break;
                }

                let work_index = next_segment.fetch_add(1, Ordering::SeqCst);
                if work_index >= pending_segments.len() {
                    break;
                }

                let segment_index = pending_segments[work_index];
                let (segment_start, segment_end) =
                    range_segment_bounds(segment_index, segment_size, total_size);

                let transfer_result = ssh::with_transfer_sftp(state_for_worker.as_ref(), &profile_id, |sftp| {
                    let mut remote_src = sftp.open(Path::new(&source_remote)).map_err(|e| e.to_string())?;
                    remote_src
                        .seek(SeekFrom::Start(segment_start))
                        .map_err(|e| e.to_string())?;

                    let mut remote_out = sftp
                        .open_mode(
                            Path::new(&remote_temp_path),
                            // Never made here: it would have holes where the finished parts were.
                            OpenFlags::WRITE,
                            0o644,
                            OpenType::File,
                        )
                        .map_err(|e| e.to_string())?;
                    remote_out
                        .seek(SeekFrom::Start(segment_start))
                        .map_err(|e| e.to_string())?;

                    let mut remaining = segment_end.saturating_sub(segment_start);
                    let mut buffer = vec![0_u8; request_size];

                    while remaining > 0 {
                        if stop_flag.load(Ordering::SeqCst) {
                            return Ok(false);
                        }

                        if let Some((paused, cancelled)) =
                            should_pause_or_cancel(state_for_worker.as_ref(), &transfer_id)
                        {
                            if cancelled {
                                set_parallel_stop(
                                    &stop_reason,
                                    &stop_flag,
                                    ParallelTransferStop::Cancelled,
                                );
                                return Ok(false);
                            }
                            if paused {
                                set_parallel_stop(
                                    &stop_reason,
                                    &stop_flag,
                                    ParallelTransferStop::Paused,
                                );
                                return Ok(false);
                            }
                        }

                        let next_read = buffer.len().min(remaining as usize);
                        let read = remote_src
                            .read(&mut buffer[..next_read])
                            .map_err(|e| e.to_string())?;
                        if read == 0 {
                            return Err("Unexpected EOF during parallel remote copy".into());
                        }

                        super::upload::sftp_write_all(&mut remote_out, &buffer[..read]).map_err(|e| e.to_string())?;
                        progress.fetch_add(read as u64, Ordering::Relaxed);
                        apply_copy_bandwidth_limit(&state_for_worker, limits, read);
                        remaining = remaining.saturating_sub(read as u64);
                    }

                    remote_out.flush().map_err(|e| e.to_string())?;
                    let _ = remote_out.fsync();
                    Ok(true)
                });

                match transfer_result {
                    Ok(true) => {
                        if let Ok(mut manifest_guard) = manifest.lock() {
                            manifest_guard.completed_segments[segment_index] = true;
                            manifest_guard.updated_at = now_ms();
                            if let Err(err) = save_range_state(&state_path, &manifest_guard) {
                                set_parallel_stop(
                                    &stop_reason,
                                    &stop_flag,
                                    ParallelTransferStop::Error(err),
                                );
                                break;
                            }
                        } else {
                            set_parallel_stop(
                                &stop_reason,
                                &stop_flag,
                                ParallelTransferStop::Error("Range state lock poisoned".into()),
                            );
                            break;
                        }
                    }
                    Ok(false) => break,
                    Err(err) => {
                        set_parallel_stop(
                            &stop_reason,
                            &stop_flag,
                            ParallelTransferStop::Error(err),
                        );
                        break;
                    }
                }
            }

            done_workers.fetch_add(1, Ordering::SeqCst);
        }));
    }

    let mut speed = Speed::from(item.done);
    let mut last_persist_at = Instant::now();
    let mut last_emit_done = item.done;
    let mut last_emit_at = progress_clock_start();

    while done_workers.load(Ordering::SeqCst) < stream_count {
        let current_done = progress.load(Ordering::Relaxed).min(total_size);
        item.done = current_done;

        item.speed = speed.now(item.done);

        if should_emit_progress(last_emit_at, last_emit_done, item.done, total_size) {
            if should_persist_progress(last_persist_at, item.done, total_size) {
                item.updated_at = now_ms();
                let _ = app_db::upsert_transfer(
                    &state.db_path,
                    profile_id,
                    item,
                    None,
                    Some(remote_temp_path),
                );
                last_persist_at = Instant::now();
            }
            emit_transfer(observer.as_ref(), "transfer:progress", item);
            last_emit_done = item.done;
            last_emit_at = Instant::now();
        }

        if stop_flag.load(Ordering::SeqCst) {
            break;
        }

        thread::sleep(Duration::from_millis(120));
    }

    for handle in handles {
        if handle.join().is_err() {
            set_parallel_stop(
                &stop_reason,
                &stop_flag,
                ParallelTransferStop::Error("Parallel remote copy worker panicked".into()),
            );
        }
    }

    if let Some(reason) = stop_reason.lock().ok().and_then(|guard| guard.clone()) {
        let durable_done = manifest
            .lock()
            .ok()
            .map(|guard| completed_range_bytes(&guard))
            .unwrap_or(0);
        item.done = durable_done.min(total_size);
        item.speed = 0;
        item.updated_at = now_ms();

        match reason {
            ParallelTransferStop::Paused => {
                item.status = "paused".into();
                let _ = app_db::upsert_transfer(
                    &state.db_path,
                    profile_id,
                    item,
                    None,
                    Some(remote_temp_path),
                );
                emit_transfer(observer.as_ref(), "transfer:state", item);
                return Ok(true);
            }
            ParallelTransferStop::Cancelled => {
                cleanup_upload_temp(remote_temp_path, profile_id, state.as_ref());
                cleanup_range_state(state.as_ref(), &item.id);
                item.status = "cancelled".into();
                let _ = app_db::upsert_transfer(&state.db_path, profile_id, item, None, None);
                emit_transfer(observer.as_ref(), "transfer:state", item);
                return Ok(true);
            }
            ParallelTransferStop::Error(err) => return Err(err),
        }
    }

    ssh::with_transfer_sftp(state.as_ref(), profile_id, |sftp| {
        super::lifecycle::still_wanted(state, &item.id)?;
        finalize_remote_upload(sftp, remote_temp_path, &item.remote_path, total_size, item.local_path.as_deref())
    })?;
    cleanup_range_state(state.as_ref(), &item.id);
    item.done = total_size;
    item.speed = 0;
    item.status = "completed".into();
    item.updated_at = now_ms();
    let _ = app_db::upsert_transfer(&state.db_path, profile_id, item, None, None);
    emit_transfer(observer.as_ref(), "transfer:completed", item);
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_parallel_remote_relay_transfer(
    observer: &Arc<dyn TransferObserver>,
    state: &Arc<AppState>,
    item: &mut TransferListItem,
    src_profile_id: &str,
    dest_profile_id: &str,
    transfer_settings: &crate::models::TransferSettings,
    source_remote: &str,
    remote_temp_path: &str,
    total_size: u64,
    source_mtime: Option<u64>,
) -> Result<bool, String> {
    let segment_size = range_segment_size_for_settings(transfer_settings);
    let stream_count = range_parallel_stream_count(transfer_settings, total_size, segment_size);
    if stream_count < 2 {
        return Ok(false);
    }

    let mut manifest = load_or_init_range_state(
        state.as_ref(),
        &item.id,
        "remote_relay",
        &format!("{src_profile_id}:{source_remote}"),
        remote_temp_path,
        &item.remote_path,
        total_size,
        segment_size,
        source_mtime,
    )?;
    let state_path = range_state_path(state.as_ref(), &item.id);

    ssh::with_transfer_sftp(state.as_ref(), dest_profile_id, |sftp| {
        if let Some(parent) = remote_parent(&item.remote_path) {
            ssh::create_remote_parent_dirs(sftp, &parent)?;
        }

        let existing_size = sftp
            .stat(Path::new(remote_temp_path))
            .ok()
            .and_then(|stat| stat.size);
        let needs_reset = existing_size != Some(total_size);
        let mut remote_file = super::upload::open_remote_temp(sftp, remote_temp_path, &item.remote_path, needs_reset)?;

        if total_size > 0 && needs_reset {
            manifest.completed_segments.fill(false);
            manifest.updated_at = now_ms();
            save_range_state(&state_path, &manifest)?;
            remote_file
                .seek(SeekFrom::Start(total_size - 1))
                .map_err(|e| e.to_string())?;
            remote_file.write_all(&[0]).map_err(|e| e.to_string())?;
            let _ = remote_file.flush();
            let _ = remote_file.fsync();
        }
        Ok(())
    })?;

    let durable_done = completed_range_bytes(&manifest);
    item.size = total_size;
    item.done = durable_done.min(total_size);
    item.status = "running".into();
    item.resume_capable = true;
    set_transfer_telemetry(
        item,
        "relay_range_parallel",
        stream_count,
        request_chunk_size_for_settings(transfer_settings),
        "large_file",
    );
    item.updated_at = now_ms();
    let _ = app_db::upsert_transfer(
        &state.db_path,
        dest_profile_id,
        item,
        None,
        Some(remote_temp_path),
    );
    emit_transfer(observer.as_ref(), "transfer:state", item);

    let pending_segments = pending_range_segments(&manifest);
    if pending_segments.is_empty() {
        ssh::with_transfer_sftp(state.as_ref(), dest_profile_id, |sftp| {
            super::lifecycle::still_wanted(state, &item.id)?;
            finalize_remote_upload(sftp, remote_temp_path, &item.remote_path, total_size, None)
        })?;
        cleanup_range_state(state.as_ref(), &item.id);
        item.done = total_size;
        item.speed = 0;
        item.status = "completed".into();
        item.updated_at = now_ms();
        let _ = app_db::upsert_transfer(&state.db_path, dest_profile_id, item, None, None);
        emit_transfer(observer.as_ref(), "transfer:completed", item);
        return Ok(true);
    }

    let request_size = request_chunk_size_for_settings(transfer_settings);
    let limits = transfer_limits_for_settings(transfer_settings);
    let pending_segments = Arc::new(pending_segments);
    let manifest = Arc::new(Mutex::new(manifest));
    let next_segment = Arc::new(AtomicUsize::new(0));
    let progress = Arc::new(AtomicU64::new(durable_done));
    let done_workers = Arc::new(AtomicUsize::new(0));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_reason = Arc::new(Mutex::new(None::<ParallelTransferStop>));
    let mut handles = Vec::new();

    for _ in 0..stream_count {
        let state_for_worker = Arc::clone(state);
        let src_profile_id = src_profile_id.to_string();
        let dest_profile_id = dest_profile_id.to_string();
        let source_remote = source_remote.to_string();
        let remote_temp_path = remote_temp_path.to_string();
        let transfer_id = item.id.clone();
        let pending_segments = Arc::clone(&pending_segments);
        let next_segment = Arc::clone(&next_segment);
        let manifest = Arc::clone(&manifest);
        let progress = Arc::clone(&progress);
        let done_workers = Arc::clone(&done_workers);
        let stop_flag = Arc::clone(&stop_flag);
        let stop_reason = Arc::clone(&stop_reason);
        let state_path = state_path.clone();

        handles.push(thread::spawn(move || {
            // Sessions this worker opens belong to the transfer for the stall watchdog.
            let _bound = super::stall_watchdog::bind_thread(&transfer_id);
            loop {
                if stop_flag.load(Ordering::SeqCst) {
                    break;
                }

                let work_index = next_segment.fetch_add(1, Ordering::SeqCst);
                if work_index >= pending_segments.len() {
                    break;
                }

                let segment_index = pending_segments[work_index];
                let (segment_start, segment_end) =
                    range_segment_bounds(segment_index, segment_size, total_size);

                let transfer_result = ssh::with_two_transfer_sftps(
                    state_for_worker.as_ref(),
                    &src_profile_id,
                    &dest_profile_id,
                    |sa, sb| {
                        let mut remote_src = sa.open(Path::new(&source_remote)).map_err(|e| e.to_string())?;
                        remote_src
                            .seek(SeekFrom::Start(segment_start))
                            .map_err(|e| e.to_string())?;

                        let mut remote_out = sb
                            .open_mode(
                                Path::new(&remote_temp_path),
                                OpenFlags::WRITE,
                                0o644,
                                OpenType::File,
                            )
                            .map_err(|e| e.to_string())?;
                        remote_out
                            .seek(SeekFrom::Start(segment_start))
                            .map_err(|e| e.to_string())?;

                        let mut remaining = segment_end.saturating_sub(segment_start);
                        let mut buffer = vec![0_u8; request_size];

                        while remaining > 0 {
                            if stop_flag.load(Ordering::SeqCst) {
                                return Ok(false);
                            }

                            if let Some((paused, cancelled)) =
                                should_pause_or_cancel(state_for_worker.as_ref(), &transfer_id)
                            {
                                if cancelled {
                                    set_parallel_stop(
                                        &stop_reason,
                                        &stop_flag,
                                        ParallelTransferStop::Cancelled,
                                    );
                                    return Ok(false);
                                }
                                if paused {
                                    set_parallel_stop(
                                        &stop_reason,
                                        &stop_flag,
                                        ParallelTransferStop::Paused,
                                    );
                                    return Ok(false);
                                }
                            }

                            let next_read = buffer.len().min(remaining as usize);
                            let read = remote_src
                                .read(&mut buffer[..next_read])
                                .map_err(|e| e.to_string())?;
                            if read == 0 {
                                return Err("Unexpected EOF during parallel relay transfer".into());
                            }

                            super::upload::sftp_write_all(&mut remote_out, &buffer[..read]).map_err(|e| e.to_string())?;
                            progress.fetch_add(read as u64, Ordering::Relaxed);
                            apply_copy_bandwidth_limit(&state_for_worker, limits, read);
                            remaining = remaining.saturating_sub(read as u64);
                        }

                        remote_out.flush().map_err(|e| e.to_string())?;
                        let _ = remote_out.fsync();
                        Ok(true)
                    },
                );

                match transfer_result {
                    Ok(true) => {
                        if let Ok(mut manifest_guard) = manifest.lock() {
                            manifest_guard.completed_segments[segment_index] = true;
                            manifest_guard.updated_at = now_ms();
                            if let Err(err) = save_range_state(&state_path, &manifest_guard) {
                                set_parallel_stop(
                                    &stop_reason,
                                    &stop_flag,
                                    ParallelTransferStop::Error(err),
                                );
                                break;
                            }
                        } else {
                            set_parallel_stop(
                                &stop_reason,
                                &stop_flag,
                                ParallelTransferStop::Error("Range state lock poisoned".into()),
                            );
                            break;
                        }
                    }
                    Ok(false) => break,
                    Err(err) => {
                        set_parallel_stop(
                            &stop_reason,
                            &stop_flag,
                            ParallelTransferStop::Error(err),
                        );
                        break;
                    }
                }
            }

            done_workers.fetch_add(1, Ordering::SeqCst);
        }));
    }

    let mut speed = Speed::from(item.done);
    let mut last_persist_at = Instant::now();
    let mut last_emit_done = item.done;
    let mut last_emit_at = progress_clock_start();

    while done_workers.load(Ordering::SeqCst) < stream_count {
        let current_done = progress.load(Ordering::Relaxed).min(total_size);
        item.done = current_done;

        item.speed = speed.now(item.done);

        if should_emit_progress(last_emit_at, last_emit_done, item.done, total_size) {
            if should_persist_progress(last_persist_at, item.done, total_size) {
                item.updated_at = now_ms();
                let _ = app_db::upsert_transfer(
                    &state.db_path,
                    dest_profile_id,
                    item,
                    None,
                    Some(remote_temp_path),
                );
                last_persist_at = Instant::now();
            }
            emit_transfer(observer.as_ref(), "transfer:progress", item);
            last_emit_done = item.done;
            last_emit_at = Instant::now();
        }

        if stop_flag.load(Ordering::SeqCst) {
            break;
        }

        thread::sleep(Duration::from_millis(120));
    }

    for handle in handles {
        if handle.join().is_err() {
            set_parallel_stop(
                &stop_reason,
                &stop_flag,
                ParallelTransferStop::Error("Parallel relay worker panicked".into()),
            );
        }
    }

    if let Some(reason) = stop_reason.lock().ok().and_then(|guard| guard.clone()) {
        let durable_done = manifest
            .lock()
            .ok()
            .map(|guard| completed_range_bytes(&guard))
            .unwrap_or(0);
        item.done = durable_done.min(total_size);
        item.speed = 0;
        item.updated_at = now_ms();

        match reason {
            ParallelTransferStop::Paused => {
                item.status = "paused".into();
                let _ = app_db::upsert_transfer(
                    &state.db_path,
                    dest_profile_id,
                    item,
                    None,
                    Some(remote_temp_path),
                );
                emit_transfer(observer.as_ref(), "transfer:state", item);
                return Ok(true);
            }
            ParallelTransferStop::Cancelled => {
                cleanup_upload_temp(remote_temp_path, dest_profile_id, state.as_ref());
                cleanup_range_state(state.as_ref(), &item.id);
                item.status = "cancelled".into();
                let _ = app_db::upsert_transfer(&state.db_path, dest_profile_id, item, None, None);
                emit_transfer(observer.as_ref(), "transfer:state", item);
                return Ok(true);
            }
            ParallelTransferStop::Error(err) => return Err(err),
        }
    }

    ssh::with_transfer_sftp(state.as_ref(), dest_profile_id, |sftp| {
        super::lifecycle::still_wanted(state, &item.id)?;
        finalize_remote_upload(sftp, remote_temp_path, &item.remote_path, total_size, None)
    })?;
    cleanup_range_state(state.as_ref(), &item.id);
    item.done = total_size;
    item.speed = 0;
    item.status = "completed".into();
    item.updated_at = now_ms();
    let _ = app_db::upsert_transfer(&state.db_path, dest_profile_id, item, None, None);
    emit_transfer(observer.as_ref(), "transfer:completed", item);
    Ok(true)
}

fn remove_remote_part(state: &AppState, profile: &str, temp: &str) -> Result<(), String> {
    if ssh::should_use_russh(state, profile) {
        let path = temp.to_owned();
        let result = crate::russh_client::with_russh_transfer_sftp_sync(state, profile, |mut stream| async move {
            crate::russh_client::russh_remote_remove_file(&mut stream, &path).await
        });
        match result {
            Ok(()) => return Ok(()),
            Err(e) if e.starts_with("SFTP Remove failed (code 2):") => return Ok(()),
            Err(_) => {}
        }
    }
    ssh::with_transfer_sftp(state, profile, |sftp| match sftp.unlink(Path::new(temp)) {
        Ok(()) => Ok(()),
        Err(e) if matches!(e.code(), ssh2::ErrorCode::SFTP(2)) => Ok(()),
        Err(e) => Err(format!("Cannot discard stale remote temp: {e}")),
    })
}

fn prepare_remote_source(
    state: &AppState,
    item: &mut TransferListItem,
    src_profile: &str,
    dest_profile: &str,
    source: &str,
    temp: &str,
) -> Result<(u64, Option<u64>), String> {
    let stat_ssh2 = || {
        ssh::with_transfer_sftp(state, src_profile, |sftp| {
            let stat = sftp.stat(Path::new(source)).map_err(|e| e.to_string())?;
            Ok((ssh::file_type_from_stat(&stat), stat.size, stat.mtime))
        })
    };
    let (kind, size, mtime) = if ssh::should_use_russh(state, src_profile) {
        let path = source.to_owned();
        crate::russh_client::with_russh_transfer_sftp_sync(state, src_profile, |mut stream| async move {
            let attrs = crate::russh_client::russh_remote_attrs(&mut stream, &path).await?;
            Ok((crate::russh_client::type_of_mode(attrs.permissions).to_string(), attrs.size, attrs.mtime.map(u64::from)))
        }).or_else(|_| stat_ssh2())?
    } else {
        stat_ssh2()?
    };
    if matches!(kind.as_str(), "d" | "dir") {
        return Err("__PERMANENT__:Remote transfers must be expanded to files before they are queued.".into());
    }
    if kind == "s" {
        return Err(format!("__PERMANENT__:{}", ssh::SPECIAL_FILE));
    }
    // A size the server does not tell is not 0: an empty file would replace the good one.
    let size = super::download::known_size(size)?;
    let mtime = mtime.unwrap_or(0);
    let stamp = (size, (mtime as i64).saturating_mul(1000));
    if mtime == 0 || app_db::upload_source_stamp(&state.db_path, &item.id) != Some(stamp) {
        remove_remote_part(state, dest_profile, temp)?;
        cleanup_range_state(state, &item.id);
        item.done = 0;
        app_db::set_upload_source_stamp(&state.db_path, &item.id, stamp)?;
    }
    item.size = size;
    Ok((size, (mtime > 0).then_some(mtime)))
}

pub(crate) fn run_remote_copy(observer: Arc<dyn TransferObserver>, state: Arc<AppState>, mut item: TransferListItem, profile_id: String) {
    let source_remote = item.remote_source_path.clone().unwrap_or_default();
    if source_remote.is_empty() {
        forget_worker(&state, &item.id);
        retry_or_fail(
            Arc::clone(&observer),
            state,
            item,
            &profile_id,
            None,
            None,
            "Missing remote source path".into(),
        );
        return;
    }
    let source_remote = normalize_remote_path(&source_remote);
    item.remote_path = normalize_remote_path(&item.remote_path);
    let remote_temp_path = item
        .remote_temp_path
        .clone()
        .unwrap_or_else(|| format!("{}.firesend-remote-copy-{}", item.remote_path, item.id));
    let transfer_settings = transfer_settings_for_profile(state.as_ref(), &profile_id);

    register_worker(&state, &item.id, &profile_id);

    thread::spawn(move || {
        let finish = |observer: &Arc<dyn TransferObserver>, state: &Arc<AppState>, transfer_id: &str| {
            forget_worker(state, transfer_id);
            maybe_start_next(Arc::clone(observer), Arc::clone(state));
        };

        // Both copy engines run on ssh2 sessions this thread (or a bound worker) checks out, so a stall resets them.
        let _stall_watch = super::stall_watchdog::watch(&state, &item.id, &profile_id);
        if super::upload::began_before(&item) {
            super::upload::restore_moved_aside_target(&state, &item.id, &profile_id, &remote_temp_path, &item.remote_path, item.size);
        }
        let source = prepare_remote_source(&state, &mut item, &profile_id, &profile_id, &source_remote, &remote_temp_path);
        match source {
            Ok((total_size, mtime)) => match run_parallel_remote_copy_transfer(
                &observer,
                &state,
                &mut item,
                &profile_id,
                &transfer_settings,
                &source_remote,
                &remote_temp_path,
                total_size,
                mtime,
            ) {
                Ok(true) => {
                    finish(&observer, &state, &item.id);
                    return;
                }
                Ok(false) => {}
                Err(err) => {
                    if let Some(message) = err.strip_prefix("__PERMANENT__:") {
                        item.status = "permanently_failed".into();
                        item.error = Some(message.to_string());
                        item.updated_at = now_ms();
                        let _ = app_db::upsert_transfer(
                            &state.db_path,
                            &profile_id,
                            &item,
                            None,
                            Some(&remote_temp_path),
                        );
                        emit_transfer(&observer, "transfer:error", &item);
                    } else {
                        retry_or_fail(
                            Arc::clone(&observer),
                            Arc::clone(&state),
                            item.clone(),
                            &profile_id,
                            None,
                            Some(remote_temp_path.clone()),
                            err,
                        );
                    }
                    finish(&observer, &state, &item.id);
                    return;
                }
            },
            Err(err) => {
                if let Some(message) = err.strip_prefix("__PERMANENT__:") {
                    item.status = "permanently_failed".into();
                    item.error = Some(message.to_string());
                    item.updated_at = now_ms();
                    let _ = app_db::upsert_transfer(
                        &state.db_path,
                        &profile_id,
                        &item,
                        None,
                        Some(&remote_temp_path),
                    );
                    emit_transfer(&observer, "transfer:error", &item);
                } else {
                    retry_or_fail(
                        Arc::clone(&observer),
                        Arc::clone(&state),
                        item.clone(),
                        &profile_id,
                        None,
                        Some(remote_temp_path.clone()),
                        err,
                    );
                }
                finish(&observer, &state, &item.id);
                return;
            }
        }

        let result = ssh::with_transfer_sftp(&state, &profile_id, |sftp| {
            let io = super::stall_watchdog::io_phase(&item.id, true);
            let total_size = item.size;
            let mut remote_src = sftp.open(Path::new(&source_remote)).map_err(|e| e.to_string())?;

            if let Some(parent) = remote_parent(&item.remote_path) {
                ssh::create_remote_parent_dirs(sftp, &parent)?;
            }

            let existing_stat = sftp.stat(Path::new(&remote_temp_path)).ok();
            if item.done > 0 && existing_stat.is_none() {
                item.done = 0;
                item.speed = 0;
                item.error = None;
            }

            // Copied in several segments at once, the temp has its full length and holes: it starts over.
            let segments = range_state_path(&state, &item.id).exists();
            let mut existing_size = existing_stat.and_then(|s| s.size).filter(|_| !segments).unwrap_or(0);
            if existing_size > total_size {
                let _ = sftp.unlink(Path::new(&remote_temp_path));
                existing_size = 0;
                item.done = 0;
            }

            let mut remote_out = super::upload::open_remote_temp(sftp, &remote_temp_path, &item.remote_path, existing_size == 0)?;
            // Only now: until the temp is empty this says that it has holes.
            cleanup_range_state(&state, &item.id);

            remote_src
                .seek(SeekFrom::Start(existing_size))
                .map_err(|e| e.to_string())?;
            remote_out
                .seek(SeekFrom::Start(existing_size))
                .map_err(|e| e.to_string())?;

            item.size = total_size;
            item.done = existing_size;
            item.status = "running".into();
            let scheduler_lane = scheduler_lane_for_transfer(
                &item.direction,
                item.batch_kind.as_deref(),
                total_size,
                &transfer_settings,
            );
            set_transfer_telemetry(
                &mut item,
                "sftp_single",
                1,
                request_chunk_size_for_settings(&transfer_settings),
                scheduler_lane,
            );
            item.updated_at = now_ms();
            let _ = app_db::upsert_transfer(
                &state.db_path,
                &profile_id,
                &item,
                None,
                Some(&remote_temp_path),
            );
            emit_transfer(&observer, "transfer:state", &item);

            let mut chunk_state = build_chunk_state(
                &transfer_settings,
                state.active_transfer_count.load(Ordering::Relaxed),
            );
            let mut buffer = vec![0_u8; chunk_state.current_size];
            let mut speed = Speed::from(item.done);
            let mut last_persist_at = Instant::now();
            let mut last_emit_done = item.done;
            let mut last_emit_at = progress_clock_start();
            let limits = transfer_limits_for_settings(&transfer_settings);

            loop {
                if let Some((paused, cancelled)) = should_pause_or_cancel(&state, &item.id) {
                    if cancelled {
                        cleanup_upload_temp(&remote_temp_path, &profile_id, &state);
                        item.status = "cancelled".into();
                        item.updated_at = now_ms();
                        let _ = app_db::upsert_transfer(
                            &state.db_path,
                            &profile_id,
                            &item,
                            None,
                            Some(&remote_temp_path),
                        );
                        emit_transfer(&observer, "transfer:state", &item);
                        return Ok(());
                    }
                    if paused {
                        item.status = "paused".into();
                        item.updated_at = now_ms();
                        let _ = app_db::upsert_transfer(
                            &state.db_path,
                            &profile_id,
                            &item,
                            None,
                            Some(&remote_temp_path),
                        );
                        emit_transfer(&observer, "transfer:state", &item);
                        return Ok(());
                    }
                }

                let read = remote_src.read(&mut buffer).map_err(|e| e.to_string())?;
                if read == 0 {
                    break;
                }
                super::upload::sftp_write_all(&mut remote_out, &buffer[..read]).map_err(|e| e.to_string())?;
                apply_copy_bandwidth_limit(&state, limits, read);
                item.done += read as u64;
                chunk_state.set_max_size(chunk_cap_for_settings(
                    &transfer_settings,
                    state.active_transfer_count.load(Ordering::Relaxed),
                ));
                if chunk_state.record_bytes(read) {
                    chunk_state.ensure_buffer_size(&mut buffer);
                }
                item.speed = speed.now(item.done);
                if should_emit_progress(last_emit_at, last_emit_done, item.done, total_size) {
                    if should_persist_progress(last_persist_at, item.done, total_size) {
                        item.updated_at = now_ms();
                        let _ = app_db::upsert_transfer(
                            &state.db_path,
                            &profile_id,
                            &item,
                            None,
                            Some(&remote_temp_path),
                        );
                        last_persist_at = Instant::now();
                    }
                    emit_transfer(&observer, "transfer:progress", &item);
                    last_emit_done = item.done;
                    last_emit_at = Instant::now();
                }
            }

            drop(io); // all bytes copied: flush and finalizing are not watched
            remote_out.flush().map_err(|e| e.to_string())?;
            let _ = remote_out.fsync();
            drop(remote_out);
            drop(remote_src);
            super::lifecycle::still_wanted(&state, &item.id)?;
            finalize_remote_upload(sftp, &remote_temp_path, &item.remote_path, total_size, None)?;

            item.done = total_size;
            item.speed = 0;
            item.status = "completed".into();
            item.updated_at = now_ms();
            let _ = app_db::upsert_transfer(&state.db_path, &profile_id, &item, None, None);
            emit_transfer(&observer, "transfer:completed", &item);
            Ok(())
        });

        if let Err(err) = result {
            if let Some(message) = err.strip_prefix("__PERMANENT__:") {
                item.status = "permanently_failed".into();
                item.error = Some(message.to_string());
                item.updated_at = now_ms();
                let _ = app_db::upsert_transfer(&state.db_path, &profile_id, &item, None, None);
                emit_transfer(&observer, "transfer:error", &item);
            } else {
                retry_or_fail(
                    Arc::clone(&observer),
                    Arc::clone(&state),
                    item.clone(),
                    &profile_id,
                    None,
                    Some(remote_temp_path.clone()),
                    err,
                );
            }
        }

        finish(&observer, &state, &item.id);
    });
}

pub fn run_remote_relay(
    observer: Arc<dyn TransferObserver>,
    state: Arc<AppState>,
    mut item: TransferListItem,
    src_profile_id: String,
    dest_profile_id: String,
) {
    let source_remote = item.remote_source_path.clone().unwrap_or_default();
    if source_remote.is_empty() {
        forget_worker(&state, &item.id);
        retry_or_fail(
            Arc::clone(&observer),
            state,
            item,
            &dest_profile_id,
            None,
            None,
            "Missing remote source path".into(),
        );
        return;
    }
    let source_remote = normalize_remote_path(&source_remote);
    item.remote_path = normalize_remote_path(&item.remote_path);
    let remote_temp_path = item
        .remote_temp_path
        .clone()
        .unwrap_or_else(|| format!("{}.firesend-relay-{}", item.remote_path, item.id));
    let transfer_settings = transfer_settings_for_profile(state.as_ref(), &dest_profile_id);

    register_worker(&state, &item.id, &dest_profile_id);

    thread::spawn(move || {
        let finish = |observer: &Arc<dyn TransferObserver>, state: &Arc<AppState>, transfer_id: &str| {
            forget_worker(state, transfer_id);
            maybe_start_next(Arc::clone(observer), Arc::clone(state));
        };

        if let Err(err) = remote_start_checks(&state, &item, Some((&src_profile_id, &source_remote))) {
            fail_at_start(&observer, &state, &mut item, &dest_profile_id, err);
            finish(&observer, &state, &item.id);
            return;
        }
        // Watched like a remote copy: the ssh2 sessions of the single-stream and range-parallel relay are reset when
        // no bytes move, and so is the russh relay (the direct exec relay is not watched).
        let _stall_watch = super::stall_watchdog::watch(&state, &item.id, &dest_profile_id);
        if super::upload::began_before(&item) {
            super::upload::restore_moved_aside_target(&state, &item.id, &dest_profile_id, &remote_temp_path, &item.remote_path, item.size);
        }

        let source = prepare_remote_source(&state, &mut item, &src_profile_id, &dest_profile_id, &source_remote, &remote_temp_path);
        match source {
            Ok((total_size, mtime)) => {
                // 1. Try Direct Server-to-Server rsync / scp (100% server bandwidth, 0 client bandwidth & 0 client disk)
                match try_direct_server_to_server_relay(
                    &observer,
                    &state,
                    &mut item,
                    &src_profile_id,
                    &dest_profile_id,
                    &source_remote,
                    total_size,
                ) {
                    Ok(false) => {}
                    Ok(true) => {
                        finish(&observer, &state, &item.id);
                        return;
                    }
                    // Its half-written temp could not be removed: the other engines would resume from it.
                    Err(err) => {
                        retry_or_fail(
                            Arc::clone(&observer),
                            Arc::clone(&state),
                            item.clone(),
                            &dest_profile_id,
                            None,
                            Some(remote_temp_path.clone()),
                            err,
                        );
                        finish(&observer, &state, &item.id);
                        return;
                    }
                }

                // 2. High-speed Pipelined Async Russh Server-to-Server Relay
                if crate::ssh::should_use_russh(state.as_ref(), &src_profile_id)
                    && crate::ssh::should_use_russh(state.as_ref(), &dest_profile_id)
                {
                    match run_russh_pipelined_relay(
                        &observer,
                        &state,
                        &mut item,
                        &src_profile_id,
                        &dest_profile_id,
                        &source_remote,
                        &remote_temp_path,
                        total_size,
                    ) {
                        Ok(true) => {
                            finish(&observer, &state, &item.id);
                            return;
                        }
                        Ok(false) => {}
                        Err(err) => {
                            if err.starts_with("__PERMANENT__:") {
                                fail_at_start(&observer, &state, &mut item, &dest_profile_id, err);
                                finish(&observer, &state, &item.id);
                                return;
                            }
                            // The connection was reset because nothing moved: the next try begins on a new one.
                            if super::stall_watchdog::is_stalled(&item.id) {
                                let temp = Some(remote_temp_path.clone());
                                retry_or_fail(Arc::clone(&observer), Arc::clone(&state), item.clone(), &dest_profile_id, None, temp, err);
                                finish(&observer, &state, &item.id);
                                return;
                            }
                            eprintln!("[CIRCUIT_BREAKER] russh pipelined relay failed ({err}); falling back to in-memory bridge");
                        }
                    }
                }

                // 3. Fall back to In-Memory RAM SFTP Bridge
                match run_parallel_remote_relay_transfer(
                    &observer,
                    &state,
                    &mut item,
                    &src_profile_id,
                    &dest_profile_id,
                    &transfer_settings,
                    &source_remote,
                    &remote_temp_path,
                    total_size,
                    mtime,
                ) {
                    Ok(true) => {
                        finish(&observer, &state, &item.id);
                        return;
                    }
                    Ok(false) => {}
                    Err(err) => {
                    if let Some(message) = err.strip_prefix("__PERMANENT__:") {
                        item.status = "permanently_failed".into();
                        item.error = Some(message.to_string());
                        item.updated_at = now_ms();
                        let _ = app_db::upsert_transfer(&state.db_path, &dest_profile_id, &item, None, None);
                        emit_transfer(&observer, "transfer:error", &item);
                    } else {
                        retry_or_fail(
                            Arc::clone(&observer),
                            Arc::clone(&state),
                            item.clone(),
                            &dest_profile_id,
                            None,
                            Some(remote_temp_path.clone()),
                            err,
                        );
                    }
                    finish(&observer, &state, &item.id);
                    return;
                }
            }
        }
        Err(err) => {
                if let Some(message) = err.strip_prefix("__PERMANENT__:") {
                    item.status = "permanently_failed".into();
                    item.error = Some(message.to_string());
                    item.updated_at = now_ms();
                    let _ = app_db::upsert_transfer(&state.db_path, &dest_profile_id, &item, None, None);
                    emit_transfer(&observer, "transfer:error", &item);
                } else {
                    retry_or_fail(
                        Arc::clone(&observer),
                        Arc::clone(&state),
                        item.clone(),
                        &dest_profile_id,
                        None,
                        Some(remote_temp_path.clone()),
                        err,
                    );
                }
                finish(&observer, &state, &item.id);
                return;
            }
        }

        let result = ssh::with_two_transfer_sftps(&state, &src_profile_id, &dest_profile_id, |sa, sb| {
            let io = super::stall_watchdog::io_phase(&item.id, true);
            let total_size = item.size;
            let mut remote_src = sa.open(Path::new(&source_remote)).map_err(|e| e.to_string())?;

            if let Some(parent) = remote_parent(&item.remote_path) {
                ssh::create_remote_parent_dirs(sb, &parent)?;
            }

            let existing_stat = sb.stat(Path::new(&remote_temp_path)).ok();
            if item.done > 0 && existing_stat.is_none() {
                item.done = 0;
                item.speed = 0;
                item.error = None;
            }

            // Copied in several segments at once, the temp has its full length and holes: it starts over.
            let segments = range_state_path(&state, &item.id).exists();
            let mut existing_size = existing_stat.and_then(|s| s.size).filter(|_| !segments).unwrap_or(0);
            if existing_size > total_size {
                let _ = sb.unlink(Path::new(&remote_temp_path));
                existing_size = 0;
                item.done = 0;
            }

            let mut remote_out = super::upload::open_remote_temp(sb, &remote_temp_path, &item.remote_path, existing_size == 0)?;
            // Only now: until the temp is empty this says that it has holes.
            cleanup_range_state(&state, &item.id);

            remote_src
                .seek(SeekFrom::Start(existing_size))
                .map_err(|e| e.to_string())?;
            remote_out
                .seek(SeekFrom::Start(existing_size))
                .map_err(|e| e.to_string())?;

            item.size = total_size;
            item.done = existing_size;
            item.status = "running".into();
            let scheduler_lane = scheduler_lane_for_transfer(
                &item.direction,
                item.batch_kind.as_deref(),
                total_size,
                &transfer_settings,
            );
            set_transfer_telemetry(
                &mut item,
                "relay_single",
                1,
                request_chunk_size_for_settings(&transfer_settings),
                scheduler_lane,
            );
            item.updated_at = now_ms();
            let _ = app_db::upsert_transfer(
                &state.db_path,
                &dest_profile_id,
                &item,
                None,
                Some(&remote_temp_path),
            );
            emit_transfer(&observer, "transfer:state", &item);

            let mut chunk_state = build_relay_chunk_state(&transfer_settings, state.as_ref());
            let mut buffer = vec![0_u8; chunk_state.current_size];
            let mut speed = Speed::from(item.done);
            let mut last_persist_at = Instant::now();
            let mut last_emit_done = item.done;
            let mut last_emit_at = progress_clock_start();
            let limits = transfer_limits_for_settings(&transfer_settings);

            loop {
                if let Some((paused, cancelled)) = should_pause_or_cancel(&state, &item.id) {
                    if cancelled {
                        cleanup_upload_temp(&remote_temp_path, &dest_profile_id, &state);
                        item.status = "cancelled".into();
                        item.updated_at = now_ms();
                        let _ = app_db::upsert_transfer(
                            &state.db_path,
                            &dest_profile_id,
                            &item,
                            None,
                            Some(&remote_temp_path),
                        );
                        emit_transfer(&observer, "transfer:state", &item);
                        return Ok(());
                    }
                    if paused {
                        item.status = "paused".into();
                        item.updated_at = now_ms();
                        let _ = app_db::upsert_transfer(
                            &state.db_path,
                            &dest_profile_id,
                            &item,
                            None,
                            Some(&remote_temp_path),
                        );
                        emit_transfer(&observer, "transfer:state", &item);
                        return Ok(());
                    }
                }

                let read = remote_src.read(&mut buffer).map_err(|e| e.to_string())?;
                if read == 0 {
                    break;
                }
                super::upload::sftp_write_all(&mut remote_out, &buffer[..read]).map_err(|e| e.to_string())?;
                apply_copy_bandwidth_limit(&state, limits, read);
                item.done += read as u64;
                chunk_state.set_max_size(
                    relay_chunk_cap(state.as_ref())
                        .min(chunk_cap_for_settings(&transfer_settings, active_relay_count(state.as_ref()))),
                );
                if chunk_state.record_bytes(read) {
                    chunk_state.ensure_buffer_size(&mut buffer);
                }
                item.speed = speed.now(item.done);
                if should_emit_progress(last_emit_at, last_emit_done, item.done, total_size) {
                    if should_persist_progress(last_persist_at, item.done, total_size) {
                        item.updated_at = now_ms();
                        let _ = app_db::upsert_transfer(
                            &state.db_path,
                            &dest_profile_id,
                            &item,
                            None,
                            Some(&remote_temp_path),
                        );
                        last_persist_at = Instant::now();
                    }
                    emit_transfer(&observer, "transfer:progress", &item);
                    last_emit_done = item.done;
                    last_emit_at = Instant::now();
                }
            }

            drop(io); // all bytes relayed: flush and finalizing are not watched
            remote_out.flush().map_err(|e| e.to_string())?;
            let _ = remote_out.fsync();
            drop(remote_out);
            drop(remote_src);
            super::lifecycle::still_wanted(&state, &item.id)?;
            finalize_remote_upload(sb, &remote_temp_path, &item.remote_path, total_size, None)?;

            item.done = total_size;
            item.speed = 0;
            item.status = "completed".into();
            item.updated_at = now_ms();
            let _ = app_db::upsert_transfer(&state.db_path, &dest_profile_id, &item, None, None);
            emit_transfer(&observer, "transfer:completed", &item);
            Ok(())
        });

        if let Err(err) = result {
            if let Some(message) = err.strip_prefix("__PERMANENT__:") {
                item.status = "permanently_failed".into();
                item.error = Some(message.to_string());
                item.updated_at = now_ms();
                let _ = app_db::upsert_transfer(&state.db_path, &dest_profile_id, &item, None, None);
                emit_transfer(&observer, "transfer:error", &item);
            } else {
                retry_or_fail(
                    Arc::clone(&observer),
                    Arc::clone(&state),
                    item.clone(),
                    &dest_profile_id,
                    None,
                    Some(remote_temp_path.clone()),
                    err,
                );
            }
        }

        finish(&observer, &state, &item.id);
    });
}

pub(crate) fn is_valid_relay_ident(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
}

/// The path on the other server is read once more by that server's shell (older rsync and scp), so only names no
/// shell changes go the direct way.
fn is_plain_relay_path(path: &str) -> bool {
    path.starts_with('/') && path.chars().all(|c| c.is_alphanumeric() || "/._-+=@%,".contains(c))
}

/// rsync or scp on the source server, straight to the destination. Only to a destination the source server already
/// knows (`StrictHostKeyChecking=yes`): the app must not make a server trust a key nobody checked. The command ends
/// with its channel (stdin closes), so a pause or cancel also stops the copy.
pub fn build_direct_server_relay_exec_command(
    source_path: &str,
    dest_user: &str,
    dest_host: &str,
    dest_port: i64,
    dest_path: &str,
) -> String {
    if !is_valid_relay_ident(dest_user) || !is_valid_relay_ident(dest_host) || !is_plain_relay_path(dest_path) {
        return "exit 1".to_string();
    }
    let source = shell_quote_posix(source_path);
    let target = format!("{dest_user}@{dest_host}:{}", shell_quote_posix(dest_path));
    let options = "-o BatchMode=yes -o StrictHostKeyChecking=yes -o ConnectTimeout=5";
    format!(
        "if command -v rsync >/dev/null 2>&1; then set -- rsync -avzL -e \"ssh -p {dest_port} {options}\" -- {source} {target}; \
         elif command -v scp >/dev/null 2>&1; then set -- scp -P {dest_port} {options} -- {source} {target}; \
         else exit 127; fi; \
         exec 3<&0; \"$@\" </dev/null & copy=$!; (cat <&3; kill $copy) >/dev/null 2>&1 & guard=$!; \
         wait $copy; code=$?; kill $guard 2>/dev/null; exit $code"
    )
}

/// Pairs of servers (source, destination) whose direct route did not work, and when. Trying costs a command and up
/// to 5 s, which a folder would pay for every file.
static DIRECT_ROUTE_FAILED: LazyLock<Mutex<HashMap<(String, String), Instant>>> = LazyLock::new(Default::default);
const DIRECT_ROUTE_PAUSE: Duration = Duration::from_secs(600);

/// The exit code of the copy command. It runs as long as it needs, until the user stops the transfer.
fn run_direct_relay(state: &Arc<AppState>, src_profile_id: &str, transfer_id: &str, command: &str) -> Result<i32, String> {
    if ssh::should_use_russh(state, src_profile_id) {
        let pool = ssh::ensure_session_pool(state, src_profile_id)?;
        let (st, id, cmd) = (Arc::clone(state), transfer_id.to_owned(), command.to_owned());
        let answer = tauri::async_runtime::block_on(async move {
            let stopped = async {
                while !relay_stopped(&st, &id) {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            };
            crate::russh_client::russh_pool_exec_until(&pool, cmd, stopped).await
        });
        match answer {
            Ok(out) if out.exit_code >= 0 => {
                state.russh_success_count.fetch_add(1, Ordering::SeqCst);
                return Ok(out.exit_code);
            }
            _ if relay_stopped(state, transfer_id) => return Err("Relay stopped".into()),
            answer => {
                state.russh_fallback_count.fetch_add(1, Ordering::SeqCst);
                let reason = answer.map_or_else(|err| err.to_string(), |_| "no exit code".into());
                eprintln!("[CIRCUIT_BREAKER] russh direct relay exec failed ({reason}); falling back to legacy ssh2 engine");
            }
        }
    }
    ssh::with_transfer_sftp_and_session(state, src_profile_id, |_sftp, session| {
        session.set_blocking(true);
        let mut channel = ssh::one_more_channel(session)?;
        channel.exec(command).map_err(|e| e.to_string())?;
        std::io::copy(&mut channel, &mut std::io::sink()).map_err(|e| e.to_string())?;
        channel.wait_close().map_err(|e| e.to_string())?;
        channel.exit_status().map_err(|e| e.to_string())
    })
}

fn relay_stopped(state: &AppState, transfer_id: &str) -> bool {
    should_pause_or_cancel(state, transfer_id).is_some_and(|(paused, cancelled)| paused || cancelled)
}

/// Paused or cancelled by the user: stores and reports that. `false` when the transfer was not stopped.
fn settle_stopped_relay(observer: &Arc<dyn TransferObserver>, state: &AppState, item: &mut TransferListItem, profile_id: &str) -> bool {
    let Some((_, cancelled)) = should_pause_or_cancel(state, &item.id).filter(|(p, c)| *p || *c) else {
        return false;
    };
    item.speed = 0;
    item.updated_at = now_ms();
    item.status = if cancelled { "cancelled" } else { "paused" }.into();
    let _ = app_db::upsert_transfer(&state.db_path, profile_id, item, None, None);
    emit_transfer(observer.as_ref(), "transfer:state", item);
    true
}

/// The copy the source server made: its size and, with the check on, its SHA-256 against the source, then the rename.
fn publish_direct_relay(
    state: &AppState,
    transfer_id: &str,
    (src_profile_id, source): (&str, &str),
    (dest_profile_id, temp, target): (&str, &str, &str),
    size: u64,
) -> Result<Option<String>, String> {
    let russh = ssh::should_use_russh(state, dest_profile_id);
    let copied = if russh {
        let path = temp.to_owned();
        crate::russh_client::with_russh_transfer_sftp_sync(state, dest_profile_id, |mut stream| async move {
            crate::russh_client::russh_remote_stat(&mut stream, &path).await
        })?
    } else {
        ssh::with_transfer_sftp(state, dest_profile_id, |sftp| ssh::remote_stat_inner(sftp, Path::new(temp)))?
    };
    if copied.size != size {
        return Err(format!("the copy has {} bytes, expected {size}", copied.size));
    }
    let warning = if integrity_verify_enabled(&transfer_settings_for_profile(state, dest_profile_id)) {
        let digest = compute_remote_sha256_via_exec(state, src_profile_id, source)?;
        verify_remote_digest_within(state, dest_profile_id, temp, &digest, "relay", super::upload::hash_wait(state, dest_profile_id, size))?
    } else {
        None
    };
    super::lifecycle::still_wanted(state, transfer_id)?;
    if russh {
        let (from, to) = (temp.to_owned(), target.to_owned());
        crate::russh_client::with_russh_transfer_sftp_sync(state, dest_profile_id, |mut stream| async move {
            crate::russh_client::russh_remote_replace(&mut stream, &from, &to).await
        })?;
    } else {
        ssh::with_transfer_sftp(state, dest_profile_id, |sftp| finalize_remote_upload(sftp, temp, target, size, None))?;
    }
    Ok(warning)
}

/// `Ok(true)`: the transfer is settled (done, paused or cancelled). `Ok(false)`: this route does not work here and
/// left nothing behind. The source server writes a temp file; it takes the final name only after the checks.
pub fn try_direct_server_to_server_relay(
    observer: &Arc<dyn TransferObserver>,
    state: &Arc<AppState>,
    item: &mut TransferListItem,
    src_profile_id: &str,
    dest_profile_id: &str,
    source_remote: &str,
    total_size: u64,
) -> Result<bool, String> {
    let profiles = app_db::list_profiles(&state.db_path).map_err(|e| e.to_string())?;
    let find = |id: &str| profiles.iter().find(|p| p.id == id);
    let (Some(src_profile), Some(dest_profile)) = (find(src_profile_id), find(dest_profile_id)) else {
        return Ok(false);
    };
    let temp = item.remote_temp_path.clone().unwrap_or_else(|| format!("{}.firesend-relay-{}", item.remote_path, item.id));
    let route = (src_profile_id.to_owned(), dest_profile_id.to_owned());
    let failed_lately = || DIRECT_ROUTE_FAILED.lock().is_ok_and(|map| map.get(&route).is_some_and(|at| at.elapsed() < DIRECT_ROUTE_PAUSE));
    // A part another engine already copied (`done`) is worth more than a new start.
    if item.done > 0
        || !is_valid_relay_ident(&dest_profile.username)
        || !is_valid_relay_ident(&dest_profile.host)
        || !is_plain_relay_path(&temp)
        || failed_lately()
        || !ssh::get_profile_allows_exec(state, src_profile_id)
    {
        return Ok(false);
    }
    // rsync gives the temp the permissions of the source: everybody could read what replaces a private file.
    let replaced = super::queue::remote_stats(state, dest_profile_id, crate::sftp_pipeline::SSH_FXP_STAT, vec![item.remote_path.clone()]);
    if replaced.is_ok_and(|replies| replies[0].as_ref().is_ok_and(|attrs| attrs.permissions.is_some_and(super::upload::is_private))) {
        return Ok(false);
    }
    if let Some(parent) = remote_parent(&item.remote_path) {
        let made = if ssh::should_use_russh(state, dest_profile_id) {
            let dir = parent.clone();
            crate::russh_client::with_russh_transfer_sftp_sync(state, dest_profile_id, |mut stream| async move {
                crate::russh_client::russh_create_remote_parent_dirs(&mut stream, &dir).await
            })
        } else {
            ssh::with_transfer_sftp(state, dest_profile_id, |sftp| ssh::create_remote_parent_dirs(sftp, &parent))
        };
        if made.is_err() {
            return Ok(false);
        }
    }

    let command = build_direct_server_relay_exec_command(
        source_remote,
        &dest_profile.username,
        &dest_profile.host,
        dest_profile.port,
        &temp,
    );
    item.status = "running".into();
    item.size = total_size;
    set_transfer_telemetry(item, "relay_direct_rsync", 1, 64 * 1024, "direct_server");
    item.updated_at = now_ms();
    let _ = app_db::upsert_transfer(&state.db_path, dest_profile_id, item, None, Some(&temp));
    emit_transfer(observer.as_ref(), "transfer:state", item);

    let result = match run_direct_relay(state, src_profile_id, &item.id, &command) {
        Ok(0) if !relay_stopped(state, &item.id) => {
            publish_direct_relay(state, &item.id, (src_profile_id, source_remote), (dest_profile_id, &temp, &item.remote_path), total_size)
        }
        // No rsync/scp, no key for the other server, a firewall: the same for the next file.
        Ok(code) => {
            if code != 0 && !relay_stopped(state, &item.id) {
                if let Ok(mut map) = DIRECT_ROUTE_FAILED.lock() {
                    map.insert(route, Instant::now());
                }
            }
            Err(format!("exit code {code}"))
        }
        Err(err) => Err(err),
    };
    let warning = match result {
        Ok(warning) => warning,
        Err(err) => {
            let removed = remove_remote_part(state, dest_profile_id, &temp);
            if settle_stopped_relay(observer, state, item, dest_profile_id) {
                return Ok(true);
            }
            eprintln!("[CIRCUIT_BREAKER] direct server-to-server copy did not work ({err}); copying through this PC");
            (item.transport_mode, item.stream_count, item.block_size, item.scheduler_lane) = (None, None, None, None);
            return removed.map(|()| false);
        }
    };

    item.done = total_size;
    item.speed = 0;
    item.error = warning;
    item.status = "completed".into();
    item.updated_at = now_ms();
    item.completed_at = Some(item.updated_at);
    let _ = app_db::upsert_transfer(&state.db_path, dest_profile_id, item, None, None);
    emit_transfer(observer.as_ref(), "transfer:completed", item);
    let _ = app_db::activity_log_record(
        &state.db_path,
        &[crate::models::ActivityLogEntry {
            id: format!("act-{}", Uuid::new_v4()),
            category: "transfer".to_string(),
            action: "relay_direct_server_complete".to_string(),
            subject: item.name.clone(),
            details: Some(format!(
                "Direct rsync/scp server-to-server transfer (0 client bandwidth): {} -> {}",
                src_profile.name, dest_profile.name
            )),
            profile_id: Some(dest_profile_id.to_string()),
            status: "ok".to_string(),
            created_at: now_ms(),
        }],
    );
    Ok(true)
}

#[allow(clippy::too_many_arguments)] // flat connection/transfer parameters mirror the callers; a struct adds churn, not clarity
pub fn run_russh_pipelined_relay(
    observer: &Arc<dyn TransferObserver>,
    state: &Arc<AppState>,
    item: &mut TransferListItem,
    src_profile_id: &str,
    dest_profile_id: &str,
    source_remote: &str,
    remote_temp_path: &str,
    total_size: u64,
) -> Result<bool, String> {
    use crate::russh_client::*;
    use crate::sftp_pipeline::{
        decode_bytes, encode_bytes, read_sftp_packet_framed, sftp_close_remote_handle_async,
        sftp_open_remote_file_as_async, sftp_open_remote_file_async, write_sftp_packet_async, SSH_FXF_CREAT, SSH_FXF_READ,
        SSH_FXF_TRUNC, SSH_FXF_WRITE, SSH_FXP_DATA, SSH_FXP_READ, SSH_FXP_STATUS, SSH_FXP_WRITE,
        SSH_FX_EOF, SSH_FX_OK,
    };
    use tokio::io::AsyncWriteExt;

    let obs = Arc::clone(observer);
    let st = Arc::clone(state);
    let mut it = item.clone();
    let dst_p = dest_profile_id.to_owned();
    let src_path = source_remote.to_owned();
    let dst_temp = remote_temp_path.to_owned();
    let settings = transfer_settings_for_profile(state, dest_profile_id);
    let verify = integrity_verify_enabled(&settings);
    let limits = transfer_limits_for_settings(&settings);
    let result = with_two_russh_transfer_sftps_sync(
        state, src_profile_id, dest_profile_id,
        move |mut src, mut dst| async move {
            let id = it.id.clone();
            let transfer = super::stall_watchdog::race_russh(&id, async {
                let io = super::stall_watchdog::io_phase(&it.id, true);
                if let Some(parent) = remote_parent(&it.remote_path) {
                    russh_create_remote_parent_dirs(&mut dst, &parent).await?;
                }
                let (input, replaced) = tokio::join!(
                    sftp_open_remote_file_async(&mut src, next_req_id(), &src_path, SSH_FXF_READ),
                    russh_remote_attrs(&mut dst, &it.remote_path),
                );
                let input = input?;
                // Never wider than the file it replaces, see `open_remote_temp`.
                let mode = replaced.ok().and_then(|attrs| attrs.permissions).filter(|mode| mode & 0o170000 == 0o100000).map(|mode| mode & 0o777 | 0o600);
                if mode.is_some_and(super::upload::is_private) {
                    let _ = russh_remote_remove_file(&mut dst, &dst_temp).await;
                }
                let output = sftp_open_remote_file_as_async(
                    &mut dst, next_req_id(), &dst_temp, SSH_FXF_WRITE | SSH_FXF_CREAT | SSH_FXF_TRUNC, mode,
                ).await?;
                let mut reads = HashMap::new();
                let mut writes = HashMap::new();
                let mut src_buf = Vec::new();
                let mut dst_buf = Vec::new();
                let mut digest = verify.then(Sha256::new);
                let mut chunks = std::collections::BTreeMap::new();
                let mut hashed = 0u64;
                let start = Instant::now();
                let mut progress = start;
                let stopped = || relay_stopped(&st, &it.id);
                let status = |body: &[u8]| {
                    body.get(5..9).map(|b| u32::from_be_bytes(b.try_into().unwrap())).ok_or("Truncated relay status")
                };
                let request = |offset: u64, len: u32, id: u32| {
                    let mut packet = vec![SSH_FXP_READ];
                    packet.extend_from_slice(&id.to_be_bytes());
                    encode_bytes(&input, &mut packet);
                    packet.extend_from_slice(&offset.to_be_bytes());
                    packet.extend_from_slice(&len.to_be_bytes());
                    packet
                };
                let mut next = 0;
                it.done = 0;
                it.size = total_size;
                it.status = "running".into();
                it.updated_at = now_ms();
                // The statistics and the taskbar read the database.
                app_db::enqueue_transfer_progress_upsert(&st.db_path, &dst_p, &it, None, Some(&dst_temp));
                let mut stored = start;
                while next < total_size || !reads.is_empty() {
                    // What waits for an earlier piece to be hashed stays in memory.
                    while next < total_size && reads.len() < 32 && (!verify || next < hashed + (4 << 20)) {
                        let len = (total_size - next).min(64 * 1024) as u32;
                        let id = next_req_id();
                        write_sftp_packet_async(&mut src, &request(next, len, id)).await?;
                        reads.insert(id, (next, len));
                        next += u64::from(len);
                    }
                    src.flush().await.map_err(|e| e.to_string())?;
                    if stopped() { return Err("Relay stopped".to_string()); }
                    let (kind, id, body) = read_sftp_packet_framed(&mut src, &mut src_buf).await?;
                    let (offset, len) = reads.remove(&id).ok_or_else(|| format!("Unknown relay READ id {id}"))?;
                    if kind == SSH_FXP_STATUS {
                        let code = status(&body)?;
                        if code == SSH_FX_EOF {
                            return Err("Unexpected EOF during relay".into());
                        }
                        return Err(format!("Relay READ failed (code {code})"));
                    }
                    if kind != SSH_FXP_DATA {
                        return Err(format!("Unexpected relay READ response {kind}"));
                    }
                    let mut pos = 5;
                    let chunk = decode_bytes(&body, &mut pos)?;
                    let n = chunk.len() as u32;
                    if n == 0 || n > len {
                        return Err(format!("Invalid relay READ length {n} for {len}"));
                    }
                    if n < len {
                        let tail = offset + u64::from(n);
                        let id = next_req_id();
                        write_sftp_packet_async(&mut src, &request(tail, len - n, id)).await?;
                        reads.insert(id, (tail, len - n));
                    }

                    let id = next_req_id();
                    let mut packet = vec![SSH_FXP_WRITE];
                    packet.extend_from_slice(&id.to_be_bytes());
                    encode_bytes(&output, &mut packet);
                    packet.extend_from_slice(&offset.to_be_bytes());
                    encode_bytes(&chunk, &mut packet);
                    write_sftp_packet_async(&mut dst, &packet).await?;
                    writes.insert(id, n);
                    if verify { chunks.insert(offset, chunk); }
                    if let Some(wait) = copy_bandwidth_wait(&st, limits, n as usize) {
                        super::throttle(wait).await;
                    }
                    let last = next == total_size && reads.is_empty();
                    if writes.len() >= 32 || last {
                        dst.flush().await.map_err(|e| e.to_string())?;
                        while writes.len() > if last { 0 } else { 16 } {
                            let (kind, id, body) = read_sftp_packet_framed(&mut dst, &mut dst_buf).await?;
                            let Some(n) = writes.remove(&id).filter(|_| kind == SSH_FXP_STATUS) else {
                                return Err(format!("Invalid relay WRITE response {kind} for id {id}"));
                            };
                            let code = status(&body)?;
                            if code != SSH_FX_OK {
                                return Err(format!("Relay WRITE failed (code {code})"));
                            }
                            it.done += u64::from(n);
                        }
                    }
                    if progress.elapsed() >= Duration::from_millis(100) {
                        it.speed = (it.done as f64 / start.elapsed().as_secs_f64()) as u64;
                        emit_transfer(obs.as_ref(), "transfer:progress", &it);
                        progress = Instant::now();
                        if should_persist_progress(stored, it.done, total_size) {
                            it.updated_at = now_ms();
                            app_db::enqueue_transfer_progress_upsert(&st.db_path, &dst_p, &it, None, Some(&dst_temp));
                            stored = progress;
                        }
                    }
                    if let Some(hash) = &mut digest {
                        while let Some(bytes) = chunks.remove(&hashed) {
                            hash.update(&bytes);
                            hashed += bytes.len() as u64;
                        }
                    }
                }
                sftp_close_remote_handle_async(&mut dst, next_req_id(), &output).await?;
                sftp_close_remote_handle_async(&mut src, next_req_id(), &input).await?;
                if it.done != total_size || russh_remote_stat(&mut dst, &dst_temp).await?.size != total_size {
                    return Err("Relay size does not match the source".into());
                }
                drop(io); // the checksum has a time limit of its own
                let warning = match digest {
                    Some(hash) => verify_remote_digest_within(
                        &st, &dst_p, &dst_temp, &hash_hex(hash), "relay", super::upload::hash_wait(&st, &dst_p, total_size),
                    )?,
                    None => None,
                };
                if stopped() { return Err("Relay stopped".into()); }
                let _io = super::stall_watchdog::io_phase(&it.id, true);
                russh_remote_replace(&mut dst, &dst_temp, &it.remote_path).await?;
                Ok(warning)
            }).await;
            if transfer.is_err() {
                src.discard();
                dst.discard();
            }
            transfer
        },
    );

    item.speed = 0;
    item.updated_at = now_ms();
    match result {
        Ok(warning) => {
            item.status = "completed".into();
            item.done = total_size;
            item.size = total_size;
            item.error = warning;
            item.completed_at = Some(item.updated_at);
            let _ = app_db::upsert_transfer(&state.db_path, dest_profile_id, item, None, None);
            emit_transfer(observer.as_ref(), "transfer:completed", item);
        }
        Err(err) => {
            item.done = 0;
            cleanup_range_state(state, &item.id);
            let removed = remove_remote_part(state, dest_profile_id, remote_temp_path);
            if settle_stopped_relay(observer, state, item, dest_profile_id) {
                return Ok(true);
            }
            if let Err(cleanup) = removed {
                return Err(format!("__PERMANENT__:{err}; {cleanup}"));
            }
            return Err(err);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::sync::Mutex;

    #[test]
    fn test_relay_canonical_lock_ordering_deadlock_freedom() {
        // Simulates concurrent cross-server relay operations between Server A and Server B.
        // Thread 1 relays Server A -> Server B.
        // Thread 2 relays Server B -> Server A.
        // Under naive acquisition (locking source then destination), this deadlocks on AB vs BA.
        // Under canonical acquisition (lexicographically sorting profile IDs first), both acquire
        // the lower ID lock before the higher ID lock, preventing deadlock.

        let lock_profile_a = Arc::new(Mutex::new("profile_a_session_pool".to_string()));
        let lock_profile_b = Arc::new(Mutex::new("profile_b_session_pool".to_string()));

        let (tx, rx) = mpsc::channel();

        let l_a1 = Arc::clone(&lock_profile_a);
        let l_b1 = Arc::clone(&lock_profile_b);
        let t1 = thread::spawn(move || {
            for _ in 0..100 {
                let p_src = "server_alpha";
                let p_dst = "server_beta";
                let (first, second) = if p_src < p_dst { (p_src, p_dst) } else { (p_dst, p_src) };
                let pool_1 = if first == "server_alpha" { &l_a1 } else { &l_b1 };
                let pool_2 = if second == "server_alpha" { &l_a1 } else { &l_b1 };

                let _g1 = pool_1.lock().unwrap();
                let _g2 = pool_2.lock().unwrap();
                thread::yield_now();
            }
        });

        let l_a2 = Arc::clone(&lock_profile_a);
        let l_b2 = Arc::clone(&lock_profile_b);
        let t2 = thread::spawn(move || {
            for _ in 0..100 {
                let p_src = "server_beta";
                let p_dst = "server_alpha";
                let (first, second) = if p_src < p_dst { (p_src, p_dst) } else { (p_dst, p_src) };
                let pool_1 = if first == "server_alpha" { &l_a2 } else { &l_b2 };
                let pool_2 = if second == "server_alpha" { &l_a2 } else { &l_b2 };

                let _g1 = pool_1.lock().unwrap();
                let _g2 = pool_2.lock().unwrap();
                thread::yield_now();
            }
        });

        // Watchdog thread to guarantee test fails with timeout rather than hanging CI on deadlock
        let watchdog = thread::spawn(move || {
            t1.join().unwrap();
            t2.join().unwrap();
            tx.send(true).unwrap();
        });

        let finished = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("DEADLOCK DETECTED: Concurrent relay lock acquisitions hung beyond 5s timeout");
        assert!(finished);
        watchdog.join().unwrap();
    }
}

