//! Folder sync with a server that is not SFTP. These servers give an uploaded file the time of the upload, so the next
//! sync would take every file for a newer one. After an upload FireSend notes what the server has then; while that is
//! still there, a scan shows the time of the local file that was sent.

use super::{parent, Entry, Remote, RemoteError, Result};
use crate::app_db;
use crate::sync_plan::SyncItemStat;
use rusqlite::{params, OptionalExtension};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

/// What the server had right after our upload: its fingerprint of the content (S3), or its time.
struct Sent {
    size: u64,
    tag: Option<String>,
    server_time: Option<i64>,
    local_time: i64,
}

impl Sent {
    fn is(&self, entry: &Entry) -> bool {
        let bare = |tag: &Option<String>| tag.as_deref().map(|t| t.trim_matches('"').to_owned());
        self.size == entry.size
            && match (bare(&self.tag), bare(&entry.tag)) {
                (Some(ours), Some(now)) => ours == now,
                _ => self.server_time.is_some() && self.server_time == entry.modified,
            }
    }
}

const COLUMNS: &str = "size, tag, server_time, local_time";

fn read(row: &rusqlite::Row, at: usize) -> rusqlite::Result<Sent> {
    Ok(Sent { size: row.get::<_, i64>(at)? as u64, tag: row.get(at + 1)?, server_time: row.get(at + 2)?, local_time: row.get(at + 3)? })
}

/// Notes a finished upload. Without the note a sync only asks about the file again, so a failure ends nothing.
pub fn remember(db_path: &Path, server: &str, path: &str, size: u64, tag: Option<&str>, server_time: Option<i64>, local_time: i64) {
    let _ = app_db::with_write_conn(db_path, |conn| {
        conn.prepare_cached("INSERT OR REPLACE INTO sent_files (server, path, size, tag, server_time, local_time) VALUES (?1, ?2, ?3, ?4, ?5, ?6)")
            .and_then(|mut add| add.execute(params![server, path, size as i64, tag, server_time, local_time]))
            .map_err(|e| e.to_string())
    });
}

/// Gives each entry that is still our upload the time of the file we sent.
pub fn with_our_times(db_path: &Path, server: &str, entries: &mut [&mut Entry]) -> std::result::Result<(), String> {
    app_db::with_read_conn(db_path, |conn| {
        let mut find = conn.prepare_cached(&format!("SELECT {COLUMNS} FROM sent_files WHERE server = ?1 AND path = ?2")).map_err(|e| e.to_string())?;
        for entry in entries.iter_mut().filter(|e| !e.is_dir) {
            let sent = find.query_row(params![server, entry.path], |row| read(row, 0)).optional().map_err(|e| e.to_string())?;
            if let Some(sent) = sent.filter(|sent| sent.is(entry)) {
                entry.modified = Some(sent.local_time);
            }
        }
        Ok(())
    })
}

/// Everything below `root`. A folder that cannot be read is an entry that says so: nothing in it is synced or deleted.
pub fn scan(db_path: &Path, remote: &Remote, root: &str, cancel: &AtomicBool, progress: Option<&(dyn Fn(usize) + Send + Sync)>) -> std::result::Result<Vec<SyncItemStat>, String> {
    // On S3 a file has no entries below it, which would look like an empty folder.
    if !remote.store.shown(root).map_err(|e| e.to_string())?.is_dir {
        return Err(format!("{root} is a file on the server, not a folder"));
    }
    let (mut entries, unread) = match remote.store.list_tree(root) {
        Some(all) => (with_folders(root, all.map_err(|e| e.to_string())?), Vec::new()),
        None => walk(remote, root, cancel, progress)?,
    };
    if cancel.load(Ordering::Relaxed) {
        return Err("__CANCELLED__".into());
    }
    with_our_times(db_path, &remote.server, &mut entries.iter_mut().collect::<Vec<_>>())?;
    let relative = |path: &str| path.strip_prefix(root).unwrap_or(path).trim_start_matches('/').to_owned();
    let mut items: Vec<SyncItemStat> = entries
        .into_iter()
        .map(|e| SyncItemStat { relative_path: relative(&e.path), size: e.size, mtime: e.modified.unwrap_or(0), is_dir: e.is_dir, is_symlink: e.is_link, unreadable: None })
        .collect();
    items.extend(unread.into_iter().map(|(path, why)| SyncItemStat { relative_path: relative(&path), size: 0, mtime: 0, is_dir: true, is_symlink: false, unreadable: Some(why) }));
    items.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    Ok(items)
}

