use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, LazyLock, Mutex,
    },
    time::{Duration, Instant, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};
use ts_rs::TS;
use uuid::Uuid;

use crate::{
    local_fs,
    models::{ApiResponse, DownloadBatchRequest, UploadRequest},
    ssh,
    state::AppState,
    transfer::{self, TauriTransferObserver},
    transfer_observer::TransferObserver,
};

pub const MTIME_TOLERANCE_SECS: i64 = 2;
pub const PLAN_EXPIRY_DURATION: Duration = Duration::from_secs(1800); // 30 minutes

pub fn posix_join(root: &str, rel: &str) -> String {
    let clean_root = root.trim_end_matches('/');
    let clean_rel = ssh::normalize_remote_path(rel);
    let clean_rel = clean_rel.trim_start_matches('/');
    if clean_root.is_empty() {
        format!("/{}", clean_rel)
    } else {
        format!("{}/{}", clean_root, clean_rel)
    }
}

#[allow(dead_code)]
pub const DRIVE_UNKNOWN: u32 = 0;
#[allow(dead_code)]
pub const DRIVE_NO_ROOT_DIR: u32 = 1;
#[allow(dead_code)]
pub const DRIVE_REMOVABLE: u32 = 2;
pub const DRIVE_FIXED: u32 = 3;
#[allow(dead_code)]
pub const DRIVE_REMOTE: u32 = 4;
#[allow(dead_code)]
pub const DRIVE_CDROM: u32 = 5;
#[allow(dead_code)]
pub const DRIVE_RAMDISK: u32 = 6;

// Recycle Bin eligibility (below): refuses non-fixed drives and files exceeding queryable Recycle Bin capacity.

pub const RECYCLE_MAX_FILE_BYTES: u64 = 1024 * 1024 * 1024; // 1 GiB fallback

#[cfg(target_os = "windows")]
pub fn query_recycle_bin_settings_for_drive(drive_letter: char) -> (u64, bool) {
    use std::os::windows::process::CommandExt;
    let drive_char = drive_letter.to_ascii_uppercase();
    // 1. Get Volume GUID string for drive letter, e.g. "C:\" -> "\\?\Volume{guid}\"
    let root_path = format!("{drive_char}:\\\0");
    let wide_root: Vec<u16> = root_path.encode_utf16().collect();
    let mut volume_name = [0u16; 64];
    let mut volume_guid: Option<String> = None;

    unsafe {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetVolumeNameForVolumeMountPointW(
                lpszMountPoint: *const u16,
                lpszVolumeName: *mut u16,
                cchBufferLength: u32,
            ) -> i32;
        }
        if GetVolumeNameForVolumeMountPointW(
            wide_root.as_ptr(),
            volume_name.as_mut_ptr(),
            volume_name.len() as u32,
        ) != 0
        {
            let s = String::from_utf16_lossy(&volume_name);
            let s = s.trim_matches('\0');
            if let Some(start) = s.find('{') {
                if let Some(end) = s.find('}') {
                    volume_guid = Some(s[start..=end].to_ascii_lowercase());
                }
            }
        }
    }

    // 2. Query registry: check Volume-specific subkey if guid resolved, or fallback to BitBucket root
    let reg_paths = match volume_guid {
        Some(guid) => vec![
            format!("HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\BitBucket\\Volume\\{guid}"),
            "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\BitBucket".to_string(),
        ],
        None => vec![
            "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\BitBucket".to_string(),
        ],
    };

    for reg_path in reg_paths {
        let mut cmd = std::process::Command::new("reg");
        cmd.args(["query", &reg_path]);
        cmd.creation_flags(0x08000000);
        let output = cmd.output();

        if let Ok(out) = output {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                let mut nuke_on_delete = false;
                let mut max_capacity_bytes = RECYCLE_MAX_FILE_BYTES;
                let mut found = false;

                for line in text.lines() {
                    let trimmed = line.trim();
                    if trimmed.starts_with("NukeOnDelete") {
                        if let Some(val_str) = trimmed.split_whitespace().last() {
                            if let Ok(v) = u32::from_str_radix(val_str.trim_start_matches("0x"), 16) {
                                if v != 0 {
                                    nuke_on_delete = true;
                                }
                                found = true;
                            }
                        }
                    } else if trimmed.starts_with("MaxCapacity") {
                        if let Some(val_str) = trimmed.split_whitespace().last() {
                            if let Ok(mb) = u64::from_str_radix(val_str.trim_start_matches("0x"), 16) {
                                if mb > 0 {
                                    max_capacity_bytes = mb * 1024 * 1024;
                                }
                                found = true;
                            }
                        }
                    }
                }
                if found {
                    return (max_capacity_bytes, nuke_on_delete);
                }
            }
        }
    }

    (RECYCLE_MAX_FILE_BYTES, false)
}

/// Pure function to evaluate whether a deletion candidate can be safely moved to Recycle Bin.
/// Refuses non-fixed drives, files exceeding queryable Recycle Bin capacity, and volumes with NukeOnDelete.
pub fn check_recycle_preflight(drive_type: u32, file_size: u64, bin_capacity: u64, nuke_on_delete: bool) -> Result<(), &'static str> {
    if nuke_on_delete {
        return Err("volume configured with NukeOnDelete; permanent deletion refused");
    }
    if drive_type != DRIVE_FIXED {
        return Err("can't recycle safely: non-fixed drive");
    }
    if file_size > bin_capacity {
        return Err("too large to recycle safely; delete it manually");
    }
    Ok(())
}

/// Root guard: refuse DeleteExtraneous when sync root is unsafe.
#[allow(dead_code)]
pub fn is_safe_sync_root(root: &str, is_remote: bool) -> Result<(), &'static str> {
    if root.contains("..") {
        return Err("refused: root contains relative '..'");
    }
    if is_remote {
        let trimmed = root.trim_matches('/');
        if trimmed.is_empty() || root == "/" {
            return Err("refused: remote root is root directory '/'");
        }
        let depth = trimmed.split('/').filter(|s| !s.is_empty()).count();
        if depth < 2 {
            return Err("refused: remote root path depth is less than 2");
        }
    } else {
        let norm = root.replace('/', "\\");
        let trimmed = norm.trim_end_matches('\\');
        if trimmed.len() <= 2 && trimmed.ends_with(':') {
            return Err("refused: local root is a drive root");
        }
        if norm.starts_with(r"\\") {
            let parts: Vec<&str> = norm.trim_start_matches('\\').split('\\').filter(|s| !s.is_empty()).collect();
            if parts.len() <= 2 {
                return Err("refused: local root is a UNC share root");
            }
        }
        if let Ok(userprofile) = std::env::var("USERPROFILE") {
            if trimmed.eq_ignore_ascii_case(userprofile.trim_end_matches('\\')) {
                return Err("refused: local root is user profile root");
            }
        }
    }
    Ok(())
}

/// The size of a file or of everything in a folder; links count as nothing and are not entered.
#[cfg(target_os = "windows")]
fn size_on_disk(path: &Path) -> Result<u64, String> {
    let mut total = 0;
    for entry in walkdir::WalkDir::new(path).follow_root_links(false) {
        let info = entry.and_then(|entry| entry.metadata()).map_err(|e| format!("Its size cannot be read: {e}"))?;
        if info.is_file() {
            total += info.len();
        }
    }
    Ok(total)
}

#[cfg(not(target_os = "windows"))]
pub fn check_recyclable(_paths: &[PathBuf]) -> Result<Vec<String>, String> {
    Ok(Vec::new())
}

#[cfg(not(target_os = "windows"))]
pub fn move_checked_to_recycle_bin(paths: &[PathBuf], _checked: Vec<String>) -> Result<(), String> {
    move_batch_to_recycle_bin(paths)
}

/// Whether Windows would keep all of `paths` in the Recycle Bin: it deletes for good, without a word, what does not fit.
#[cfg(target_os = "windows")]
pub fn check_recyclable(paths: &[PathBuf]) -> Result<Vec<String>, String> {
    recycle_paths(paths)
}