/// S3 has files only; the folders are what their names say.
fn with_folders(root: &str, mut all: Vec<Entry>) -> Vec<Entry> {
    let mut known: HashSet<String> = all.iter().filter(|e| e.is_dir).map(|e| e.path.clone()).collect();
    let mut folders = Vec::new();
    for entry in &all {
        let mut dir = parent(&entry.path);
        while dir.len() > root.len() && known.insert(dir.to_owned()) {
            folders.push(Entry { name: dir.rsplit('/').next().unwrap_or("").to_owned(), path: dir.to_owned(), is_dir: true, ..Entry::default() });
            dir = parent(dir);
        }
    }
    all.append(&mut folders);
    all
}

type Walked = (Vec<Entry>, Vec<(String, String)>);

fn walk(remote: &Remote, root: &str, cancel: &AtomicBool, progress: Option<&(dyn Fn(usize) + Send + Sync)>) -> std::result::Result<Walked, String> {
    let all = Mutex::new((Vec::new(), Vec::new(), None));
    let lock = || all.lock().unwrap_or_else(|e| e.into_inner());
    walk_folders(remote, root, true, &|| cancel.load(Ordering::Relaxed), &|dir, depth, listed| {
        let mut all = lock();
        match listed {
            Ok(entries) => {
                all.0.extend(entries);
                if let Some(progress) = progress {
                    progress(all.0.len());
                }
            }
            Err(RemoteError::Refused(why)) if depth > 0 => all.1.push((dir.to_owned(), why)),
            // The line or the sign-in: what was found so far is no whole picture.
            Err(why) => drop(all.2.get_or_insert(why.to_string())),
        }
        all.2.is_none()
    });
    let (found, unread, failed) = all.into_inner().unwrap_or_else(|e| e.into_inner());
    if cancel.load(Ordering::Relaxed) {
        return Err("__CANCELLED__".into());
    }
    failed.map_or(Ok((found, unread)), Err)
}

/// Takes a folder, its depth and what is in it; false ends the walk.
pub(crate) type Found<'a> = &'a (dyn Fn(&str, usize, Result<Vec<Entry>>) -> bool + Sync);

/// Lists `root` and every folder below it, several at a time, and hands on each with its depth: a folder always before
/// those in it. Links are not followed. Ends early when `stop` says so or `found` gives false. `exact`: `list_exact`.
pub(crate) fn walk_folders(remote: &Remote, root: &str, exact: bool, stop: &(dyn Fn() -> bool + Sync), found: Found) {
    const AT_ONCE: usize = 6;
    // A link that the server does not call one looks like ever deeper folders in a loop.
    const DEEPEST: usize = 40;
    struct Shared {
        waiting: Vec<(String, usize)>,
        busy: usize,
        over: bool,
    }
    let shared = Mutex::new(Shared { waiting: vec![(root.to_owned(), 0)], busy: 0, over: false });
    let changed = Condvar::new();
    let lock = || shared.lock().unwrap_or_else(|e| e.into_inner());
    std::thread::scope(|scope| {
        for _ in 0..AT_ONCE {
            scope.spawn(|| loop {
                let mut now = lock();
                let (dir, depth) = loop {
                    now.over |= stop();
                    if now.over || (now.waiting.is_empty() && now.busy == 0) {
                        changed.notify_all();
                        return;
                    }
                    if let Some(next) = now.waiting.pop() {
                        break next;
                    }
                    now = changed.wait_timeout(now, Duration::from_millis(200)).unwrap_or_else(|e| e.into_inner()).0;
                };
                now.busy += 1;
                drop(now);
                let listed = if depth >= DEEPEST { Err(RemoteError::Refused("the folders are nested too deeply".into())) } else { list_again(remote, &dir, exact) };
                let below: Vec<_> = listed.iter().flatten().filter(|e| e.is_dir && !e.is_link).map(|e| (e.path.clone(), depth + 1)).collect();
                let go_on = found(&dir, depth, listed);
                let mut now = lock();
                now.busy -= 1;
                now.over |= !go_on;
                now.waiting.extend(below);
                drop(now);
                changed.notify_all();
            });
        }
    });
}

fn list_again(remote: &Remote, dir: &str, exact: bool) -> Result<Vec<Entry>> {
    let list = || if exact { remote.store.list_exact(dir) } else { remote.store.list(dir) };
    match list() {
        Err(RemoteError::Temporary(_)) => {
            std::thread::sleep(Duration::from_millis(500));
            list()
        }
        done => done,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_our_own_upload_gets_our_time() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("sent.sqlite");
        app_db::init(&db).unwrap();
        remember(&db, "p", "/a", 5, None, Some(1000), 77);
        remember(&db, "p", "/b", 5, Some("\"x\""), None, 78);
        let time = |path: &str, size: u64, modified: i64, tag: Option<&str>| {
            let mut entry = Entry { path: path.into(), size, modified: Some(modified), tag: tag.map(str::to_owned), ..Entry::default() };
            with_our_times(&db, "p", &mut [&mut entry]).unwrap();
            entry.modified.unwrap()
        };
        assert_eq!((time("/a", 5, 1000, None), time("/a", 5, 1000, Some("t")), time("/a", 5, 1001, None)), (77, 77, 1001), "a second later it is someone else's");
        assert_eq!((time("/a", 5, 1010, None), time("/a", 6, 1000, None), time("/c", 5, 1000, None)), (1010, 1000, 1000), "changed, or never ours");
        assert_eq!((time("/b", 5, 9, Some("x")), time("/b", 5, 9, Some("y")), time("/b", 5, 9, None)), (78, 9, 9));
    }

    #[test]
    fn folders_on_s3_come_from_the_names() {
        let file = |path: &str| Entry { path: path.into(), ..Entry::default() };
        let mut all: Vec<_> = with_folders("/b/top", vec![file("/b/top/x/y/1"), file("/b/top/x/2"), file("/b/top/3")]).into_iter().filter(|e| e.is_dir).map(|e| e.path).collect();
        all.sort();
        assert_eq!(all, ["/b/top/x", "/b/top/x/y"]);
    }

    #[test]
    fn a_watched_folder_sends_and_deletes() {
        use crate::models::ProfileInput;
        use std::sync::Arc;
        use std::time::Instant;
        let servers = std::env::var("FIRESEND_REMOTE_TEST").unwrap_or_default();
        let Some([_, place, user, password]) = servers.split(';').find(|s| s.starts_with("ftp|")).and_then(|s| <[&str; 4]>::try_from(s.split('|').collect::<Vec<_>>()).ok()) else {
            eprintln!("[SKIP] FIRESEND_REMOTE_TEST names no FTP server");
            return;
        };
        let (host, port) = place.rsplit_once(':').unwrap();
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("watch.sqlite"));
        let id = format!("watch_{}", uuid::Uuid::new_v4().simple());
        let input = ProfileInput { id: Some(id.clone()), name: id.clone(), host: host.into(), port: port.parse().unwrap(), username: user.into(), auth_kind: "password".into(), default_remote_path: "/".into(), allow_remote_exec: true, protocol: Some(Some("ftp".into())), ..Default::default() };
        app_db::save_profile(&state.db_path, &input).unwrap();
        crate::ssh::set_ephemeral_secret(&id, Some(Arc::new(secrecy::SecretString::from(password.to_owned()))), None, None);
        let store = &super::super::for_profile(&state, &id).unwrap().unwrap().store;
        let (here, there) = (dir.path().canonicalize().unwrap().join("w"), format!("/fs-{id}"));
        std::fs::create_dir_all(here.join("sub")).unwrap();
        let (kept, gone) = (here.join("kept.txt"), here.join("sub").join("gone.txt"));
        std::fs::write(&kept, b"kept").unwrap();
        std::fs::write(&gone, b"gone").unwrap();
        let stop = AtomicBool::new(false);
        let folder = crate::auto_sync::WatchedFolder { profile_id: &id, local_root: &here, remote_root: &there, mirror_deletions: true, stop: &stop };
        let observer: Arc<dyn crate::transfer_observer::TransferObserver> = Arc::new(crate::transfer_observer::MockTransferObserver::new());
        let send = |paths: &[(&std::path::PathBuf, bool)]| {
            let mut changed: HashMap<_, _> = paths.iter().map(|(p, removed)| ((*p).clone(), *removed)).collect();
            let until = Instant::now() + Duration::from_secs(20);
            loop {
                changed = crate::auto_sync::send_changes(&state, &folder, changed, &observer);
                if changed.is_empty() && app_db::list_unfinished_transfers(&state.db_path).unwrap().is_empty() {
                    return;
                }
                assert!(Instant::now() < until, "{changed:?} {:?}", app_db::list_transfers(&state.db_path));
                std::thread::sleep(Duration::from_millis(100));
            }
        };
        send(&[(&kept, false), (&gone, false)]);
        assert_eq!(store.stat(&format!("{there}/sub/gone.txt")).unwrap().size, 4);
        std::fs::remove_file(&gone).unwrap();
        // An event that says "removed" for a file that is still there deletes nothing.
        send(&[(&kept, true), (&gone, true)]);
        assert_eq!(store.stat(&format!("{there}/sub/gone.txt")), Err(RemoteError::NotFound));
        assert_eq!(store.stat(&format!("{there}/kept.txt")).unwrap().size, 4);
        store.delete_dir(&there).unwrap();
    }
}