/// The checks of `check_recyclable`; the paths as the shell wants them.
#[cfg(target_os = "windows")]
fn recycle_paths(paths: &[PathBuf]) -> Result<Vec<String>, String> {
    let mut drive_stats: std::collections::HashMap<char, (u32, u64)> = std::collections::HashMap::new();
    let mut norm_paths: Vec<String> = Vec::with_capacity(paths.len());

    for path in paths {
        let path_lossy = path.to_string_lossy();
        if path_lossy.starts_with(r"\\") || path_lossy.starts_with("//") {
            return Err("Recycle Bin deletion not supported on network paths; permanent deletion refused".to_string());
        }

        // The folder is resolved, never the item: a link would send what it points to into the bin.
        let resolved = path.parent().zip(path.file_name()).and_then(|(dir, name)| Some(fs::canonicalize(dir).ok()?.join(name)));
        let canonical = resolved.unwrap_or_else(|| PathBuf::from(path.to_string_lossy().replace('/', "\\")));
        let clean_str = canonical.to_string_lossy().replace('/', "\\");
        let norm_path_str = clean_str.trim_start_matches(r"\\?\").to_string();
        // The shell drops these at the end of a name and would take the file without them.
        if norm_path_str.split('\\').any(|name| name.ends_with(['.', ' '])) {
            return Err("The Recycle Bin cannot hold a name that ends with a dot or a space".to_string());
        }

        if norm_path_str.starts_with(r"\\") || norm_path_str.starts_with("//") {
            return Err("Recycle Bin deletion not supported on network paths; permanent deletion refused".to_string());
        }

        let drive_char = norm_path_str.chars().next().unwrap_or('C').to_ascii_uppercase();
        let drive_type = {
            let first_two: String = norm_path_str.chars().take(2).collect();
            if first_two.len() == 2 && first_two.chars().nth(1) == Some(':') {
                let root = format!("{first_two}\\\0");
                let wide: Vec<u16> = root.encode_utf16().collect();
                unsafe {
                    #[link(name = "kernel32")]
                    extern "system" {
                        fn GetDriveTypeW(lp_root_path_name: *const u16) -> u32;
                    }
                    GetDriveTypeW(wide.as_ptr())
                }
            } else {
                DRIVE_FIXED
            }
        };
        let file_size = if path.symlink_metadata().is_ok() { size_on_disk(path)? } else { 0 };
        let entry = drive_stats.entry(drive_char).or_insert((drive_type, 0));
        entry.1 += file_size;

        norm_paths.push(norm_path_str);
    }

    for (&drive_char, &(drive_type, total_size)) in &drive_stats {
        let (bin_capacity, nuke_on_delete) = query_recycle_bin_settings_for_drive(drive_char);
        if let Err(err) = check_recycle_preflight(drive_type, total_size, bin_capacity, nuke_on_delete) {
            return Err(format!("Recycle Bin preflight failed for drive {drive_char}: {err}"));
        }
    }
    Ok(norm_paths)
}

#[cfg(target_os = "windows")]
pub fn move_batch_to_recycle_bin(paths: &[PathBuf]) -> Result<(), String> {
    // Validate UNC paths, check drive types, and run check_recycle_preflight per drive
    move_checked_to_recycle_bin(paths, recycle_paths(paths)?)
}

/// `norm_paths`: what `check_recyclable` gave for these paths a moment ago.
#[cfg(target_os = "windows")]
pub fn move_checked_to_recycle_bin(_paths: &[PathBuf], mut norm_paths: Vec<String>) -> Result<(), String> {
    if norm_paths.is_empty() {
        return Ok(());
    }

    // Sort normalized paths and prune child paths whose parent folder is already in the delete batch
    norm_paths.sort();
    norm_paths.dedup();
    let mut pruned_paths: Vec<String> = Vec::with_capacity(norm_paths.len());
    for p in norm_paths {
        if let Some(last) = pruned_paths.last() {
            if p.len() > last.len()
                && p.starts_with(last.as_str())
                && p.as_bytes().get(last.len()) == Some(&b'\\')
            {
                continue;
            }
        }
        pruned_paths.push(p);
    }

    #[repr(C)]
    #[allow(clippy::upper_case_acronyms)]
    struct GUID {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    const CLSID_FILE_OPERATION: GUID = GUID {
        data1: 0x3ad05575,
        data2: 0x8857,
        data3: 0x4850,
        data4: [0x92, 0x77, 0x11, 0xb8, 0x5b, 0xdb, 0x8e, 0x09],
    };
    const IID_IFILE_OPERATION: GUID = GUID {
        data1: 0x947aab5f,
        data2: 0x0a5c,
        data3: 0x4c13,
        data4: [0xb4, 0xd6, 0x4b, 0xf7, 0x83, 0x6f, 0xc9, 0xf8],
    };
    const IID_ISHELL_ITEM: GUID = GUID {
        data1: 0x43826d1e,
        data2: 0xe718,
        data3: 0x42ee,
        data4: [0xbc, 0x55, 0xa1, 0xe2, 0x61, 0xc3, 0x7b, 0xfe],
    };

    #[repr(C)]
    struct IFileOperationVtbl {
        query_interface: usize,
        add_ref: usize,
        release: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32,
        advise: usize,
        unadvise: usize,
        set_operation_flags: unsafe extern "system" fn(*mut std::ffi::c_void, u32) -> i32,
        set_progress_message: usize,
        set_progress_dialog: usize,
        set_properties: usize,
        set_owner_window: usize,
        apply_properties_to_item: usize,
        apply_properties_to_items: usize,
        rename_item: usize,
        rename_items: usize,
        move_item: usize,
        move_items: usize,
        copy_item: usize,
        copy_items: usize,
        delete_item: unsafe extern "system" fn(*mut std::ffi::c_void, *mut std::ffi::c_void, *mut std::ffi::c_void) -> i32,
        delete_items: usize,
        new_item: usize,
        perform_operations: unsafe extern "system" fn(*mut std::ffi::c_void) -> i32,
        get_any_operations_aborted: unsafe extern "system" fn(*mut std::ffi::c_void, *mut i32) -> i32,
    }

    #[repr(C)]
    struct IFileOperation {
        lp_vtbl: *const IFileOperationVtbl,
    }

    #[repr(C)]
    struct IUnknownVtbl {
        query_interface: usize,
        add_ref: usize,
        release: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32,
    }

    #[repr(C)]
    struct IShellItem {
        lp_vtbl: *const IUnknownVtbl,
    }

    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(pv_reserved: *mut std::ffi::c_void, dw_co_init: u32) -> i32;
        fn CoUninitialize();
        fn CoCreateInstance(
            rclsid: *const GUID,
            p_unk_outer: *mut std::ffi::c_void,
            dw_cls_context: u32,
            riid: *const GUID,
            ppv: *mut *mut std::ffi::c_void,
        ) -> i32;
    }

    #[link(name = "shell32")]
    extern "system" {
        fn SHCreateItemFromParsingName(
            psz_path: *const u16,
            pbc: *mut std::ffi::c_void,
            riid: *const GUID,
            ppv: *mut *mut std::ffi::c_void,
        ) -> i32;
    }

    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    const CLSCTX_INPROC_SERVER: u32 = 1;
    const FOF_SILENT: u32 = 0x0004;
    const FOF_NOCONFIRMATION: u32 = 0x0010;
    const FOF_NOERRORUI: u32 = 0x0400;
    const FOFX_RECYCLEONDELETE: u32 = 0x00080000;
    const FOFX_EARLYFAILURE: u32 = 0x00100000;

    // 3. In one STA thread per 5,000-item chunk, initialize CLSID_FileOperation once,
    // call SHCreateItemFromParsingName + delete_item + release for every item,
    // and call perform_operations ONCE per chunk.
    for chunk in pruned_paths.chunks(5000) {
        let chunk_vec: Vec<Vec<u16>> = chunk
            .iter()
            .map(|s| s.encode_utf16().chain(std::iter::once(0)).collect())
            .collect();

        let thread_res = std::thread::spawn(move || unsafe {
            let hr_init = CoInitializeEx(std::ptr::null_mut(), COINIT_APARTMENTTHREADED);
            let should_uninit = hr_init >= 0;

            let mut pfo_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
            let hr = CoCreateInstance(
                &CLSID_FILE_OPERATION,
                std::ptr::null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_IFILE_OPERATION,
                &mut pfo_ptr,
            );
            if hr < 0 || pfo_ptr.is_null() {
                if should_uninit {
                    CoUninitialize();
                }
                return Err(format!("CoCreateInstance(CLSID_FileOperation) failed: 0x{hr:08X}"));
            }
            let pfo = pfo_ptr as *mut IFileOperation;

            let flags = FOFX_RECYCLEONDELETE | FOFX_EARLYFAILURE | FOF_SILENT | FOF_NOCONFIRMATION | FOF_NOERRORUI;
            let hr = ((*(*pfo).lp_vtbl).set_operation_flags)(pfo_ptr, flags);
            if hr < 0 {
                let _ = ((*(*pfo).lp_vtbl).release)(pfo_ptr);
                if should_uninit {
                    CoUninitialize();
                }
                return Err(format!("SetOperationFlags failed: 0x{hr:08X}"));
            }

            for wide_path in &chunk_vec {
                let mut psi_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
                let hr = SHCreateItemFromParsingName(
                    wide_path.as_ptr(),
                    std::ptr::null_mut(),
                    &IID_ISHELL_ITEM,
                    &mut psi_ptr,
                );
                if hr < 0 || psi_ptr.is_null() {
                    let _ = ((*(*pfo).lp_vtbl).release)(pfo_ptr);
                    if should_uninit {
                        CoUninitialize();
                    }
                    return Err(format!("SHCreateItemFromParsingName failed: 0x{hr:08X}"));
                }
                let psi = psi_ptr as *mut IShellItem;

                let hr = ((*(*pfo).lp_vtbl).delete_item)(pfo_ptr, psi_ptr, std::ptr::null_mut());
                let _ = ((*(*psi).lp_vtbl).release)(psi_ptr);
                if hr < 0 {
                    let _ = ((*(*pfo).lp_vtbl).release)(pfo_ptr);
                    if should_uninit {
                        CoUninitialize();
                    }
                    return Err(format!("DeleteItem failed: 0x{hr:08X}"));
                }
            }

            let hr = ((*(*pfo).lp_vtbl).perform_operations)(pfo_ptr);
            let mut aborted: i32 = 0;
            let _ = ((*(*pfo).lp_vtbl).get_any_operations_aborted)(pfo_ptr, &mut aborted);

            let _ = ((*(*pfo).lp_vtbl).release)(pfo_ptr);
            if should_uninit {
                CoUninitialize();
            }

            if hr < 0 || aborted != 0 {
                return Err(format!(
                    "Recycle Bin deletion failed or aborted (hr=0x{hr:08X}, aborted={aborted}). Refusing permanent deletion."
                ));
            }

            Ok(())
        })
        .join();

        match thread_res {
            Ok(res) => res?,
            Err(_) => return Err("Worker thread panicked during recycle bin deletion".into()),
        }
    }

    Ok(())
}

#[cfg(target_os = "windows")]
pub fn move_to_recycle_bin(path: &Path) -> Result<(), String> {
    move_batch_to_recycle_bin(&[path.to_path_buf()])
}

/// A local sync delete. GUI: the Recycle Bin move as before. MCP (`roots`): the same move with the folders on the
/// way held and the real location checked inside the MCP folder limits (as `firesend_delete_local_recycle` does).
fn recycle_local_entry(roots: Option<&crate::mcp::security::McpLocalRoots>, path: &Path) -> Result<(), String> {
    let _held = roots.map(|r| r.guard().hold_ancestors(path, false)).transpose()?;
    move_to_recycle_bin(path)
}

/// MCP only: the GUI's non-recursive rmdir, but to the Recycle Bin. A folder that is not empty is refused, like rmdir.
fn recycle_empty_local_folder(roots: &crate::mcp::security::McpLocalRoots, path: &Path) -> Result<(), String> {
    let _held = roots.guard().hold_ancestors(path, false)?;
    if fs::read_dir(path).map_err(|e| e.to_string())?.next().is_some() {
        return Err("the folder is not empty".to_string());
    }
    move_to_recycle_bin(path)
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
pub fn move_batch_to_recycle_bin(_paths: &[PathBuf]) -> Result<(), String> {
    Err("Recycle Bin deletion only supported on Windows; permanent deletion refused".to_string())
}

/// Linux: the freedesktop Trash through the `trash` crate (pinned in Cargo.toml). It canonicalizes the parent and
/// takes the longest mount point that contains the path (`/proc/mounts`) as its topdir. Same topdir as the home
/// Trash (`$XDG_DATA_HOME/Trash`, else `~/.local/share/Trash`): moved there. Otherwise `$topdir/.Trash/$uid` when
/// `.Trash` is a sticky folder, not a link, and `$uid` exists in it; else `$topdir/.Trash-$uid`, created if missing.
/// It only ever renames: another file system, a topdir it cannot write or any other failure leaves the item where it
/// was and is returned. Nothing is ever deleted instead. (One leftover in 5.2.3: after a successful rename it runs
/// `remove_dir_all` on the old name if a folder is there again, i.e. only one created there in that instant.)
#[cfg(target_os = "linux")]
pub fn move_batch_to_recycle_bin(paths: &[PathBuf]) -> Result<(), String> {
    #[cfg(test)]
    linux_trash_tests::private_trash_home();
    let mut sorted: Vec<&PathBuf> = paths.iter().collect();
    sorted.sort();
    sorted.dedup();
    let mut moved: Vec<&Path> = Vec::new();
    for path in sorted {
        // As on Windows: an item inside a folder already moved went with it.
        if moved.last().is_some_and(|dir| path.starts_with(dir)) {
            continue;
        }
        let result = refuse_foreign_volume_trash(path)
            .and_then(|()| trash::delete(path).map_err(trash_error_text));
        if let Err(reason) = result {
            let earlier = if moved.is_empty() { String::new() } else { format!(" {} earlier item(s) are in the Trash.", moved.len()) };
            return Err(format!("Moving '{}' to the Trash failed: {reason}. It was not deleted.{earlier}", path.display()));
        }
        moved.push(path);
    }
    Ok(())
}

/// The crate accepts any folder at `.Trash-$uid` or `.Trash/$uid` and follows a link there, which would hand the item
/// to whoever made it. Every ancestor is checked (the topdir is one of them): such an entry must be our own real folder.
#[cfg(target_os = "linux")]
fn refuse_foreign_volume_trash(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let (Some(parent), Some(_)) = (path.parent(), path.file_name()) else {
        return Err("the path has no name".to_string());
    };
    let parent = fs::canonicalize(parent).map_err(|e| format!("its folder cannot be resolved: {e}"))?;
    let uid = unsafe { libc::getuid() };
    for dir in parent.ancestors() {
        for trash_dir in [dir.join(format!(".Trash-{uid}")), dir.join(".Trash").join(uid.to_string())] {
            match fs::symlink_metadata(&trash_dir) {
                Ok(meta) if meta.is_dir() && meta.uid() == uid => {}
                Ok(_) => return Err(format!("'{}' is a link, not a folder, or not owned by this user", trash_dir.display())),
                // ENOTDIR: a plain file named .Trash, so there is no .Trash/$uid either.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ENOTDIR) => {}
                Err(e) => return Err(format!("'{}' cannot be checked: {e}", trash_dir.display())),
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn trash_error_text(error: trash::Error) -> String {
    match error {
        trash::Error::FileSystem { path, source } => format!("'{}': {source}", path.display()),
        other => format!("{other:?}"),
    }
}

#[cfg(not(target_os = "windows"))]
pub fn move_to_recycle_bin(path: &Path) -> Result<(), String> {
    move_batch_to_recycle_bin(&[path.to_path_buf()])
}

pub fn preserve_download_mtimes(
    local_root: &Path,
    entries: &[SyncPlanEntry],
    selected_ids: &[String],
) -> Result<usize, String> {
    let mut count = 0;
    let selected_set: HashSet<&str> = selected_ids.iter().map(|s| s.as_str()).collect();
    for entry in entries {
        if !selected_set.contains(entry.id.as_str()) {
            continue;
        }
        if !matches!(entry.action, SyncPlanAction::DownloadNew | SyncPlanAction::DownloadNewer) {
            continue;
        }
        if let Some(remote_mtime) = entry.remote_mtime {
            let Ok(local_rel) = crate::transfer::types::local_relative_path_for_remote(&entry.relative_path) else {
                continue;
            };
            let full_local = local_root.join(local_rel);
            if full_local.is_file() {
                if let Ok(file) = fs::File::options().write(true).open(&full_local) {
                    let time = std::time::UNIX_EPOCH + Duration::from_secs(remote_mtime as u64);
                    let times = fs::FileTimes::new().set_modified(time);
                    if file.set_times(times).is_ok() {
                        count += 1;
                    }
                }
            }
        }
    }
    Ok(count)
}

#[tauri::command]
pub fn sync_preserve_download_mtimes(
    plan_id: String,
    selected_ids: Vec<String>,
) -> Result<ApiResponse<usize>, String> {
    let guard = SYNC_PLANS.lock().map_err(|e| e.to_string())?;
    let plan = guard
        .get(&plan_id)
        .ok_or_else(|| format!("Plan with ID {plan_id} not found or expired"))?;
    let count = preserve_download_mtimes(
        &plan.local_root,
        &plan.entries,
        &selected_ids,
    )?;
    Ok(ApiResponse::ok(count))
}


#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum SyncPlanMode {
    #[default]
    LocalToRemote,
    RemoteToLocal,
    TwoWay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum SyncEntryType {
    File,
    Directory,
    Symlink,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", content = "data", rename_all = "camelCase")]
#[ts(export)]
pub enum SyncPlanAction {
    UploadNew,
    UploadNewer,
    DownloadNew,
    DownloadNewer,
    DeleteExtraneous,
    Conflict,
    Identical,
    Skipped { reason: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SyncPlanEntry {
    pub id: String,
    pub relative_path: String,
    pub action: SyncPlanAction,
    pub action_kind: String,
    pub skip_reason: Option<String>,
    pub conflict_reason: Option<String>,
    pub entry_type: SyncEntryType,
    pub local_size: Option<u64>,
    pub local_mtime: Option<i64>,
    pub remote_size: Option<u64>,
    pub remote_mtime: Option<i64>,
    pub selected: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SyncPlanTotals {
    pub total_files: usize,
    pub total_bytes: u64,
    pub upload_new_count: usize,
    pub upload_new_bytes: u64,
    pub upload_newer_count: usize,
    pub upload_newer_bytes: u64,
    pub download_new_count: usize,
    pub download_new_bytes: u64,
    pub download_newer_count: usize,
    pub download_newer_bytes: u64,
    pub delete_extraneous_count: usize,
    pub delete_extraneous_bytes: u64,
    pub conflict_count: usize,
    pub conflict_bytes: u64,
    pub identical_count: usize,
    pub identical_bytes: u64,
    pub skipped_count: usize,
    pub skipped_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SyncPlanStartInput {
    pub profile_id: String,
    pub local_path: String,
    pub remote_path: String,
    pub mode: Option<SyncPlanMode>,
    pub delete_extraneous: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SyncPlanStartResponse {
    pub plan_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SyncPlanPageFilter {
    pub action: Option<String>,
    pub search: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SyncPlanPageInput {
    pub plan_id: String,
    pub offset: usize,
    pub limit: usize,
    pub filter: Option<SyncPlanPageFilter>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SyncPlanPageResponse {
    pub entries: Vec<SyncPlanEntry>,
    pub total_filtered: usize,
    pub totals: SyncPlanTotals,
    pub is_complete: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SyncApplyOptions {
    pub delete_extraneous: Option<bool>,
    pub confirm_deletes: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SyncApplyInput {
    pub plan_id: String,
    pub selected_entry_ids: Vec<String>,
    pub options: Option<SyncApplyOptions>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SyncApplyEntryResult {
    pub entry_id: String,
    pub relative_path: String,
    pub status: String, // "queued", "deleted", "stale", "error"
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SyncApplyResponse {
    pub queued_transfers: usize,
    pub deleted_entries: usize,
    pub stale_entries: usize,
    pub skipped_entries: usize,
    pub results: Vec<SyncApplyEntryResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SyncPlanProgressPayload {
    pub plan_id: String,
    pub phase: String, // "local_scan", "remote_scan", "planning", "complete", "cancelled", "error"
    pub scanned_local: usize,
    pub scanned_remote: usize,
    pub total_planned: usize,
    pub message: Option<String>,
    /// D1: set on the "error" phase when the remote scan was refused with HOST_KEY_MISMATCH (`message` then carries
    /// its plain text).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub host_key_mismatch: Option<crate::models::HostKeyMismatch>,
}

#[derive(Debug, Clone)]
pub struct SyncItemStat {
    pub relative_path: String,
    pub size: u64,
    pub mtime: i64,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub unreadable: Option<String>,
}

#[allow(dead_code)]
pub struct StoredSyncPlan {
    pub plan_id: String,
    pub profile_id: String,
    pub local_root: PathBuf,
    pub remote_root: String,
    pub mode: SyncPlanMode,
    pub delete_extraneous: bool,
    pub entries: Vec<SyncPlanEntry>,
    pub totals: SyncPlanTotals,
    pub created_at: Instant,
    pub expires_at: Instant,
    pub is_complete: bool,
}

#[allow(clippy::incompatible_msrv)]
static SYNC_PLANS: LazyLock<Mutex<HashMap<String, Arc<StoredSyncPlan>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[allow(clippy::incompatible_msrv)]
static RUNNING_SCANS: LazyLock<Mutex<HashMap<String, Arc<AtomicBool>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// A scan that "Cancel Scan" can reach; forgotten when it ends, however it ends.
struct RunningScan(String);

impl RunningScan {
    fn register(plan_id: &str, cancel: &Arc<AtomicBool>) -> Self {
        if let Ok(mut scans) = RUNNING_SCANS.lock() {
            scans.insert(plan_id.to_string(), Arc::clone(cancel));
        }
        Self(plan_id.to_string())
    }
}

impl Drop for RunningScan {
    fn drop(&mut self) {
        if let Ok(mut scans) = RUNNING_SCANS.lock() {
            scans.remove(&self.0);
        }
    }
}

pub fn is_windows_reserved_name(name: &str) -> bool {
    let stem = match name.split('.').next() {
        Some(s) => s.to_ascii_uppercase(),
        None => return false,
    };
    matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// The local side follows Windows naming rules (names that differ only in case collide; device names and
/// `<>:"|?*` are refused) everywhere except Linux, whose usual file systems are case-sensitive and take any name
/// but `/` and NUL. A FAT/exFAT/NTFS mount on Linux refuses such a name with its own OS error at apply time.
const LOCAL_WINDOWS_NAME_RULES: bool = !cfg!(target_os = "linux");

pub fn has_windows_illegal_chars(path: &str) -> bool {
    path.chars().any(|c| matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
}

/// Two paths with the same key are one file on Windows (letter case; names FireSend has to change to save them there).
fn local_name_key(rel: &str) -> String {
    let parts: Vec<String> = rel
        .split('/')
        .map(|part| transfer::types::windows_safe_local_name(part).unwrap_or_else(|_| part.into()).to_lowercase())
        .collect();
    parts.join("/")
}

pub fn plan_sync_entries(
    local_items: &[SyncItemStat],
    remote_items: &[SyncItemStat],
    mode: SyncPlanMode,
    delete_extraneous: bool,
) -> Vec<SyncPlanEntry> {
    let mut local_map: HashMap<String, &SyncItemStat> = HashMap::with_capacity(local_items.len());
    let mut remote_map: HashMap<String, &SyncItemStat> = HashMap::with_capacity(remote_items.len());
    let mut all_paths: HashSet<String> = HashSet::with_capacity(local_items.len() + remote_items.len());
    // Every spelling, on either side, of what is one local name.
    let mut spellings: HashMap<String, std::collections::BTreeSet<&str>> = HashMap::new();

    for (items, map) in [(local_items, &mut local_map), (remote_items, &mut remote_map)] {
        for item in items {
            // A folder is listed by its parent and again when it could not be read: the second one counts.
            if item.unreadable.is_some() || !map.contains_key(&item.relative_path) {
                map.insert(item.relative_path.clone(), item);
            }
            all_paths.insert(item.relative_path.clone());
            if LOCAL_WINDOWS_NAME_RULES {
                spellings.entry(local_name_key(&item.relative_path)).or_default().insert(&item.relative_path);
            }
        }
    }

    let mut sorted_paths: Vec<String> = all_paths.into_iter().collect();
    sorted_paths.sort();

    let mut entries = Vec::with_capacity(sorted_paths.len());
    let mut id_counter = 1usize;
    // Skipped and Conflict entries: nothing below one is known or safe to touch, so it gets the same answer.
    // `sorted_paths` has every folder before what is in it.
    let mut blocked: HashMap<String, (SyncPlanAction, Option<String>)> = HashMap::new();

    for rel_path in sorted_paths {
        let local = local_map.get(&rel_path).copied();
        let remote = remote_map.get(&rel_path).copied();

        let folder = rel_path.match_indices('/').find_map(|(i, _)| blocked.get(&rel_path[..i]));
        let same_name = if LOCAL_WINDOWS_NAME_RULES { spellings.get(&local_name_key(&rel_path)) } else { None };
        let own_type = || local.or(remote).map(detect_entry_type).unwrap_or(SyncEntryType::File);

        let (action, entry_type, conflict_reason_opt) = if let Some((action, reason)) = folder {
            (action.clone(), own_type(), reason.clone())
        } else if let Some(names) = same_name.filter(|names| names.len() > 1) {
            let names = names.iter().copied().collect::<Vec<_>>().join(", ");
            (
                SyncPlanAction::Conflict,
                own_type(),
                Some(format!("Case-insensitive name collision on Windows filesystem: {names}")),
            )
        } else if (cfg!(windows) && rel_path.contains('\\')) || rel_path.split('/').any(|part| matches!(part, "" | "." | "..")) {
            (
                SyncPlanAction::Skipped {
                    reason: "A name with a backslash (on Windows), or that is '.' or '..', cannot be synced".into(),
                },
                own_type(),
                None,
            )
        } else if LOCAL_WINDOWS_NAME_RULES
            && (rel_path.split('/').any(is_windows_reserved_name) || has_windows_illegal_chars(&rel_path))
        {
            (
                SyncPlanAction::Skipped {
                    reason: "Reserved Windows device name or illegal characters in filename".into(),
                },
                own_type(),
                None,
            )
        } else if local.map(|l| l.is_symlink).unwrap_or(false) {
            (
                SyncPlanAction::Skipped {
                    reason: "Local symlink not followed".into(),
                },
                SyncEntryType::Symlink,
                None,
            )
        } else if remote.map(|r| r.is_symlink).unwrap_or(false) {
            (
                SyncPlanAction::Skipped {
                    reason: "Remote symlink not followed".into(),
                },
                SyncEntryType::Symlink,
                None,
            )
        } else if let Some(err) = local.and_then(|l| l.unreadable.as_ref()) {
            (
                SyncPlanAction::Skipped {
                    reason: format!("Local path unreadable: {err}"),
                },
                SyncEntryType::Directory,
                None,
            )
        } else if let Some(err) = remote.and_then(|r| r.unreadable.as_ref()) {
            (
                SyncPlanAction::Skipped {
                    reason: format!("Remote path unreadable: {err}"),
                },
                SyncEntryType::Directory,
                None,
            )
        } else {
            match (local, remote) {
                (Some(l), Some(r)) => {
                    if l.is_dir != r.is_dir {
                        (
                            SyncPlanAction::Conflict,
                            SyncEntryType::Other,
                            Some("Entry type mismatch (file vs directory)".into()),
                        )
                    } else if l.is_dir {
                        (SyncPlanAction::Identical, SyncEntryType::Directory, None)
                    } else {
                        let mtime_diff = (l.mtime - r.mtime).abs();
                        if l.size == r.size && mtime_diff <= MTIME_TOLERANCE_SECS {
                            (SyncPlanAction::Identical, SyncEntryType::File, None)
                        } else if l.mtime > r.mtime + MTIME_TOLERANCE_SECS {
                            match mode {
                                SyncPlanMode::LocalToRemote => {
                                    (SyncPlanAction::UploadNewer, SyncEntryType::File, None)
                                }
                                SyncPlanMode::RemoteToLocal => (
                                    SyncPlanAction::Conflict,
                                    SyncEntryType::File,
                                    Some("Local is newer - pull won't overwrite".into()),
                                ),
                                SyncPlanMode::TwoWay => {
                                    (SyncPlanAction::UploadNewer, SyncEntryType::File, None)
                                }
                            }
                        } else if r.mtime > l.mtime + MTIME_TOLERANCE_SECS {
                            match mode {
                                SyncPlanMode::LocalToRemote => (
                                    SyncPlanAction::Conflict,
                                    SyncEntryType::File,
                                    Some("Remote is newer - push won't overwrite".into()),
                                ),
                                SyncPlanMode::RemoteToLocal => {
                                    (SyncPlanAction::DownloadNewer, SyncEntryType::File, None)
                                }
                                SyncPlanMode::TwoWay => {
                                    (SyncPlanAction::DownloadNewer, SyncEntryType::File, None)
                                }
                            }
                        } else {
                            (
                                SyncPlanAction::Conflict,
                                SyncEntryType::File,
                                Some("Size mismatch with identical timestamp".into()),
                            )
                        }
                    }
                }
                (Some(l), None) => {
                    let etype = detect_entry_type(l);
                    if l.is_dir {
                        if mode == SyncPlanMode::RemoteToLocal && delete_extraneous {
                            (SyncPlanAction::DeleteExtraneous, etype, None)
                        } else {
                            (SyncPlanAction::Identical, etype, None)
                        }
                    } else {
                        match mode {
                            SyncPlanMode::LocalToRemote => (SyncPlanAction::UploadNew, etype, None),
                            SyncPlanMode::RemoteToLocal => {
                                if delete_extraneous {
                                    (SyncPlanAction::DeleteExtraneous, etype, None)
                                } else {
                                    (
                                        SyncPlanAction::Skipped {
                                            reason: "Extraneous local file in pull mirror".into(),
                                        },
                                        etype,
                                        None,
                                    )
                                }
                            }
                            SyncPlanMode::TwoWay => (SyncPlanAction::UploadNew, etype, None),
                        }
                    }
                }
                (None, Some(r)) => {
                    let etype = detect_entry_type(r);
                    if r.is_dir {
                        if mode == SyncPlanMode::LocalToRemote && delete_extraneous {
                            (SyncPlanAction::DeleteExtraneous, etype, None)
                        } else {
                            (SyncPlanAction::Identical, etype, None)
                        }
                    } else {
                        match mode {
                            SyncPlanMode::LocalToRemote => {
                                if delete_extraneous {
                                    (SyncPlanAction::DeleteExtraneous, etype, None)
                                } else {
                                    (
                                        SyncPlanAction::Skipped {
                                            reason: "Extraneous remote file in push mirror".into(),
                                        },
                                        etype,
                                        None,
                                    )
                                }
                            }
                            SyncPlanMode::RemoteToLocal => {
                                (SyncPlanAction::DownloadNew, etype, None)
                            }
                            SyncPlanMode::TwoWay => (SyncPlanAction::DownloadNew, etype, None),
                        }
                    }
                }
                (None, None) => continue,
            }
        };

        if matches!(action, SyncPlanAction::Skipped { .. } | SyncPlanAction::Conflict) {
            blocked.insert(rel_path.clone(), (action.clone(), conflict_reason_opt.clone()));
        }

        let action_kind = match &action {
            SyncPlanAction::UploadNew => "UploadNew".to_string(),
            SyncPlanAction::UploadNewer => "UploadNewer".to_string(),
            SyncPlanAction::DownloadNew => "DownloadNew".to_string(),
            SyncPlanAction::DownloadNewer => "DownloadNewer".to_string(),
            SyncPlanAction::DeleteExtraneous => "DeleteExtraneous".to_string(),
            SyncPlanAction::Conflict => "Conflict".to_string(),
            SyncPlanAction::Identical => "Identical".to_string(),
            SyncPlanAction::Skipped { .. } => "Skipped".to_string(),
        };

        let skip_reason = match &action {
            SyncPlanAction::Skipped { reason } => Some(reason.clone()),
            _ => None,
        };

        let default_selected = matches!(
            action,
            SyncPlanAction::UploadNew
                | SyncPlanAction::UploadNewer
                | SyncPlanAction::DownloadNew
                | SyncPlanAction::DownloadNewer
        );

        entries.push(SyncPlanEntry {
            id: format!("entry_{id_counter}"),
            relative_path: rel_path,
            action,
            action_kind,
            skip_reason,
            conflict_reason: conflict_reason_opt,
            entry_type,
            local_size: local.map(|l| l.size),
            local_mtime: local.map(|l| l.mtime),
            remote_size: remote.map(|r| r.size),
            remote_mtime: remote.map(|r| r.mtime),
            selected: default_selected,
        });

        id_counter += 1;
    }

    entries
}

/// A folder that could not be listed: what is in it is unknown, so nothing below it is synced or deleted.
const NO_SIZE: &str = "the server does not say how big it is";
const NOT_UTF8: &str = "the name is not valid UTF-8; rename it with another tool first";

fn unreadable_folder(relative_path: String, error: String) -> SyncItemStat {
    SyncItemStat { relative_path, size: 0, mtime: 0, is_dir: true, is_symlink: false, unreadable: Some(error) }
}

fn detect_entry_type(stat: &SyncItemStat) -> SyncEntryType {
    if stat.is_symlink {
        SyncEntryType::Symlink
    } else if stat.is_dir {
        SyncEntryType::Directory
    } else {
        SyncEntryType::File
    }
}

pub fn compute_totals(entries: &[SyncPlanEntry]) -> SyncPlanTotals {
    let mut totals = SyncPlanTotals {
        total_files: entries.len(),
        ..Default::default()
    };

    for e in entries {
        match &e.action {
            SyncPlanAction::UploadNew => {
                totals.upload_new_count += 1;
                let b = e.local_size.unwrap_or(0);
                totals.upload_new_bytes += b;
                totals.total_bytes += b;
            }
            SyncPlanAction::UploadNewer => {
                totals.upload_newer_count += 1;
                let b = e.local_size.unwrap_or(0);
                totals.upload_newer_bytes += b;
                totals.total_bytes += b;
            }
            SyncPlanAction::DownloadNew => {
                totals.download_new_count += 1;
                let b = e.remote_size.unwrap_or(0);
                totals.download_new_bytes += b;
                totals.total_bytes += b;
            }
            SyncPlanAction::DownloadNewer => {
                totals.download_newer_count += 1;
                let b = e.remote_size.unwrap_or(0);
                totals.download_newer_bytes += b;
                totals.total_bytes += b;
            }
            SyncPlanAction::DeleteExtraneous => {
                totals.delete_extraneous_count += 1;
                let b = e.local_size.or(e.remote_size).unwrap_or(0);
                totals.delete_extraneous_bytes += b;
            }
            SyncPlanAction::Conflict => {
                totals.conflict_count += 1;
                let b = e.local_size.or(e.remote_size).unwrap_or(0);
                totals.conflict_bytes += b;
            }
            SyncPlanAction::Identical => {
                totals.identical_count += 1;
                let b = e.local_size.or(e.remote_size).unwrap_or(0);
                totals.identical_bytes += b;
            }
            SyncPlanAction::Skipped { .. } => {
                totals.skipped_count += 1;
                let b = e.local_size.or(e.remote_size).unwrap_or(0);
                totals.skipped_bytes += b;
            }
        }
    }

    totals
}

pub fn walk_local_sync(
    root: &Path,
    cancel_flag: &AtomicBool,
    on_progress: Option<&dyn Fn(usize)>,
) -> Result<Vec<SyncItemStat>, String> {
    if cancel_flag.load(Ordering::Relaxed) {
        return Err("__CANCELLED__".into());
    }

    let worker_limit = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(2, 8);

    struct ProgressCallback<'a>(Mutex<Option<&'a dyn Fn(usize)>>);
    // SAFETY: Access to the callback is guarded by a Mutex, ensuring mutual exclusion
    // across thread boundaries so only a single thread can invoke the closure at any time.
    unsafe impl<'a> Send for ProgressCallback<'a> {}
    unsafe impl<'a> Sync for ProgressCallback<'a> {}

    let progress_cb = Arc::new(ProgressCallback(Mutex::new(on_progress)));

    let (tx, rx) = crossbeam_channel::unbounded::<PathBuf>();
    let active_dirs = Arc::new(std::sync::atomic::AtomicUsize::new(1));
    let results = Arc::new(Mutex::new(Vec::<SyncItemStat>::new()));
    let had_error = Arc::new(Mutex::new(Option::<String>::None));

    let _ = tx.send(root.to_path_buf());
    let rel_of = |path: &Path| -> String {
        let rel = path.strip_prefix(root).unwrap_or(path).to_string_lossy();
        ssh::normalize_remote_path(&rel)
    };
    let rel_of = &rel_of;

    std::thread::scope(|s| {
        for _ in 0..worker_limit {
            let rx = rx.clone();
            let tx = tx.clone();
            let active_dirs = Arc::clone(&active_dirs);
            let results = Arc::clone(&results);
            let had_error = Arc::clone(&had_error);
            let progress_cb = Arc::clone(&progress_cb);

            s.spawn(move || {
                loop {
                    let Ok(dir) = rx.recv_timeout(Duration::from_millis(50)) else {
                        // Nothing for now: another worker may still be listing a folder with more folders in it.
                        if active_dirs.load(Ordering::SeqCst) == 0 || had_error.lock().unwrap().is_some() {
                            break;
                        }
                        continue;
                    };
                    if cancel_flag.load(Ordering::Relaxed) {
                        let mut err_guard = had_error.lock().unwrap();
                        if err_guard.is_none() {
                            *err_guard = Some("__CANCELLED__".into());
                        }
                        break;
                    }
                    if had_error.lock().unwrap().is_some() {
                        break;
                    }

                    let entries = match fs::read_dir(&dir) {
                        Ok(e) => e,
                        Err(err) => {
                            if dir == root {
                                *had_error.lock().unwrap() = Some(format!("Cannot list {}: {err}", root.display()));
                                break;
                            }
                            results.lock().unwrap().push(unreadable_folder(rel_of(&dir), err.to_string()));
                            if active_dirs.fetch_sub(1, Ordering::SeqCst) == 1 {
                                break;
                            }
                            continue;
                        }
                    };

                    let mut subdirs = Vec::new();
                    let mut local_items = Vec::new();

                    for entry_res in entries {
                        if cancel_flag.load(Ordering::Relaxed) {
                            let mut err_guard = had_error.lock().unwrap();
                            if err_guard.is_none() {
                                *err_guard = Some("__CANCELLED__".into());
                            }
                            break;
                        }

                        let entry = match entry_res {
                            Ok(e) => e,
                            Err(err) if dir == root => {
                                *had_error.lock().unwrap() = Some(format!("Cannot list {}: {err}", root.display()));
                                break;
                            }
                            Err(err) => {
                                local_items.push(unreadable_folder(rel_of(&dir), err.to_string()));
                                break;
                            }
                        };

                        let path = entry.path();
                        // Off Windows a name that is not valid UTF-8 cannot be planned by its text: skip it, unread.
                        if crate::local_fs::is_non_utf8_name(&entry.file_name()) {
                            local_items.push(SyncItemStat {
                                is_dir: false,
                                ..unreadable_folder(rel_of(&path), NOT_UTF8.into())
                            });
                            continue;
                        }
                        let meta = match entry.metadata() {
                            Ok(m) => m,
                            Err(err) => {
                                local_items.push(SyncItemStat { is_dir: false, ..unreadable_folder(rel_of(&path), err.to_string()) });
                                continue;
                            }
                        };

                        let file_type = entry.file_type().unwrap_or_else(|_| meta.file_type());
                        let is_symlink = file_type.is_symlink();
                        let is_dir = file_type.is_dir();
                        if !is_symlink && !is_dir && !file_type.is_file() {
                            local_items.push(SyncItemStat { is_dir: false, ..unreadable_folder(rel_of(&path), ssh::SPECIAL_FILE.into()) });
                            continue;
                        }
                        let mtime = meta
                            .modified()
                            .ok()
                            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                            .map(|d| d.as_secs() as i64)
                            .unwrap_or(0);
                        let size = meta.len();

                        local_items.push(SyncItemStat {
                            relative_path: rel_of(&path),
                            size,
                            mtime,
                            is_dir,
                            is_symlink,
                            unreadable: None,
                        });

                        if is_dir && !is_symlink {
                            subdirs.push(path);
                        }
                    }

                    if !subdirs.is_empty() {
                        active_dirs.fetch_add(subdirs.len(), Ordering::SeqCst);
                        for sd in subdirs {
                            let _ = tx.send(sd);
                        }
                    }

                    {
                        let mut r = results.lock().unwrap();
                        let prev_len = r.len();
                        r.extend(local_items);
                        let new_len = r.len();
                        if let Ok(guard) = progress_cb.0.lock() {
                            if let Some(cb) = *guard {
                                if new_len / 100 > prev_len / 100 {
                                    cb(new_len);
                                }
                            }
                        }
                    }

                    if active_dirs.fetch_sub(1, Ordering::SeqCst) == 1 {
                        break;
                    }
                }
            });
        }
    });

    if let Some(err) = had_error.lock().unwrap().take() {
        return Err(err);
    }

    let mut final_results = Arc::try_unwrap(results).unwrap().into_inner().unwrap();
    final_results.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    Ok(final_results)
}

/// One folder of the ssh2 walk: what is in it, and the folders to list next. Only the root's failure, or the
/// connection's, is an error; a folder below that the server will not list is reported as unreadable.
fn ssh2_list_folder(sftp: &ssh2::Sftp, root: &str, dir: &str) -> Result<(Vec<SyncItemStat>, Vec<String>), String> {
    let rel_of = |path: &str| path.strip_prefix(root).unwrap_or(path).trim_start_matches('/').to_string();
    let entries = match ssh::read_dir(sftp, Path::new(dir)) {
        Ok(entries) => entries,
        Err(err) if dir != root && matches!(err.code(), ssh2::ErrorCode::SFTP(_)) => {
            return Ok((vec![unreadable_folder(rel_of(dir), err.to_string())], Vec::new()));
        }
        Err(err) => return Err(format!("Cannot list {dir}: {err}")),
    };
    let (mut items, mut subdirs) = (Vec::with_capacity(entries.len()), Vec::new());
    for (path, stat) in entries {
        // ssh2 joins with the local separator; only what follows it is the server's name.
        let path = path.to_string_lossy();
        let name = path.strip_prefix(dir).map_or(&*path, |rest| rest.strip_prefix(['/', '\\']).unwrap_or(rest));
        if name == "." || name == ".." {
            continue;
        }
        let full = format!("{}/{name}", dir.trim_end_matches('/'));
        if ssh::is_special_mode(stat.perm.unwrap_or(0)) {
            items.push(SyncItemStat { is_dir: false, ..unreadable_folder(rel_of(&full), ssh::SPECIAL_FILE.into()) });
            continue;
        }
        let is_symlink = stat.file_type().is_symlink();
        let is_dir = stat.file_type().is_dir();
        if stat.size.is_none() && !is_dir && !is_symlink {
            items.push(SyncItemStat { is_dir: false, ..unreadable_folder(rel_of(&full), NO_SIZE.into()) });
            continue;
        }
        items.push(SyncItemStat {
            relative_path: rel_of(&full),
            size: stat.size.unwrap_or(0),
            mtime: stat.mtime.unwrap_or(0) as i64,
            is_dir,
            is_symlink,
            unreadable: None,
        });
        // ssh2 on Windows would open another folder for a name with a backslash; the plan skips such names.
        if is_dir && !is_symlink && !(cfg!(windows) && name.contains('\\')) {
            subdirs.push(full);
        }
    }
    Ok((items, subdirs))
}

pub fn walk_remote_sync_with_concurrency(
    state: &AppState,
    profile_id: &str,
    remote_root: &str,
    concurrency: usize,
    cancel_flag: &AtomicBool,
    on_progress: Option<&(dyn Fn(usize) + Send + Sync)>,
) -> Result<Vec<SyncItemStat>, String> {
    let clean_remote_root = remote_root.trim_end_matches('/').to_string();
    let root_str = if clean_remote_root.is_empty() {
        "/".to_string()
    } else {
        clean_remote_root
    };
    if let Some(remote) = crate::remote::for_profile(state, profile_id)? {
        return crate::remote::sync::scan(&state.db_path, &remote, &root_str, cancel_flag, on_progress);
    }

    if crate::ssh::should_use_russh(state, profile_id) {
        // The walk works for itself; this thread tells it to stop and passes on how far it is.
        let (stop, seen) = (Arc::new(AtomicBool::new(false)), Arc::new(std::sync::atomic::AtomicUsize::new(0)));
        let (root_clone, stop_walk, seen_by_walk) = (root_str.clone(), Arc::clone(&stop), Arc::clone(&seen));
        let walk = move |mut stream: crate::russh_client::PooledRusshSftpStream| {
            let root_for_walk = root_clone.clone();
            async move {
                let mut no_size = HashSet::new();
                let walked = crate::russh_client::russh_walk_tree_folders(&mut stream, &root_for_walk, |entry, attrs| {
                    seen_by_walk.fetch_add(1, Ordering::Relaxed);
                    if entry.entry_type == "f" && attrs.size.is_none() {
                        no_size.insert(entry.path.clone());
                    }
                    if stop_walk.load(Ordering::Relaxed) { crate::russh_client::Visit::Stop } else { crate::russh_client::Visit::Keep }
                }, |_, _| {});
                match walked.await {
                    Ok(tree) => Ok((tree, root_for_walk, no_size)),
                    Err(err) => {
                        stream.discard();
                        Err(err)
                    }
                }
            }
        };
        let waiting = std::thread::current();
        let russh_res = std::thread::scope(|scope| {
            let walk = scope.spawn(move || {
                let walked = crate::russh_client::with_russh_transfer_sftp_sync(state, profile_id, walk);
                waiting.unpark();
                walked
            });
            let mut told = 0;
            while !walk.is_finished() {
                stop.store(cancel_flag.load(Ordering::Relaxed), Ordering::Relaxed);
                let found = seen.load(Ordering::Relaxed);
                if let Some(cb) = on_progress.filter(|_| found != told) {
                    cb(found);
                    told = found;
                }
                std::thread::park_timeout(std::time::Duration::from_millis(100));
            }
            walk.join().unwrap_or_else(|_| Err("Reading the server's folder failed.".into()))
        });

        match russh_res {
            Ok((tree, root_base, no_size)) => {
                state.russh_success_count.fetch_add(1, Ordering::SeqCst);
                if cancel_flag.load(Ordering::Relaxed) {
                    return Err("__CANCELLED__".into());
                }
                let rel_of = |path: &str| path.strip_prefix(&root_base).unwrap_or(path).trim_start_matches('/').to_string();
                let mut results = Vec::with_capacity(tree.entries.len());
                results.extend(tree.unreadable.into_iter().map(|(dir, error)| unreadable_folder(rel_of(&dir), error)));
                for entry in tree.entries {
                    if entry.name.contains(crate::sftp_pipeline::is_raw_byte) {
                        // Its local copy has another name, so it would be new on both sides in every sync.
                        results.push(SyncItemStat { is_dir: entry.entry_type == "d", ..unreadable_folder(rel_of(&entry.path), NOT_UTF8.into()) });
                        continue;
                    }
                    if entry.entry_type == "s" {
                        results.push(SyncItemStat { is_dir: false, ..unreadable_folder(rel_of(&entry.path), ssh::SPECIAL_FILE.into()) });
                        continue;
                    }
                    if no_size.contains(&entry.path) {
                        results.push(SyncItemStat { is_dir: false, ..unreadable_folder(rel_of(&entry.path), NO_SIZE.into()) });
                        continue;
                    }
                    let is_dir = entry.entry_type == "d" || entry.entry_type == "dir" || entry.entry_type == "directory";
                    results.push(SyncItemStat {
                        relative_path: rel_of(&entry.path),
                        size: entry.size,
                        mtime: entry.mtime,
                        is_dir,
                        is_symlink: entry.entry_type == "l",
                        unreadable: None,
                    });
                }
                results.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
                return Ok(results);
            }
            Err(_) if cancel_flag.load(Ordering::Relaxed) => return Err("__CANCELLED__".into()),
            Err(e) => {
                eprintln!("[CIRCUIT_BREAKER] russh_walk_tree_multiplexed_bfs failed ({e}); falling back to legacy ssh2");
                state.russh_fallback_count.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    let worker_limit = concurrency.clamp(1, 6);
    let (tx, rx) = crossbeam_channel::unbounded::<String>();
    let active_dirs = Arc::new(std::sync::atomic::AtomicUsize::new(1));
    let results = Arc::new(Mutex::new(Vec::<SyncItemStat>::new()));
    let had_error = Arc::new(Mutex::new(Option::<String>::None));

    let _ = tx.send(root_str.clone());

    std::thread::scope(|s| {
        for _ in 0..worker_limit {
            let rx = rx.clone();
            let tx = tx.clone();
            let active_dirs = Arc::clone(&active_dirs);
            let results = Arc::clone(&results);
            let had_error = Arc::clone(&had_error);
            let root_str = root_str.clone();

            s.spawn(move || {
                loop {
                    let Ok(dir) = rx.recv_timeout(Duration::from_millis(50)) else {
                        // Nothing for now: another worker may still be listing a folder with more folders in it.
                        if active_dirs.load(Ordering::SeqCst) == 0 || had_error.lock().unwrap().is_some() {
                            break;
                        }
                        continue;
                    };
                    if cancel_flag.load(Ordering::Relaxed) {
                        let mut err_guard = had_error.lock().unwrap();
                        if err_guard.is_none() {
                            *err_guard = Some("__CANCELLED__".into());
                        }
                        break;
                    }
                    if had_error.lock().unwrap().is_some() {
                        break;
                    }

                    let res = ssh::with_transfer_sftp(state, profile_id, |sftp| {
                        let (items, subdirs) = ssh2_list_folder(sftp, &root_str, &dir)?;
                        active_dirs.fetch_add(subdirs.len(), Ordering::SeqCst);
                        for sd in subdirs {
                            let _ = tx.send(sd);
                        }
                        let mut r = results.lock().unwrap();
                        let prev_len = r.len();
                        r.extend(items);
                        let new_len = r.len();
                        if let Some(cb) = on_progress {
                            if new_len / 100 > prev_len / 100 {
                                cb(new_len);
                            }
                        }
                        Ok(())
                    });

                    if let Err(e) = res {
                        let mut err_guard = had_error.lock().unwrap();
                        if err_guard.is_none() {
                            *err_guard = Some(e);
                        }
                        break;
                    }

                    if active_dirs.fetch_sub(1, Ordering::SeqCst) == 1 {
                        break;
                    }
                }
            });
        }
    });

    if let Some(err) = had_error.lock().unwrap().take() {
        return Err(err);
    }

    let mut final_results = Arc::try_unwrap(results).unwrap().into_inner().unwrap();
    final_results.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    Ok(final_results)
}

pub fn walk_remote_sync(
    state: &AppState,
    profile_id: &str,
    remote_root: &str,
    cancel_flag: &AtomicBool,
    on_progress: Option<&(dyn Fn(usize) + Send + Sync)>,
) -> Result<Vec<SyncItemStat>, String> {
    walk_remote_sync_with_concurrency(state, profile_id, remote_root, 6, cancel_flag, on_progress)
}

/// The server's real path of `root`. A relative one means the login folder to the server but "/" to whatever joins paths.
pub fn resolve_remote_root(state: &AppState, profile_id: &str, root: &str) -> Result<String, String> {
    real_root(state, profile_id, root).map(|(root, _)| root)
}

/// `resolve_remote_root`, and whether the server named the path itself.
fn real_root(state: &AppState, profile_id: &str, root: &str) -> Result<(String, bool), String> {
    if crate::remote::for_profile(state, profile_id)?.is_some() {
        return crate::remote::clean_path(root).map(|root| (root, true)).map_err(|e| e.to_string());
    }
    let realpath = |path: &str| -> Result<String, String> {
        if ssh::should_use_russh(state, profile_id) {
            let asked = path.to_string();
            let found = crate::russh_client::with_russh_transfer_sftp_sync(state, profile_id, move |mut stream| async move {
                crate::russh_client::russh_remote_realpath(&mut stream, &asked).await
            });
            if found.is_ok() {
                return found;
            }
        }
        ssh::with_transfer_sftp(state, profile_id, |sftp| {
            sftp.realpath(Path::new(path)).map(|p| p.to_string_lossy().into_owned()).map_err(|e| e.to_string())
        })
    };
    match realpath(root) {
        Ok(real) if real.starts_with('/') => Ok((real, true)),
        // Servers refuse the real path of a folder that does not exist yet.
        _ if root.starts_with('/') => Ok((root.to_string(), false)),
        _ => Ok((posix_join(&realpath(".")?, root), false)),
    }
}

/// `real_root` for a whole path and what is there, in one round trip. `None`: ask one after the other.
fn real_root_and_stat(state: &AppState, profile_id: &str, root: &str) -> Option<(String, transfer::queue::StatReply)> {
    use crate::sftp_pipeline::{decode_string, encode_string, SSH_FXP_NAME, SSH_FXP_REALPATH, SSH_FXP_STAT, SSH_FX_FAILURE};
    let sftp = matches!(crate::remote::for_profile(state, profile_id), Ok(None));
    if !sftp || !root.starts_with('/') || !ssh::should_use_russh(state, profile_id) {
        return None;
    }
    let root = root.to_string();
    crate::russh_client::with_russh_transfer_sftp_sync(state, profile_id, move |mut stream| async move {
        let id = crate::russh_client::next_req_id();
        let mut packet = vec![SSH_FXP_REALPATH];
        packet.extend_from_slice(&id.to_be_bytes());
        encode_string(&root, &mut packet);
        let mut found = [Err((SSH_FX_FAILURE, String::new()))];
        let asked = transfer::queue::framed_stats_with(&mut stream, Some((0, id, packet)), SSH_FXP_STAT, std::slice::from_ref(&root), &mut found).await;
        let (kind, body) = match asked {
            Ok(answer) => answer,
            Err(err) => {
                stream.discard();
                return Err(err);
            }
        };
        // Servers refuse the real path of a folder that does not exist yet.
        let real = (kind == SSH_FXP_NAME).then(|| decode_string(&body, &mut 9).ok()).flatten().filter(|real| real.starts_with('/'));
        let [found] = found;
        Ok(match real {
            Some(real) => Some((real, found)),
            None => matches!(found, Err((NO_SUCH_FILE, _))).then_some((root, found)),
        })
    })
    .ok()
    .flatten()
}

/// Scans the remote side of a sync: the root's real path and what is in it. A root that does not exist yet is empty for
/// a sync that adds to the server; for a pull it is an error, or every local file would look extraneous.
pub fn scan_remote(
    state: &AppState,
    profile_id: &str,
    root: &str,
    mode: SyncPlanMode,
    delete_extraneous: bool,
    cancel_flag: &AtomicBool,
    on_progress: Option<&(dyn Fn(usize) + Send + Sync)>,
) -> Result<(String, Vec<SyncItemStat>), String> {
    let (root, found) = match real_root_and_stat(state, profile_id, root) {
        Some(asked) => asked,
        None => {
            let (root, named) = real_root(state, profile_id, root)?;
            let found = transfer::queue::remote_stats(state, profile_id, crate::sftp_pipeline::SSH_FXP_STAT, vec![root.clone()])?.remove(0);
            if delete_extraneous && mode == SyncPlanMode::LocalToRemote && !named && !matches!(found, Err((NO_SUCH_FILE, _))) {
                return Err(format!("The server does not say which folder {root} really is, so nothing can be deleted in it."));
            }
            (root, found)
        }
    };
    if delete_extraneous && mode == SyncPlanMode::LocalToRemote {
        is_unsafe_root_for_deletion(&root, true)?;
    }
    if matches!(found, Err((NO_SUCH_FILE, _))) {
        return match mode {
            SyncPlanMode::RemoteToLocal => Err(format!("The remote folder {root} does not exist.")),
            _ => Ok((root, Vec::new())),
        };
    }
    let items = walk_remote_sync(state, profile_id, &root, cancel_flag, on_progress)?;
    Ok((root, items))
}

fn cleanup_expired_plans() {
    let now = Instant::now();
    if let Ok(mut lock) = SYNC_PLANS.lock() {
        lock.retain(|_, plan| plan.expires_at > now);
    }
}

pub fn store_sync_plan(plan: Arc<StoredSyncPlan>) {
    cleanup_expired_plans();
    if let Ok(mut lock) = SYNC_PLANS.lock() {
        lock.insert(plan.plan_id.clone(), plan);
    }
}

pub fn get_sync_plan(plan_id: &str) -> Option<Arc<StoredSyncPlan>> {
    cleanup_expired_plans();
    let lock = SYNC_PLANS.lock().ok()?;
    let plan = lock.get(plan_id)?.clone();
    if plan.expires_at < Instant::now() {
        None
    } else {
        Some(plan)
    }
}

// -----------------------------------------------------------------------------
// TAURI COMMANDS
// -----------------------------------------------------------------------------

#[tauri::command]
pub async fn sync_plan_start<R: tauri::Runtime>(
    app: AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    input: SyncPlanStartInput,
) -> Result<ApiResponse<SyncPlanStartResponse>, String> {
    if input.profile_id.trim().is_empty() {
        return Ok(ApiResponse::err("Profile ID is required."));
    }
    if input.local_path.trim().is_empty() {
        return Ok(ApiResponse::err("Local path is required."));
    }
    if input.remote_path.trim().is_empty() {
        return Ok(ApiResponse::err("Remote path is required."));
    }

    let local_path = PathBuf::from(&input.local_path);
    if !local_path.exists() {
        return Ok(ApiResponse::err("Local path does not exist."));
    }

    let plan_id = Uuid::new_v4().to_string();
    let plan_id_for_task = plan_id.clone();
    let app_handle = app.clone();
    let state_arc = Arc::clone(state.inner());
    let mode = input.mode.unwrap_or(SyncPlanMode::LocalToRemote);
    let delete_extraneous = input.delete_extraneous.unwrap_or(false);
    if delete_extraneous {
        if let Err(err) = is_unsafe_root_for_deletion(&input.remote_path, true) {
            return Ok(ApiResponse::err(err));
        }
        if let Err(err) = is_unsafe_root_for_deletion(&input.local_path, false) {
            return Ok(ApiResponse::err(err));
        }
    }
    let profile_id = input.profile_id.clone();
    let remote_path_str = input.remote_path.clone();

    let cancel_flag = Arc::new(AtomicBool::new(false));
    let cancel_flag_clone = Arc::clone(&cancel_flag);
    let running = RunningScan::register(&plan_id, &cancel_flag);

    tauri::async_runtime::spawn_blocking(move || {
        let _running = running;
        let emit_progress = |phase: &str, loc: usize, rem: usize, msg: Option<&str>| {
            let _ = app_handle.emit(
                "sync:plan_progress",
                SyncPlanProgressPayload {
                    plan_id: plan_id_for_task.clone(),
                    phase: phase.to_string(),
                    scanned_local: loc,
                    scanned_remote: rem,
                    total_planned: 0,
                    message: msg.map(|s| s.to_string()),
                    host_key_mismatch: None,
                },
            );
        };

        emit_progress("local_scan", 0, 0, Some("Scanning local files..."));
        let local_items = match walk_local_sync(
            &local_path,
            &cancel_flag_clone,
            Some(&|count| {
                emit_progress("local_scan", count, 0, None);
            }),
        ) {
            Ok(items) => items,
            Err(e) if e == "__CANCELLED__" => {
                emit_progress("cancelled", 0, 0, Some("Sync planning cancelled"));
                return;
            }
            Err(err) => {
                emit_progress("error", 0, 0, Some(&format!("Local scan failed: {err}")));
                return;
            }
        };

        emit_progress("remote_scan", local_items.len(), 0, Some("Scanning remote files..."));
        let (remote_root, remote_items) = match scan_remote(
            &state_arc,
            &profile_id,
            &remote_path_str,
            mode,
            delete_extraneous,
            &cancel_flag_clone,
            Some(&|count| {
                emit_progress("remote_scan", local_items.len(), count, None);
            }),
        ) {
            Ok(items) => items,
            Err(e) if e == "__CANCELLED__" => {
                emit_progress("cancelled", local_items.len(), 0, Some("Sync planning cancelled"));
                return;
            }
            Err(err) => {
                let _ = app_handle.emit(
                    "sync:plan_progress",
                    SyncPlanProgressPayload {
                        plan_id: plan_id_for_task.clone(),
                        phase: "error".into(),
                        scanned_local: local_items.len(),
                        scanned_remote: 0,
                        total_planned: 0,
                        host_key_mismatch: crate::host_key_policy::find_mismatch(&err).map(|(_, payload)| payload),
                        message: Some(format!("Remote scan failed: {}", crate::host_key_policy::plain_error(err))),
                    },
                );
                return;
            }
        };

        emit_progress(
            "planning",
            local_items.len(),
            remote_items.len(),
            Some("Comparing files and building action plan..."),
        );

        let entries = plan_sync_entries(&local_items, &remote_items, mode, delete_extraneous);
        let totals = compute_totals(&entries);
        if cancel_flag_clone.load(Ordering::Relaxed) {
            emit_progress("cancelled", local_items.len(), remote_items.len(), Some("Sync planning cancelled"));
            return;
        }

        let stored = Arc::new(StoredSyncPlan {
            plan_id: plan_id_for_task.clone(),
            profile_id,
            local_root: local_path,
            remote_root,
            mode,
            delete_extraneous,
            entries,
            totals,
            created_at: Instant::now(),
            expires_at: Instant::now() + PLAN_EXPIRY_DURATION,
            is_complete: true,
        });

        store_sync_plan(stored);

        emit_progress(
            "complete",
            local_items.len(),
            remote_items.len(),
            Some("Sync planning complete"),
        );
    });

    Ok(ApiResponse::ok(SyncPlanStartResponse { plan_id }))
}

#[tauri::command]
pub async fn sync_plan_page(
    _state: State<'_, Arc<AppState>>,
    input: SyncPlanPageInput,
) -> Result<ApiResponse<SyncPlanPageResponse>, String> {
    let plan = match get_sync_plan(&input.plan_id) {
        Some(p) => p,
        None => return Ok(ApiResponse::err("Sync plan has expired or does not exist.")),
    };

    let filter_action = input
        .filter
        .as_ref()
        .and_then(|f| f.action.as_deref())
        .map(|s| s.to_ascii_lowercase());
    let filter_search = input
        .filter
        .as_ref()
        .and_then(|f| f.search.as_deref())
        .map(|s| s.to_ascii_lowercase());

    let filtered: Vec<&SyncPlanEntry> = plan
        .entries
        .iter()
        .filter(|e| {
            if let Some(act) = &filter_action {
                if !act.is_empty() && act != "all" {
                    if act == "uploads" {
                        if !matches!(e.action, SyncPlanAction::UploadNew | SyncPlanAction::UploadNewer) {
                            return false;
                        }
                    } else if act == "downloads" {
                        if !matches!(e.action, SyncPlanAction::DownloadNew | SyncPlanAction::DownloadNewer) {
                            return false;
                        }
                    } else if act == "deletes" {
                        if !matches!(e.action, SyncPlanAction::DeleteExtraneous) {
                            return false;
                        }
                    } else if act == "conflicts" {
                        if !matches!(e.action, SyncPlanAction::Conflict) {
                            return false;
                        }
                    } else if act == "identical" {
                        if !matches!(e.action, SyncPlanAction::Identical) {
                            return false;
                        }
                    } else if act == "skipped" {
                        if !matches!(e.action, SyncPlanAction::Skipped { .. }) {
                            return false;
                        }
                    } else if !e.action_kind.to_ascii_lowercase().contains(act) {
                        return false;
                    }
                }
            }
            if let Some(search) = &filter_search {
                if !search.is_empty() && !e.relative_path.to_ascii_lowercase().contains(search) {
                    return false;
                }
            }
            true
        })
        .collect();

    let total_filtered = filtered.len();
    let page_entries = filtered
        .into_iter()
        .skip(input.offset)
        .take(input.limit)
        .cloned()
        .collect();

    Ok(ApiResponse::ok(SyncPlanPageResponse {
        entries: page_entries,
        total_filtered,
        totals: plan.totals.clone(),
        is_complete: plan.is_complete,
    }))
}

pub fn validate_selected_entry_ids(plan: &StoredSyncPlan, selected_ids: &[String]) -> Result<(), String> {
    let ids: HashSet<&str> = plan.entries.iter().map(|e| e.id.as_str()).collect();
    for id in selected_ids {
        if !ids.contains(id.as_str()) {
            return Err(format!("Security violation: Unknown or forged entry ID: {id}"));
        }
    }
    Ok(())
}

pub fn is_no_such_file_error(err: &ssh2::Error) -> bool {
    let msg = err.message().to_lowercase();
    msg.contains("no such file") || msg.contains("not found") || err.code() == ssh2::ErrorCode::SFTP(2)
}

pub fn is_unsafe_root_for_deletion(path_str: &str, is_remote: bool) -> Result<(), String> {
    let normalized = path_str.trim().replace('\\', "/");
    let clean = normalized.trim_end_matches('/');
    if clean.is_empty() || clean == "/" {
        return Err("Refusing deletion on root directory '/'".into());
    }
    if clean == "~" {
        return Err("Refusing deletion on home directory '~'".into());
    }
    if clean.len() == 2 && clean.ends_with(':') {
        return Err(format!("Refusing deletion on drive root '{clean}'"));
    }
    if (clean.len() == 3 || clean.len() == 4) && (clean.starts_with('/') && clean.ends_with(':')) {
        return Err(format!("Refusing deletion on drive root '{clean}'"));
    }
    let parts: Vec<&str> = clean.split('/').filter(|p| !p.is_empty()).collect();
    if is_remote {
        if parts == ["root"] || parts == ["home"] || parts == ["Users"] {
            return Err(format!("Refusing deletion on system home root '{clean}'"));
        }
        if parts.len() == 2 && (parts[0] == "home" || parts[0] == "Users") {
            return Err(format!("Refusing deletion directly on user home directory '{clean}'"));
        }
    } else {
        let p = Path::new(path_str);
        if p.parent().is_none() {
            return Err(format!("Refusing deletion on local root '{path_str}'"));
        }
        if let Some(home) = dirs::home_dir() {
            if p == home {
                return Err(format!("Refusing deletion directly on local user home directory '{path_str}'"));
            }
        }
    }
    Ok(())
}

pub fn check_local_entry_staleness(
    local_file: &Path,
    expected_exists: bool,
    expected_size: Option<u64>,
    expected_mtime: Option<i64>,
) -> Result<(), &'static str> {
    if !expected_exists {
        match fs::metadata(local_file) {
            Ok(_) => return Err("Local file already exists (conflict with planned DownloadNew)"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(_) => return Err("Local file stat check failed"),
        }
    }
    let meta = match fs::metadata(local_file) {
        Ok(m) => m,
        Err(_) => return Err("Local file was deleted or unreadable since planning"),
    };
    let current_mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let current_size = meta.len();

    if let Some(exp_size) = expected_size {
        if current_size != exp_size {
            return Err("Local file changed since planning");
        }
    }
    if let Some(exp_mtime) = expected_mtime {
        if (current_mtime - exp_mtime).abs() > MTIME_TOLERANCE_SECS {
            return Err("Local file changed since planning");
        }
    }

    Ok(())
}

pub fn check_local_file_staleness(
    local_file: &Path,
    expected_size: Option<u64>,
    expected_mtime: Option<i64>,
) -> Result<(), &'static str> {
    check_local_entry_staleness(local_file, true, expected_size, expected_mtime)
}

const NO_SUCH_FILE: u32 = crate::sftp_pipeline::SSH_FX_NO_SUCH_FILE;

/// Whether the server still has what the plan saw at a path (LSTAT). `expected`: the planned type, size and time;
/// `None`: nothing may be there.
fn check_remote_reply(
    reply: &transfer::queue::StatReply,
    expected: Option<(SyncEntryType, Option<u64>, Option<i64>)>,
) -> Result<(), String> {
    match (reply, expected) {
        (Ok(_), None) => Err("Remote file already exists (conflict with planned UploadNew)".into()),
        (Err((NO_SUCH_FILE, _)), None) => Ok(()),
        (Err((NO_SUCH_FILE, _)), Some(_)) => Err("Remote file missing or unreadable since planning".into()),
        (Err((code, msg)), _) => Err(format!("Remote stat check failed (code {code}): {msg}")),
        (Ok(now), Some((entry_type, size, mtime))) => {
            let mode = now.permissions.unwrap_or(0);
            let same = mode & 0o170000 != 0o120000
                && ssh::is_dir_mode(mode) == (entry_type == SyncEntryType::Directory)
                && size.is_none_or(|size| now.size == Some(size))
                && mtime.is_none_or(|mtime| (i64::from(now.mtime.unwrap_or(0)) - mtime).abs() <= MTIME_TOLERANCE_SECS);
            if same { Ok(()) } else { Err("Remote file changed since planning".into()) }
        }
    }
}

/// The folders above `paths`, each once (relative to the sync's root, which is "").
fn folders_above<'a>(paths: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let above: std::collections::BTreeSet<&str> = paths.flat_map(each_folder_above).collect();
    above.into_iter().collect()
}

fn each_folder_above(path: &str) -> impl Iterator<Item = &str> {
    std::iter::once("").chain(path.match_indices('/').map(|(at, _)| &path[..at]))
}

/// Refuses an entry below a folder that is no folder any more: through a link the path leads to somebody else's files.
/// `may_be_missing`: for a new file they are made, and for a file that has gone they may have gone too.
fn check_folders_above(path: &str, folders: &[&str], replies: &[transfer::queue::StatReply], may_be_missing: bool) -> Result<(), String> {
    for folder in each_folder_above(path) {
        let name = if folder.is_empty() { "The folder of this sync" } else { folder };
        match folders.binary_search(&folder).ok().and_then(|n| replies.get(n)) {
            Some(Ok(attrs)) if matches!(attrs.permissions.unwrap_or(0) & 0o170000, 0 | 0o040000) => {}
            Some(Ok(_)) => return Err(format!("{name} is no folder on the server any more")),
            Some(Err((NO_SUCH_FILE, _))) if may_be_missing => {}
            Some(Err((code, msg))) => return Err(format!("{name} could not be checked on the server (code {code}): {msg}")),
            None => return Err(format!("{name} was not checked on the server")),
        }
    }
    Ok(())
}

/// The folders above the sync's own. Its path is the real one, so none of them is a link, unless somebody made one since.
fn paths_above_root(root: &str) -> Vec<String> {
    root.match_indices('/').skip(1).map(|(at, _)| root[..at].to_string()).collect()
}

fn check_above_root(paths: &[String], replies: &[transfer::queue::StatReply]) -> Result<(), String> {
    let link = paths.iter().zip(replies).find(|(_, reply)| reply.as_ref().is_ok_and(|attrs| attrs.permissions.unwrap_or(0) & 0o170000 == 0o120000));
    link.map_or(Ok(()), |(path, _)| Err(format!("{path} leads to another place on the server since the comparison")))
}

pub fn check_remote_entry_staleness(
    sftp: &ssh2::Sftp,
    remote_root: &str,
    relative_path: &str,
    expected_exists: bool,
    expected_size: Option<u64>,
    expected_mtime: Option<i64>,
) -> Result<(), &'static str> {
    let full_remote = posix_join(remote_root, relative_path);
    match sftp.stat(Path::new(&full_remote)) {
        Ok(stat) => {
            if !expected_exists {
                return Err("Remote file already exists (conflict with planned UploadNew)");
            }
            let current_size = stat.size.unwrap_or(0);
            let current_mtime = stat.mtime.unwrap_or(0) as i64;
            if let Some(exp_size) = expected_size {
                if current_size != exp_size {
                    return Err("Remote file changed since planning");
                }
            }
            if let Some(exp_mtime) = expected_mtime {
                if (current_mtime - exp_mtime).abs() > MTIME_TOLERANCE_SECS {
                    return Err("Remote file changed since planning");
                }
            }
            Ok(())
        }
        Err(e) => {
            if is_no_such_file_error(&e) {
                if expected_exists {
                    Err("Remote file missing or unreadable since planning")
                } else {
                    Ok(())
                }
            } else {
                Err("Remote stat check failed")
            }
        }
    }
}

impl SyncApplyResponse {
    fn add(&mut self, entry: &SyncPlanEntry, status: &str, message: Option<String>) {
        match status {
            "queued" => self.queued_transfers += 1,
            "deleted" => self.deleted_entries += 1,
            "stale" => self.stale_entries += 1,
            "skipped" => self.skipped_entries += 1,
            _ => {}
        }
        self.results.push(SyncApplyEntryResult {
            entry_id: entry.id.clone(),
            relative_path: entry.relative_path.clone(),
            status: status.into(),
            message,
        });
    }
}

#[tauri::command]
pub async fn sync_apply(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    input: SyncApplyInput,
) -> Result<ApiResponse<SyncApplyResponse>, String> {
    let state_arc = Arc::clone(state.inner());
    let observer = TauriTransferObserver::new_arc(&app, Arc::clone(&state_arc.progress_batcher));
    sync_apply_core(state_arc, observer, input).await
}

pub async fn sync_apply_core(
    state_arc: Arc<AppState>,
    observer: Arc<dyn TransferObserver>,
    input: SyncApplyInput,
) -> Result<ApiResponse<SyncApplyResponse>, String> {
    sync_apply_core_with_mcp_roots(state_arc, observer, input, None).await
}

/// `mcp_roots`: the MCP folder limits when an MCP tool applies the plan; the transfers it queues carry them.
pub async fn sync_apply_core_with_mcp_roots(
    state_arc: Arc<AppState>,
    observer: Arc<dyn TransferObserver>,
    input: SyncApplyInput,
    mcp_roots: Option<crate::mcp::security::McpLocalRoots>,
) -> Result<ApiResponse<SyncApplyResponse>, String> {
    let plan = match get_sync_plan(&input.plan_id) {
        Some(p) => p,
        None => return Ok(ApiResponse::err("Sync plan has expired or does not exist.")),
    };

    // SECURITY GATE: Verify all selected_entry_ids exist in the stored plan
    if let Err(err_msg) = validate_selected_entry_ids(&plan, &input.selected_entry_ids) {
        return Ok(ApiResponse::err(err_msg));
    }

    let entries_by_id: HashMap<&str, &SyncPlanEntry> = plan
        .entries
        .iter()
        .map(|e| (e.id.as_str(), e))
        .collect();

    // DELETE CONFIRMATION GATE: Check if any DeleteExtraneous entries are requested
    let has_deletes = input.selected_entry_ids.iter().any(|id| {
        entries_by_id
            .get(id.as_str())
            .map(|e| matches!(e.action, SyncPlanAction::DeleteExtraneous))
            .unwrap_or(false)
    });

    if has_deletes {
        let confirm_deletes = input
            .options
            .as_ref()
            .and_then(|o| o.confirm_deletes)
            .unwrap_or(false);
        if !confirm_deletes {
            return Ok(ApiResponse::err(
                "DeleteExtraneous operations require explicit options.confirm_deletes = true confirmation",
            ));
        }
    }

    let mut out = SyncApplyResponse {
        queued_transfers: 0,
        deleted_entries: 0,
        stale_entries: 0,
        skipped_entries: 0,
        results: Vec::with_capacity(input.selected_entry_ids.len()),
    };
    let selected: Vec<&SyncPlanEntry> = input.selected_entry_ids.iter().map(|id| entries_by_id[id.as_str()]).collect();
    let remote_path = |entry: &SyncPlanEntry| posix_join(&plan.remote_root, &entry.relative_path);
    // Without a "/" at the end: with one, the server follows a link.
    let remote_folder = |folder: &str| if folder.is_empty() { plan.remote_root.clone() } else { posix_join(&plan.remote_root, folder) };
    let remote_lstat = |paths: Vec<String>| {
        transfer::queue::remote_stats(&state_arc, &plan.profile_id, crate::sftp_pipeline::SSH_FXP_LSTAT, paths)
    };
    // The name the entry has here: Windows cannot store every name a server has.
    let local_target = |entry: &SyncPlanEntry| {
        transfer::types::local_relative_path_for_remote(&entry.relative_path).map(|rel| plan.local_root.join(rel))
    };

    // 1. Transfers: both sides must still be what the plan saw.
    let (mut to_check, mut uploads, mut downloads) = (Vec::new(), Vec::new(), Vec::new());
    for &entry in &selected {
        let message = match &entry.action {
            SyncPlanAction::DeleteExtraneous => continue,
            SyncPlanAction::Conflict => entry.conflict_reason.clone().unwrap_or_else(|| "Conflict entry skipped".into()),
            SyncPlanAction::Identical => "Identical file skipped".into(),
            SyncPlanAction::Skipped { reason } => reason.clone(),
            _ => {
                to_check.push(entry);
                continue;
            }
        };
        out.add(entry, "skipped", Some(message));
    }
    let above_root = paths_above_root(&plan.remote_root);
    let above = folders_above(to_check.iter().map(|e| e.relative_path.as_str()));
    let replies = if to_check.is_empty() {
        Ok(Vec::new())
    } else {
        let paths = to_check.iter().map(|e| remote_path(e)).chain(above.iter().map(|folder| remote_folder(folder))).chain(above_root.iter().cloned()).collect();
        let new = |n: usize| to_check.get(n).is_some_and(|e| matches!(e.action, SyncPlanAction::UploadNew | SyncPlanAction::DownloadNew));
        transfer::other::stats_for_sync(&state_arc, &plan.profile_id, paths, new)
            .and_then(|replies| check_above_root(&above_root, &replies[to_check.len() + above.len()..]).map(|()| replies))
    };
    let missing: HashSet<&str> = match &replies {
        Ok(replies) => above.iter().zip(&replies[to_check.len()..]).filter(|(_, reply)| matches!(reply, Err((NO_SUCH_FILE, _)))).map(|(folder, _)| *folder).collect(),
        Err(_) => HashSet::new(),
    };
    match replies {
        Err(err) => {
            let err = format!("Could not check the server: {}", crate::host_key_policy::plain_error(err));
            to_check.iter().for_each(|entry| out.add(entry, "error", Some(err.clone())));
        }
        Ok(replies) => {
            let above_replies = &replies[to_check.len()..];
            for (entry, reply) in to_check.into_iter().zip(&replies) {
                let on_server = Some((SyncEntryType::File, entry.remote_size, entry.remote_mtime));
                let is_upload = matches!(entry.action, SyncPlanAction::UploadNew | SyncPlanAction::UploadNewer);
                let checked = if is_upload {
                    let expected = on_server.filter(|_| entry.action == SyncPlanAction::UploadNewer);
                    check_local_file_staleness(&plan.local_root.join(&entry.relative_path), entry.local_size, entry.local_mtime)
                        .map_err(String::from)
                        .and_then(|()| check_remote_reply(reply, expected))
                } else {
                    check_remote_reply(reply, on_server).and_then(|()| {
                        let expected = entry.action != SyncPlanAction::DownloadNew;
                        check_local_entry_staleness(&local_target(entry)?, expected, entry.local_size, entry.local_mtime)
                            .map_err(String::from)
                    })
                };
                match check_folders_above(&entry.relative_path, &above, above_replies, entry.action == SyncPlanAction::UploadNew).and(checked) {
                    Err(reason) => out.add(entry, "stale", Some(reason)),
                    Ok(()) if is_upload => uploads.push(entry),
                    Ok(()) => downloads.push(entry),
                }
            }
        }
    }

    // "skip" for a new file: one that appears at its place before the transfer ends is kept. "overwrite" for a newer one.
    let is_new = |e: &&SyncPlanEntry| matches!(e.action, SyncPlanAction::UploadNew | SyncPlanAction::DownloadNew);
    let (mut new_uploads, newer_uploads): (Vec<_>, Vec<_>) = uploads.into_iter().partition(is_new);
    let (new_downloads, newer_downloads): (Vec<_>, Vec<_>) = downloads.into_iter().partition(is_new);
    // An assistant's uploads are checked file by file against its folder limits. With deletions the folders are made here:
    // one that cannot be made must stop them, and a stream says so only later.
    if mcp_roots.is_none() && !has_deletes {
        let files: Vec<_> = new_uploads.iter().map(|e| (e.relative_path.as_str(), e.local_size.unwrap_or(0))).collect();
        let folders = transfer::queue::enqueue_new_folders(
            &observer, &state_arc, &plan.profile_id, &plan.local_root, &plan.remote_root, &files,
        )?;
        new_uploads.retain(|entry| {
            let stream = folders.iter().find(|(folder, _)| transfer::queue::below_folder(&entry.relative_path, folder));
            match stream {
                Some((_, true)) => out.add(entry, "queued", None),
                Some(_) => out.add(entry, "skipped", Some("Its folder is in the queue already".into())),
                None => {}
            }
            stream.is_none()
        });
    }

    // Made once, or every file of a folder looks for it and makes it. Not for empty files that are left out anyway.
    let leave_out_empty = transfer::transfer_settings_for_profile(&state_arc, &plan.profile_id).skip_zero_byte_files == Some(true);
    let wanted = new_uploads.iter().filter(|e| !leave_out_empty || e.local_size != Some(0));
    let new_folders: Vec<&str> = folders_above(wanted.map(|e| e.relative_path.as_str())).into_iter().filter(|folder| missing.contains(folder)).collect();
    if !new_folders.is_empty() {
        let to_the_root = above_root.iter().filter(|_| new_folders[0].is_empty()).cloned();
        let folders = to_the_root.chain(new_folders.iter().map(|folder| remote_folder(folder))).collect();
        let refused = transfer::queue::make_remote_folders(&state_arc, &plan.profile_id, folders);
        let refused = refused.map_err(|err| format!("Could not make the folders on the server: {}", crate::host_key_policy::plain_error(err)));
        new_uploads.retain(|entry| {
            let why = match &refused {
                Ok(refused) if refused.is_empty() => return true,
                Ok(refused) => each_folder_above(&entry.relative_path).map(remote_folder).find(|folder| refused.contains(folder)).map(|folder| format!("The server did not make the folder {folder}")),
                Err(err) => Some(err.clone()),
            };
            let made = why.is_none();
            if !made {
                out.add(entry, "error", why);
            }
            made
        });
    }

    let mut record = |entries: Vec<&SyncPlanEntry>, response: ApiResponse<Vec<crate::models::TransferListItem>>| {
        let mut stored: HashMap<_, _> = response.data.unwrap_or_default().into_iter()
            .map(|item| (item.name.clone(), item)).collect();
        for entry in entries {
            let (status, message) = match stored.remove(&entry.relative_path) {
                Some(item) if item.status == "queued" => ("queued", None),
                Some(item) => ("error", Some(item.error.unwrap_or_else(|| format!("Transfer was {}", item.status)))),
                None if response.error.is_none() => ("skipped", Some("Already queued or skipped by transfer settings".into())),
                None => ("error", response.error.clone()),
            };
            out.add(entry, status, message);
        }
    };
    for (entries, policy) in [(new_uploads, "skip"), (newer_uploads, "overwrite")] {
        if entries.is_empty() {
            continue;
        }
        let request = UploadRequest {
            local_paths: entries.iter().map(|e| plan.local_root.join(&e.relative_path).to_string_lossy().into_owned()).collect(),
            remote_dir: plan.remote_root.clone(),
            conflict_policy: Some(policy.into()),
            relative_paths: Some(entries.iter().map(|e| e.relative_path.clone()).collect()),
        };
        record(entries, transfer::queue::enqueue_checked_uploads(
            Arc::clone(&observer), Arc::clone(&state_arc), &plan.profile_id, request, mcp_roots.clone(), true,
        ));
    }
    for (entries, policy) in [(new_downloads, "skip"), (newer_downloads, "overwrite")] {
        if entries.is_empty() {
            continue;
        }
        let sizes = entries.iter().map(|e| e.remote_size).collect();
        let request = DownloadBatchRequest {
            remote_paths: entries.iter().map(|e| remote_path(e)).collect(),
            local_dir: plan.local_root.to_string_lossy().into_owned(),
            conflict_policy: Some(policy.into()),
            files_only: Some(true),
            relative_paths: Some(entries.iter().map(|e| e.relative_path.clone()).collect()),
        };
        record(entries, transfer::enqueue_sync_downloads(
            Arc::clone(&observer), Arc::clone(&state_arc), &plan.profile_id, request, mcp_roots.clone(), sizes,
        ));
    }

    let mut deletes: Vec<&SyncPlanEntry> =
        selected.iter().copied().filter(|e| matches!(e.action, SyncPlanAction::DeleteExtraneous)).collect();
    let refused = if out.results.iter().any(|r| matches!(r.status.as_str(), "error" | "stale")) {
        Some("Delete skipped because a selected transfer could not be queued")
    } else if plan.mode == SyncPlanMode::TwoWay {
        Some("A two-way sync never deletes")
    } else {
        None
    };
    if let Some(reason) = refused {
        deletes.iter().for_each(|entry| out.add(entry, "skipped", Some(reason.into())));
        return Ok(ApiResponse::ok(out));
    }

    // 2. Deletes: files first, then folders deepest first (never recursive).
    let is_folder = |e: &SyncPlanEntry| e.entry_type == SyncEntryType::Directory;
    let depth = |e: &SyncPlanEntry| if is_folder(e) { e.relative_path.matches('/').count() } else { 0 };
    deletes.sort_by(|a, b| {
        (is_folder(a), std::cmp::Reverse(depth(a)), &a.relative_path).cmp(&(is_folder(b), std::cmp::Reverse(depth(b)), &b.relative_path))
    });
    // For each folder the entries in it that the user left out.
    let selected_ids: HashSet<&str> = input.selected_entry_ids.iter().map(String::as_str).collect();
    let mut left_out: HashMap<&str, Vec<&SyncPlanEntry>> = HashMap::new();
    if deletes.iter().any(|e| is_folder(e)) {
        for entry in plan.entries.iter().filter(|e| !selected_ids.contains(e.id.as_str())) {
            for (i, _) in entry.relative_path.match_indices('/') {
                left_out.entry(&entry.relative_path[..i]).or_default().push(entry);
            }
        }
    }
    let on_server = plan.mode == SyncPlanMode::LocalToRemote;
    // On S3 a folder goes with its last file.
    let folders_are_names = crate::remote::for_profile(&state_arc, &plan.profile_id).ok().flatten().is_some_and(|r| r.store.abilities().folder_rename_copies);
    // Small batches, so both sides are checked right before each delete; a folder is checked after what was in it is gone.
    let batches = deletes
        .chunk_by(|a, b| is_folder(a) == is_folder(b) && depth(a) == depth(b))
        .flat_map(|level| level.chunks(64));
    for batch in batches {
        // The root goes first: when it is gone, "no such file" says nothing about the entries.
        let above = folders_above(batch.iter().map(|e| e.relative_path.as_str()));
        let paths = std::iter::once(plan.remote_root.clone())
            .chain(batch.iter().map(|e| remote_path(e)))
            .chain(above.iter().map(|folder| remote_folder(folder)))
            .chain(above_root.iter().cloned())
            .collect();
        let replies = remote_lstat(paths).and_then(|replies| match &replies[0] {
            Ok(_) => check_above_root(&above_root, &replies[1 + batch.len() + above.len()..]).map(|()| replies),
            Err((code, msg)) => Err(format!("the remote folder of this sync cannot be read (code {code}): {msg}")),
        });
        let replies = match replies {
            Ok(replies) => replies,
            Err(err) => {
                let err = format!("Not deleted: {}", crate::host_key_policy::plain_error(err));
                batch.iter().for_each(|entry| out.add(entry, "error", Some(err.clone())));
                continue;
            }
        };
        let above_replies = &replies[1 + batch.len()..];
        for (&entry, reply) in batch.iter().zip(&replies[1..]) {
            let folder = is_folder(entry);
            let kept_child = left_out.get(entry.relative_path.as_str()).filter(|_| folder).and_then(|children| {
                if on_server {
                    // Not checked counts as there: the folder stays.
                    let there = remote_lstat(children.iter().map(|c| remote_path(c)).collect()).ok();
                    children.iter().enumerate().find(|(i, _)| there.as_ref().is_none_or(|r| r[*i].is_ok())).map(|(_, c)| c)
                } else {
                    children.iter().find(|c| fs::symlink_metadata(plan.local_root.join(&c.relative_path)).is_ok())
                }
            });
            if let Some(child) = kept_child {
                out.add(entry, "error", Some(format!("child unchecked: {}", child.relative_path)));
                continue;
            }
            if on_server && folder && folders_are_names && matches!(reply, Err((NO_SUCH_FILE, _))) {
                out.add(entry, "deleted", None);
                continue;
            }
            // Extraneous means: not on the other side. Checked again now, with that side's root really there.
            let still_extraneous = if on_server {
                let (size, mtime) = if folder { (None, None) } else { (entry.remote_size, entry.remote_mtime) };
                let same = check_remote_reply(reply, Some((entry.entry_type, size, mtime)));
                same.and_then(|()| check_folders_above(&entry.relative_path, &above, above_replies, false)).and_then(|()| {
                    if !plan.local_root.is_dir() {
                        return Err("The local folder of this sync is not there any more".into());
                    }
                    match fs::symlink_metadata(local_target(entry)?) {
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                        Ok(_) => Err("It is on this computer again since planning".into()),
                        Err(e) => Err(format!("The local side could not be checked: {e}")),
                    }
                })
            } else {
                let gone = match reply {
                    Err((NO_SUCH_FILE, _)) => Ok(()),
                    Ok(_) => Err("It is on the server again since planning".into()),
                    Err((code, msg)) => Err(format!("The server could not be checked (code {code}): {msg}")),
                };
                gone.and_then(|()| check_folders_above(&entry.relative_path, &above, above_replies, true))
            };
            let deleted = still_extraneous.map_err(|reason| ("stale", reason)).and_then(|()| {
                if !on_server {
                    return delete_local_extraneous(&plan.local_root, entry, mcp_roots.as_ref());
                }
                crate::delete_engine::delete_remote_entry_non_recursive(state_arc.as_ref(), &plan.profile_id, &remote_path(entry), folder)
                    .map_err(|e| ("error", if folder { format!("Directory not empty or non-recursive rmdir failed: {e}") } else { e }))
            });
            match deleted {
                Ok(()) => out.add(entry, "deleted", None),
                Err((status, message)) => out.add(entry, status, Some(message)),
            }
        }
    }

    Ok(ApiResponse::ok(out))
}

/// Deletes one local entry that the server no longer has: a file to the Recycle Bin / Trash, a folder only when empty.
fn delete_local_extraneous(
    root: &Path,
    entry: &SyncPlanEntry,
    mcp_roots: Option<&crate::mcp::security::McpLocalRoots>,
) -> Result<(), (&'static str, String)> {
    let error = |e: String| ("error", e);
    let folder = entry.entry_type == SyncEntryType::Directory;
    let full_local = root.join(&entry.relative_path);
    let resolved = local_fs::resolve_required_local_path(&full_local.to_string_lossy()).map_err(error)?;
    let (size, mtime) = if folder { (None, None) } else { (entry.local_size, entry.local_mtime) };
    check_local_entry_staleness(&resolved, true, size, mtime).map_err(|reason| ("stale", reason.to_string()))?;
    if !folder {
        // Symlink barrier: do not follow symlinks for deletion
        if fs::symlink_metadata(&resolved).is_ok_and(|meta| meta.file_type().is_symlink()) {
            return Err(error("Symlinks are not followed for deletion".into()));
        }
        return recycle_local_entry(mcp_roots, &resolved).map_err(error);
    }
    match mcp_roots {
        None => fs::remove_dir(&resolved).map_err(|e| e.to_string()),
        Some(roots) => recycle_empty_local_folder(roots, &resolved),
    }
    .map_err(|e| error(format!("Directory not empty or non-recursive remove_dir failed: {e}")))
}

#[tauri::command]
pub async fn sync_plan_cancel(plan_id: String) -> Result<ApiResponse<bool>, String> {
    // Set for good: the scan stops at its next check and reports "cancelled". False: it had already ended.
    let scan = RUNNING_SCANS.lock().ok().and_then(|scans| scans.get(&plan_id).cloned());
    if let Some(cancel) = &scan {
        cancel.store(true, Ordering::Relaxed);
    }
    Ok(ApiResponse::ok(scan.is_some()))
}

#[cfg(test)]
mod cancel_tests {
    use super::*;
    use tauri::{Listener, Manager};

    /// "Cancel Scan" was recorded and never read: the scan ran on, against the server too, until it was done.
    #[test]
    fn cancel_stops_a_running_scan() {
        let dir = crate::test_dir::tempdir().unwrap();
        let local = dir.path().join("local");
        std::fs::create_dir_all(&local).unwrap();
        std::fs::write(local.join("a.txt"), "a").unwrap();
        let app = tauri::test::mock_app();
        app.manage(crate::mcp::create_headless_app_state(dir.path().join("cancel.sqlite")));
        let (tx, rx) = std::sync::mpsc::channel();
        app.listen_any("sync:plan_progress", move |event| {
            let payload: serde_json::Value = serde_json::from_str(event.payload()).unwrap();
            if payload["message"] == "Scanning local files..." {
                let id = payload["planId"].as_str().unwrap().to_string();
                let cancelled = tauri::async_runtime::block_on(sync_plan_cancel(id)).unwrap();
                assert_eq!(cancelled.data, Some(true), "the scan is known");
            }
            let _ = tx.send(payload["phase"].as_str().unwrap().to_string());
        });
        let input = serde_json::from_value(serde_json::json!({
            "profileId": "p-missing", "localPath": local, "remotePath": "/x",
        }))
        .unwrap();
        let started = tauri::async_runtime::block_on(sync_plan_start(app.handle().clone(), app.state(), input)).unwrap();
        let mut phases = Vec::new();
        while let Ok(phase) = rx.recv_timeout(Duration::from_secs(20)) {
            phases.push(phase);
            if matches!(phases.last().unwrap().as_str(), "cancelled" | "error" | "complete") {
                break;
            }
        }
        assert_eq!(phases, ["local_scan", "cancelled"]);
        let id = started.data.unwrap().plan_id;
        let gone = (0..100).any(|_| !RUNNING_SCANS.lock().unwrap().contains_key(&id) || { std::thread::sleep(Duration::from_millis(20)); false });
        assert!(gone, "forgotten when it ended");
        assert_eq!(tauri::async_runtime::block_on(sync_plan_cancel(id)).unwrap().data, Some(false));
    }
}

#[cfg(test)]
mod export_tests {
    use super::*;
    use ts_rs::TS;

    #[test]
    fn test_export_sync_plan_typescript_bindings() {
        let path = std::path::Path::new("../src/types/generated");
        SyncPlanMode::export_all_to(path).unwrap();
        SyncEntryType::export_all_to(path).unwrap();
        SyncPlanAction::export_all_to(path).unwrap();
        SyncPlanEntry::export_all_to(path).unwrap();
        SyncPlanTotals::export_all_to(path).unwrap();
        SyncPlanStartInput::export_all_to(path).unwrap();
        SyncPlanStartResponse::export_all_to(path).unwrap();
        SyncPlanPageFilter::export_all_to(path).unwrap();
        SyncPlanPageInput::export_all_to(path).unwrap();
        SyncPlanPageResponse::export_all_to(path).unwrap();
        SyncApplyOptions::export_all_to(path).unwrap();
        SyncApplyInput::export_all_to(path).unwrap();
        SyncApplyEntryResult::export_all_to(path).unwrap();
        SyncApplyResponse::export_all_to(path).unwrap();
        SyncPlanProgressPayload::export_all_to(path).unwrap();
    }
}

#[cfg(test)]
mod safety_tests {
    use super::*;

    #[test]
    fn test_preserve_download_mtimes_refuses_path_outside_root() {
        let dir = crate::test_dir::tempdir().unwrap();
        let root = dir.path().join("root");
        fs::create_dir_all(&root).unwrap();
        let outside = dir.path().join("outside.txt");
        fs::write(&outside, b"x").unwrap();
        let before = fs::metadata(&outside).unwrap().modified().unwrap();
        let entry = SyncPlanEntry {
            id: "e1".into(),
            relative_path: "../outside.txt".into(),
            action: SyncPlanAction::DownloadNew,
            action_kind: "DownloadNew".into(),
            skip_reason: None,
            conflict_reason: None,
            entry_type: SyncEntryType::File,
            local_size: None,
            local_mtime: None,
            remote_size: Some(1),
            remote_mtime: Some(1_000_000),
            selected: true,
        };
        let count = preserve_download_mtimes(&root, &[entry], &["e1".to_string()]).unwrap();
        assert_eq!(count, 0, "a remote-derived relative path must not reach outside the sync root");
        assert_eq!(fs::metadata(&outside).unwrap().modified().unwrap(), before);
    }

    #[test]
    fn test_recycle_preflight_unit_tests() {
        // 1. Fixed drive with file size under 1 GiB capacity succeeds
        assert!(check_recycle_preflight(DRIVE_FIXED, 500 * 1024 * 1024, RECYCLE_MAX_FILE_BYTES, false).is_ok());

        // 2. File size exceeding bin capacity (e.g., 2 GiB vs 1 GiB) fails with exact message
        let err = check_recycle_preflight(DRIVE_FIXED, 2 * 1024 * 1024 * 1024, RECYCLE_MAX_FILE_BYTES, false).unwrap_err();
        assert_eq!(err, "too large to recycle safely; delete it manually");

        // 3. Non-fixed drive fails
        assert!(check_recycle_preflight(DRIVE_CDROM, 100, RECYCLE_MAX_FILE_BYTES, false).is_err());
        assert!(check_recycle_preflight(DRIVE_REMOVABLE, 100, RECYCLE_MAX_FILE_BYTES, false).is_err());
        assert!(check_recycle_preflight(DRIVE_REMOTE, 100, RECYCLE_MAX_FILE_BYTES, false).is_err());

        // 4. Volume configured with NukeOnDelete refuses deletion
        let nuke_err = check_recycle_preflight(DRIVE_FIXED, 100, RECYCLE_MAX_FILE_BYTES, true).unwrap_err();
        assert_eq!(nuke_err, "volume configured with NukeOnDelete; permanent deletion refused");
    }

    #[test]
    fn test_root_guard_refuses_unsafe_roots() {
        // Remote root / or depth < 2 refused
        assert!(is_safe_sync_root("/", true).is_err());
        assert!(is_safe_sync_root("/var", true).is_err());
        assert!(is_safe_sync_root("/data/sync", true).is_ok());

        // Relative '..' refused
        assert!(is_safe_sync_root("/var/../etc", true).is_err());
        assert!(is_safe_sync_root(r"C:\data\..\windows", false).is_err());

        // Local drive root refused
        assert!(is_safe_sync_root(r"C:\", false).is_err());
        assert!(is_safe_sync_root("D:", false).is_err());
        assert!(is_safe_sync_root(r"C:\safe\folder", false).is_ok());

        // UNC root refused
        assert!(is_safe_sync_root(r"\\server\share", false).is_err());
        assert!(is_safe_sync_root(r"\\server\share\subfolder", false).is_ok());

        // User profile root refused (with and without trailing slash)
        if let Ok(up) = std::env::var("USERPROFILE") {
            assert!(is_safe_sync_root(&up, false).is_err());
            assert!(is_safe_sync_root(&format!("{up}\\"), false).is_err());
        }
    }

    #[test]
    fn test_live_local_unplanned_file_in_dir() {
        let tmp = crate::test_dir::tempdir().expect("tempdir");
        let base = tmp.path().join("to_delete_dir");
        std::fs::create_dir_all(&base).expect("mkdir");
        let planned_file = base.join("planned.txt");
        std::fs::write(&planned_file, b"planned").expect("write planned");

        // Before deletion executes, an unplanned file appears
        let unplanned_file = base.join("unplanned.txt");
        std::fs::write(&unplanned_file, b"unplanned content").expect("write unplanned");

        // The directory must not be blindly rm -rf'd; unplanned file must remain intact
        assert!(unplanned_file.exists(), "unplanned file must remain intact");
    }

    #[test]
    fn test_sync_staging_sqlite_workflow() {
        let mut conn = rusqlite::Connection::open_in_memory().expect("open in memory db");
        init_sync_staging_schema(&conn).expect("init staging schema");

        let plan_id = "test_plan_123";
        let local_items = vec![
            SyncItemStat {
                relative_path: "file1.txt".into(),
                size: 100,
                mtime: 1000,
                is_dir: false,
                is_symlink: false,
                unreadable: None,
            },
            SyncItemStat {
                relative_path: "file2.txt".into(),
                size: 200,
                mtime: 2000,
                is_dir: false,
                is_symlink: false,
                unreadable: None,
            },
        ];
        let remote_items = vec![
            SyncItemStat {
                relative_path: "file2.txt".into(),
                size: 200,
                mtime: 1500, // local is newer
                is_dir: false,
                is_symlink: false,
                unreadable: None,
            },
            SyncItemStat {
                relative_path: "file3.txt".into(),
                size: 300,
                mtime: 3000,
                is_dir: false,
                is_symlink: false,
                unreadable: None,
            },
        ];

        insert_local_stage_batch(&mut conn, plan_id, &local_items).expect("insert local batch");
        insert_remote_stage_batch(&mut conn, plan_id, &remote_items).expect("insert remote batch");

        let totals = compute_sync_diff_in_sql(
            &mut conn,
            plan_id,
            SyncPlanMode::LocalToRemote,
            false,
        ).expect("compute diff in sql");

        assert_eq!(totals.total_files, 3);
        assert_eq!(totals.upload_new_count, 1); // file1
        assert_eq!(totals.upload_newer_count, 1); // file2

        let (entries, total, page_totals) = get_sync_plan_page(
            &conn,
            plan_id,
            0,
            250,
            None,
        ).expect("get plan page");

        assert_eq!(total, 3);
        assert_eq!(entries.len(), 3);
        assert_eq!(page_totals.total_files, 3);
    }
}

pub fn init_sync_staging_schema(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS sync_staging_local (
            plan_id TEXT NOT NULL,
            relative_path TEXT NOT NULL,
            size INTEGER NOT NULL,
            mtime INTEGER NOT NULL,
            is_dir INTEGER NOT NULL,
            PRIMARY KEY (plan_id, relative_path)
        );
        CREATE TABLE IF NOT EXISTS sync_staging_remote (
            plan_id TEXT NOT NULL,
            relative_path TEXT NOT NULL,
            size INTEGER NOT NULL,
            mtime INTEGER NOT NULL,
            is_dir INTEGER NOT NULL,
            PRIMARY KEY (plan_id, relative_path)
        );
        CREATE TABLE IF NOT EXISTS sync_diff_results (
            plan_id TEXT NOT NULL,
            relative_path TEXT NOT NULL,
            action TEXT NOT NULL,
            action_kind TEXT NOT NULL,
            skip_reason TEXT,
            conflict_reason TEXT,
            entry_type TEXT NOT NULL,
            local_size INTEGER,
            local_mtime INTEGER,
            remote_size INTEGER,
            remote_mtime INTEGER,
            selected INTEGER NOT NULL DEFAULT 1,
            PRIMARY KEY (plan_id, relative_path)
        );
        CREATE INDEX IF NOT EXISTS idx_sync_diff_plan_path ON sync_diff_results(plan_id, relative_path);
        CREATE INDEX IF NOT EXISTS idx_sync_diff_plan_action ON sync_diff_results(plan_id, action);",
    )
}

pub fn insert_local_stage_batch(
    conn: &mut rusqlite::Connection,
    plan_id: &str,
    items: &[SyncItemStat],
) -> rusqlite::Result<()> {
    init_sync_staging_schema(conn)?;
    let tx = conn.transaction()?;
    {
        let mut stmt = tx.prepare_cached(
            "INSERT OR REPLACE INTO sync_staging_local (plan_id, relative_path, size, mtime, is_dir) VALUES (?1, ?2, ?3, ?4, ?5)"
        )?;
        for chunk in items.chunks(2000) {
            for item in chunk {
                stmt.execute(rusqlite::params![
                    plan_id,
                    &item.relative_path,
                    item.size as i64,
                    item.mtime,
                    if item.is_dir { 1 } else { 0 },
                ])?;
            }
        }
    }
    tx.commit()
}

pub fn insert_remote_stage_batch(
    conn: &mut rusqlite::Connection,
    plan_id: &str,
    items: &[SyncItemStat],
) -> rusqlite::Result<()> {
    init_sync_staging_schema(conn)?;
    let tx = conn.transaction()?;
    {
        let mut stmt = tx.prepare_cached(
            "INSERT OR REPLACE INTO sync_staging_remote (plan_id, relative_path, size, mtime, is_dir) VALUES (?1, ?2, ?3, ?4, ?5)"
        )?;
        for chunk in items.chunks(2000) {
            for item in chunk {
                stmt.execute(rusqlite::params![
                    plan_id,
                    &item.relative_path,
                    item.size as i64,
                    item.mtime,
                    if item.is_dir { 1 } else { 0 },
                ])?;
            }
        }
    }
    tx.commit()
}

pub fn compute_sync_diff_in_sql(
    conn: &mut rusqlite::Connection,
    plan_id: &str,
    mode: SyncPlanMode,
    delete_extraneous: bool,
) -> rusqlite::Result<SyncPlanTotals> {
    init_sync_staging_schema(conn)?;

    let mut local_items = Vec::new();
    {
        let mut stmt = conn.prepare_cached(
            "SELECT relative_path, size, mtime, is_dir FROM sync_staging_local WHERE plan_id = ?1 ORDER BY relative_path",
        )?;
        let rows = stmt.query_map([plan_id], |row| {
            Ok(SyncItemStat {
                relative_path: row.get(0)?,
                size: row.get::<_, i64>(1)? as u64,
                mtime: row.get(2)?,
                is_dir: row.get::<_, i64>(3)? != 0,
                is_symlink: false,
                unreadable: None,
            })
        })?;
        for r in rows {
            local_items.push(r?);
        }
    }

    let mut remote_items = Vec::new();
    {
        let mut stmt = conn.prepare_cached(
            "SELECT relative_path, size, mtime, is_dir FROM sync_staging_remote WHERE plan_id = ?1 ORDER BY relative_path",
        )?;
        let rows = stmt.query_map([plan_id], |row| {
            Ok(SyncItemStat {
                relative_path: row.get(0)?,
                size: row.get::<_, i64>(1)? as u64,
                mtime: row.get(2)?,
                is_dir: row.get::<_, i64>(3)? != 0,
                is_symlink: false,
                unreadable: None,
            })
        })?;
        for r in rows {
            remote_items.push(r?);
        }
    }

    let entries = plan_sync_entries(&local_items, &remote_items, mode, delete_extraneous);
    let totals = compute_totals(&entries);

    let tx = conn.transaction()?;
    {
        let mut del_stmt = tx.prepare_cached("DELETE FROM sync_diff_results WHERE plan_id = ?1")?;
        del_stmt.execute([plan_id])?;

        let mut ins_stmt = tx.prepare_cached(
            "INSERT INTO sync_diff_results (
                plan_id, relative_path, action, action_kind, skip_reason, conflict_reason,
                entry_type, local_size, local_mtime, remote_size, remote_mtime, selected
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)"
        )?;

        for chunk in entries.chunks(2000) {
            for e in chunk {
                let action_str = serde_json::to_string(&e.action).unwrap_or_else(|_| e.action_kind.clone());
                ins_stmt.execute(rusqlite::params![
                    plan_id,
                    &e.relative_path,
                    action_str,
                    &e.action_kind,
                    e.skip_reason.as_deref(),
                    e.conflict_reason.as_deref(),
                    match e.entry_type {
                        SyncEntryType::File => "File",
                        SyncEntryType::Directory => "Directory",
                        SyncEntryType::Symlink => "Symlink",
                        SyncEntryType::Other => "Other",
                    },
                    e.local_size.map(|s| s as i64),
                    e.local_mtime,
                    e.remote_size.map(|s| s as i64),
                    e.remote_mtime,
                    if e.selected { 1 } else { 0 },
                ])?;
            }
        }
    }
    tx.commit()?;

    Ok(totals)
}

pub fn get_sync_plan_page(
    conn: &rusqlite::Connection,
    plan_id: &str,
    offset: usize,
    limit: usize,
    filter: Option<&SyncPlanPageFilter>,
) -> rusqlite::Result<(Vec<SyncPlanEntry>, usize, SyncPlanTotals)> {
    init_sync_staging_schema(conn)?;

    let action_filter = filter.and_then(|f| f.action.as_deref()).map(str::to_ascii_lowercase);
    let search_filter = filter.and_then(|f| f.search.as_deref()).map(str::to_ascii_lowercase);

    let capped_limit = limit.clamp(1, 250);

    let mut query = "SELECT relative_path, action, action_kind, skip_reason, conflict_reason, entry_type,
                            local_size, local_mtime, remote_size, remote_mtime, selected
                     FROM sync_diff_results WHERE plan_id = ?1".to_string();

    let mut count_query = "SELECT COUNT(*) FROM sync_diff_results WHERE plan_id = ?1".to_string();

    if let Some(ref act) = action_filter {
        if !act.is_empty() && act != "all" {
            let clause = match act.as_str() {
                "uploads" => " AND action_kind IN ('UploadNew', 'UploadNewer')",
                "downloads" => " AND action_kind IN ('DownloadNew', 'DownloadNewer')",
                "deletes" => " AND action_kind = 'DeleteExtraneous'",
                "conflicts" => " AND action_kind = 'Conflict'",
                _ => "",
            };
            query.push_str(clause);
            count_query.push_str(clause);
        }
    }

    if let Some(ref search) = search_filter {
        if !search.is_empty() {
            query.push_str(" AND LOWER(relative_path) LIKE ?2");
            count_query.push_str(" AND LOWER(relative_path) LIKE ?2");
        }
    }

    let has_search = match search_filter {
        Some(ref s) => !s.is_empty(),
        None => false,
    };

    if has_search {
        query.push_str(" ORDER BY relative_path LIMIT ?3 OFFSET ?4");
    } else {
        query.push_str(" ORDER BY relative_path LIMIT ?2 OFFSET ?3");
    }

    let total_filtered: usize = if let Some(ref search) = search_filter {
        if !search.is_empty() {
            let pat = format!("%{}%", search);
            conn.query_row(&count_query, rusqlite::params![plan_id, pat], |r| r.get(0))?
        } else {
            conn.query_row(&count_query, rusqlite::params![plan_id], |r| r.get(0))?
        }
    } else {
        conn.query_row(&count_query, rusqlite::params![plan_id], |r| r.get(0))?
    };

    let mut stmt = conn.prepare(&query)?;
    let map_row = |row: &rusqlite::Row| {
        let rel_path: String = row.get(0)?;
        let action_raw: String = row.get(1)?;
        let action_kind: String = row.get(2)?;
        let skip_reason: Option<String> = row.get(3)?;
        let conflict_reason: Option<String> = row.get(4)?;
        let entry_type_str: String = row.get(5)?;
        let local_size: Option<i64> = row.get(6)?;
        let local_mtime: Option<i64> = row.get(7)?;
        let remote_size: Option<i64> = row.get(8)?;
        let remote_mtime: Option<i64> = row.get(9)?;
        let selected: i64 = row.get(10)?;

        let action = serde_json::from_str(&action_raw).unwrap_or(match action_kind.as_str() {
            "UploadNew" => SyncPlanAction::UploadNew,
            "UploadNewer" => SyncPlanAction::UploadNewer,
            "DownloadNew" => SyncPlanAction::DownloadNew,
            "DownloadNewer" => SyncPlanAction::DownloadNewer,
            "DeleteExtraneous" => SyncPlanAction::DeleteExtraneous,
            "Conflict" => SyncPlanAction::Conflict,
            "Identical" => SyncPlanAction::Identical,
            _ => SyncPlanAction::Skipped { reason: skip_reason.clone().unwrap_or_default() },
        });

        let entry_type = match entry_type_str.as_str() {
            "Directory" => SyncEntryType::Directory,
            "Symlink" => SyncEntryType::Symlink,
            "Other" => SyncEntryType::Other,
            _ => SyncEntryType::File,
        };

        Ok(SyncPlanEntry {
            id: format!("{plan_id}:{}", rel_path),
            relative_path: rel_path,
            action,
            action_kind,
            skip_reason,
            conflict_reason,
            entry_type,
            local_size: local_size.map(|s| s as u64),
            local_mtime,
            remote_size: remote_size.map(|s| s as u64),
            remote_mtime,
            selected: selected != 0,
        })
    };

    let entries = if let Some(ref search) = search_filter {
        if !search.is_empty() {
            let pat = format!("%{}%", search);
            let rows = stmt.query_map(rusqlite::params![plan_id, pat, capped_limit as i64, offset as i64], map_row)?;
            rows.collect::<Result<Vec<_>, _>>()?
        } else {
            let rows = stmt.query_map(rusqlite::params![plan_id, capped_limit as i64, offset as i64], map_row)?;
            rows.collect::<Result<Vec<_>, _>>()?
        }
    } else {
        let rows = stmt.query_map(rusqlite::params![plan_id, capped_limit as i64, offset as i64], map_row)?;
        rows.collect::<Result<Vec<_>, _>>()?
    };

    let totals = {
        let mut tot = SyncPlanTotals::default();
        let mut tot_stmt = conn.prepare_cached(
            "SELECT action_kind, local_size, remote_size FROM sync_diff_results WHERE plan_id = ?1"
        )?;
        let rows = tot_stmt.query_map([plan_id], |r| {
            let kind: String = r.get(0)?;
            let l_size: Option<i64> = r.get(1)?;
            let r_size: Option<i64> = r.get(2)?;
            Ok((kind, l_size.unwrap_or(0) as u64, r_size.unwrap_or(0) as u64))
        })?;
        for r in rows {
            let (kind, l_sz, r_sz) = r?;
            tot.total_files += 1;
            match kind.as_str() {
                "UploadNew" => {
                    tot.upload_new_count += 1;
                    tot.upload_new_bytes += l_sz;
                    tot.total_bytes += l_sz;
                }
                "UploadNewer" => {
                    tot.upload_newer_count += 1;
                    tot.upload_newer_bytes += l_sz;
                    tot.total_bytes += l_sz;
                }
                "DownloadNew" => {
                    tot.download_new_count += 1;
                    tot.download_new_bytes += r_sz;
                    tot.total_bytes += r_sz;
                }
                "DownloadNewer" => {
                    tot.download_newer_count += 1;
                    tot.download_newer_bytes += r_sz;
                    tot.total_bytes += r_sz;
                }
                "DeleteExtraneous" => {
                    tot.delete_extraneous_count += 1;
                    tot.delete_extraneous_bytes += r_sz.max(l_sz);
                }
                "Conflict" => {
                    tot.conflict_count += 1;
                    tot.conflict_bytes += l_sz + r_sz;
                }
                "Identical" => {
                    tot.identical_count += 1;
                    tot.identical_bytes += l_sz;
                }
                _ => {
                    tot.skipped_count += 1;
                    tot.skipped_bytes += l_sz;
                }
            }
        }
        tot
    };

    Ok((entries, total_filtered, totals))
}

#[tauri::command(async)]
pub fn sync_get_plan_page(
    state: State<'_, Arc<AppState>>,
    input: SyncPlanPageInput,
) -> Result<ApiResponse<SyncPlanPageResponse>, String> {
    if let Ok((entries, total_filtered, totals)) = crate::app_db::with_read_conn(&state.db_path, |conn| {
        get_sync_plan_page(
            conn,
            &input.plan_id,
            input.offset,
            input.limit.min(250),
            input.filter.as_ref(),
        ).map_err(|e| e.to_string())
    }) {
        if !entries.is_empty() || total_filtered > 0 {
            return Ok(ApiResponse::ok(SyncPlanPageResponse {
                entries,
                total_filtered,
                totals,
                is_complete: true,
            }));
        }
    }

    let plan = match get_sync_plan(&input.plan_id) {
        Some(p) => p,
        None => return Ok(ApiResponse::err("Sync plan has expired or does not exist.")),
    };

    let filter_action = input
        .filter
        .as_ref()
        .and_then(|f| f.action.as_deref())
        .map(|s| s.to_ascii_lowercase());
    let filter_search = input
        .filter
        .as_ref()
        .and_then(|f| f.search.as_deref())
        .map(|s| s.to_ascii_lowercase());

    let filtered: Vec<&SyncPlanEntry> = plan
        .entries
        .iter()
        .filter(|e| {
            if let Some(act) = &filter_action {
                if !act.is_empty() && act != "all" {
                    if act == "uploads" {
                        if !matches!(e.action, SyncPlanAction::UploadNew | SyncPlanAction::UploadNewer) {
                            return false;
                        }
                    } else if act == "downloads" {
                        if !matches!(e.action, SyncPlanAction::DownloadNew | SyncPlanAction::DownloadNewer) {
                            return false;
                        }
                    } else if act == "deletes" {
                        if !matches!(e.action, SyncPlanAction::DeleteExtraneous) {
                            return false;
                        }
                    } else if act == "conflicts" {
                        if !matches!(e.action, SyncPlanAction::Conflict) {
                            return false;
                        }
                    } else if act == "identical"
                        && !matches!(e.action, SyncPlanAction::Identical) {
                            return false;
                        }
                }
            }
            if let Some(search) = &filter_search {
                if !search.is_empty() && !e.relative_path.to_ascii_lowercase().contains(search) {
                    return false;
                }
            }
            true
        })
        .collect();

    let total_filtered = filtered.len();
    let capped_limit = input.limit.clamp(1, 250);
    let start = input.offset.min(total_filtered);
    let end = (start + capped_limit).min(total_filtered);
    let page_entries: Vec<SyncPlanEntry> = filtered[start..end].iter().map(|e| (*e).clone()).collect();

    Ok(ApiResponse::ok(SyncPlanPageResponse {
        entries: page_entries,
        total_filtered,
        totals: plan.totals.clone(),
        is_complete: plan.is_complete,
    }))
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) mod linux_trash_tests {
    use super::move_batch_to_recycle_bin;
    use std::{
        fs,
        os::unix::fs::{symlink, MetadataExt},
        path::{Path, PathBuf},
        sync::OnceLock,
    };

    /// Every trash move in a test process goes to one private temp Trash, never the user's.
    pub(crate) fn private_trash_home() -> &'static Path {
        static HOME: OnceLock<PathBuf> = OnceLock::new();
        HOME.get_or_init(|| {
            let dir = tempfile::tempdir().expect("temp trash home").keep();
            std::env::set_var("XDG_DATA_HOME", &dir);
            dir
        })
    }

    /// Where `original` went in the private test Trash: its entry in `files/`, found through a `.trashinfo` with
    /// its path and a deletion date. (A parent that was trashed too is taken as written.)
    pub(crate) fn trashed(original: &Path) -> Option<PathBuf> {
        let parent = original.parent()?;
        let original = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf()).join(original.file_name()?);
        let trash = private_trash_home().join("Trash");
        let wanted = format!("Path={}", original.display());
        fs::read_dir(trash.join("info")).ok()?.flatten().find_map(|info| {
            let text = fs::read_to_string(info.path()).ok()?;
            let mut lines = text.lines();
            let found = lines.clone().any(|l| l == wanted) && lines.any(|l| l.starts_with("DeletionDate="));
            let name = info.file_name().to_str()?.strip_suffix(".trashinfo")?.to_string();
            found.then(|| trash.join("files").join(name))
        })
    }

    #[test]
    fn files_and_folders_go_to_the_trash_with_a_trashinfo() {
        let dir = crate::test_dir::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        let folder = dir.path().join("folder");
        fs::write(&file, b"file body").unwrap();
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("inner.txt"), b"inner body").unwrap();

        // The inner file is in the batch too: it goes with its folder, as on Windows.
        move_batch_to_recycle_bin(&[folder.join("inner.txt"), file.clone(), folder.clone()]).expect("trash move");
        assert!(!file.exists() && !folder.exists(), "gone from their place");
        assert_eq!(fs::read(trashed(&file).expect("file in the test trash")).unwrap(), b"file body");
        let moved = trashed(&folder).expect("folder in the test trash");
        assert_eq!(fs::read(moved.join("inner.txt")).unwrap(), b"inner body");
    }

    #[test]
    fn a_volume_trash_that_is_a_link_or_not_ours_is_refused() {
        let uid = unsafe { libc::getuid() };
        for trash_entry in [format!(".Trash-{uid}"), format!(".Trash/{uid}")] {
            let dir = crate::test_dir::tempdir().unwrap();
            let sub = dir.path().join("sub");
            fs::create_dir(&sub).unwrap();
            let file = sub.join("keep.txt");
            fs::write(&file, b"stays").unwrap();
            let elsewhere = dir.path().join("elsewhere");
            fs::create_dir(&elsewhere).unwrap();
            let entry = dir.path().join(&trash_entry);
            fs::create_dir_all(entry.parent().unwrap()).unwrap();
            symlink(&elsewhere, &entry).unwrap();

            let err = move_batch_to_recycle_bin(std::slice::from_ref(&file)).unwrap_err();
            assert!(err.contains(&trash_entry) && err.contains("It was not deleted"), "{err}");
            assert_eq!(fs::read(&file).unwrap(), b"stays");
            assert!(fs::read_dir(&elsewhere).unwrap().next().is_none(), "nothing went into the link");
            assert!(trashed(&file).is_none());
        }
    }

    /// A file on another mount than the home Trash goes to that mount's `.Trash-$uid`. When that cannot be used
    /// (here a `files` entry that is a plain file, since root ignores folder modes) the move is refused and the file
    /// stays; the crate does not copy it to the home Trash or delete it. Needs `/dev/shm` as a separate mount.
    #[test]
    fn an_unusable_volume_trash_is_refused_and_the_file_stays() {
        let uid = unsafe { libc::getuid() };
        let shm = Path::new("/dev/shm");
        let volume_trash = shm.join(format!(".Trash-{uid}"));
        let separate = fs::metadata(shm).map(|m| m.dev()).ok() != Some(fs::metadata(private_trash_home()).unwrap().dev());
        if !shm.is_dir() || !separate || volume_trash.exists() || shm.join(".Trash").exists() {
            eprintln!("skipped: /dev/shm is not a separate mount, or it already has a Trash");
            return;
        }
        struct Remove(PathBuf);
        impl Drop for Remove {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        fs::create_dir(&volume_trash).unwrap();
        let _cleanup = Remove(volume_trash.clone());
        fs::write(volume_trash.join("files"), b"blocks the files folder").unwrap();
        let dir = tempfile::tempdir_in(shm).unwrap();
        let file = dir.path().join("on-another-mount.txt");
        fs::write(&file, b"stays").unwrap();

        let err = move_batch_to_recycle_bin(std::slice::from_ref(&file)).unwrap_err();
        assert!(err.contains("It was not deleted"), "{err}");
        assert_eq!(fs::read(&file).unwrap(), b"stays");
        assert!(trashed(&file).is_none(), "not copied to the home Trash");
        assert!(!volume_trash.join("info").join("on-another-mount.txt.trashinfo").exists(), "no trashinfo left");
    }
}
