//! Off-Windows GUI bridge socket: a private folder (0700), a private socket (0600) and same-uid peers only.
//!
//! The decisions (`choose_dir`, `check_dir`, `server_entry_decision`, `client_entry_check`, `peer_allowed`) are pure:
//! they take the uid and `lstat` facts as arguments so tests can inject them. The I/O wrappers below call them.

use std::{
    ffi::OsString,
    io,
    os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
    sync::OnceLock,
};

pub const DIR_NAME: &str = "firesend";
pub const SOCKET_NAME: &str = "mcp-bridge.sock";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Dir,
    Symlink,
    Socket,
    Other,
}

/// What `lstat` says about one path (never follows a symlink).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Facts {
    pub kind: Kind,
    pub uid: u32,
    /// Permission bits only (`st_mode & 0o7777`).
    pub mode: u32,
    pub dev: u64,
    pub ino: u64,
}

pub fn lstat(path: &Path) -> io::Result<Option<Facts>> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let ft = meta.file_type();
    let kind = if ft.is_symlink() {
        Kind::Symlink
    } else if ft.is_dir() {
        Kind::Dir
    } else if ft.is_socket() {
        Kind::Socket
    } else {
        Kind::Other
    };
    Ok(Some(Facts { kind, uid: meta.uid(), mode: meta.mode() & 0o7777, dev: meta.dev(), ino: meta.ino() }))
}

pub fn euid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// The bridge folder: `$XDG_RUNTIME_DIR/firesend` when that variable is an absolute path to a real directory owned
/// by `euid` and not group/other writable, else `<tmp>/firesend-<euid>`.
pub fn choose_dir(xdg: Option<&Path>, xdg_facts: Option<Facts>, tmp: &Path, euid: u32) -> PathBuf {
    match (xdg, xdg_facts) {
        (Some(x), Some(f)) if x.is_absolute() && f.kind == Kind::Dir && f.uid == euid && f.mode & 0o022 == 0 => {
            x.join(DIR_NAME)
        }
        _ => tmp.join(format!("firesend-{euid}")),
    }
}

/// The socket path both the GUI and `firesend mcp --stdio` use, from the given environment.
pub fn socket_path_from(xdg: Option<OsString>, tmp: &Path, euid: u32) -> PathBuf {
    let xdg = xdg.filter(|v| !v.is_empty()).map(PathBuf::from);
    let facts = xdg.as_deref().and_then(|x| lstat(x).ok().flatten());
    choose_dir(xdg.as_deref(), facts, tmp, euid).join(SOCKET_NAME)
}

pub fn bridge_socket_path() -> PathBuf {
    socket_path_from(std::env::var_os("XDG_RUNTIME_DIR"), Path::new("/tmp"), euid())
}

#[derive(Debug, PartialEq, Eq)]
pub enum DirDecision {
    Missing,
    Ok,
    Refuse(String),
}

/// An existing bridge folder must be a real directory, owned by `euid`, mode 0700 exactly.
pub fn check_dir(dir: &Path, facts: Option<Facts>, euid: u32) -> DirDecision {
    let d = dir.display();
    match facts {
        None => DirDecision::Missing,
        Some(f) if f.kind == Kind::Symlink => {
            DirDecision::Refuse(format!("MCP bridge folder {d} is a symbolic link; refusing to use it"))
        }
        Some(f) if f.kind != Kind::Dir => {
            DirDecision::Refuse(format!("MCP bridge folder {d} is not a directory; refusing to use it"))
        }
        Some(f) if f.uid != euid => DirDecision::Refuse(format!(
            "MCP bridge folder {d} is owned by uid {}, not by this user (uid {euid}); refusing to use it",
            f.uid
        )),
        Some(f) if f.mode != 0o700 => DirDecision::Refuse(format!(
            "MCP bridge folder {d} has mode {:o}, expected 700; refusing to use it (fix: chmod 700 {d})",
            f.mode
        )),
        Some(_) => DirDecision::Ok,
    }
}

/// Create the bridge folder (0700) when missing, then verify it; never chmod or delete an existing one.
pub fn ensure_private_dir(dir: &Path, euid: u32) -> Result<(), String> {
    let facts = lstat(dir).map_err(|e| format!("MCP bridge folder {}: {e}", dir.display()))?;
    if check_dir(dir, facts, euid) == DirDecision::Missing {
        match std::fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => {}
            // Lost a race with another process: the check below decides.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("Cannot create MCP bridge folder {}: {e}", dir.display())),
        }
    }
    // Verify after creating too: a umask can only remove bits, and anything else here is refused.
    let facts = lstat(dir).map_err(|e| format!("MCP bridge folder {}: {e}", dir.display()))?;
    match check_dir(dir, facts, euid) {
        DirDecision::Ok => Ok(()),
        DirDecision::Missing => Err(format!("MCP bridge folder {} vanished while it was being created", dir.display())),
        DirDecision::Refuse(e) => Err(e),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum EntryDecision {
    /// Nothing at the socket path: bind.
    Free,
    /// Our own socket: probe it (answers -> a bridge is running; refused -> stale, unlink and bind).
    Probe,
    Refuse(String),
}

pub fn server_entry_decision(path: &Path, facts: Option<Facts>, euid: u32) -> EntryDecision {
    let p = path.display();
    match facts {
        None => EntryDecision::Free,
        Some(f) if f.kind == Kind::Symlink => {
            EntryDecision::Refuse(format!("MCP bridge socket path {p} is a symbolic link; refusing to use it"))
        }
        Some(f) if f.kind != Kind::Socket => {
            EntryDecision::Refuse(format!("MCP bridge socket path {p} is not a socket; refusing to replace it"))
        }
        Some(f) if f.uid != euid => EntryDecision::Refuse(format!(
            "MCP bridge socket {p} is owned by uid {}, not by this user (uid {euid}); refusing to use it",
            f.uid
        )),
        Some(_) => EntryDecision::Probe,
    }
}

/// A socket the client may connect to: a real socket, owned by `euid`, mode 0600.
pub fn client_entry_check(path: &Path, f: Facts, euid: u32) -> Result<(), String> {
    match server_entry_decision(path, Some(f), euid) {
        EntryDecision::Refuse(e) => Err(e),
        _ if f.mode != 0o600 => Err(format!(
            "MCP bridge socket {} has mode {:o}, expected 600; refusing to use it",
            path.display(),
            f.mode
        )),
        _ => Ok(()),
    }
}

/// Server and client: the other end of the socket must run as the same user.
pub fn peer_allowed(peer_uid: Option<u32>, euid: u32) -> bool {
    peer_uid == Some(euid)
}

/// A bound bridge socket and the identity of the file `bind` created.
pub struct BoundBridge {
    pub listener: std::os::unix::net::UnixListener,
    pub path: PathBuf,
    pub dev: u64,
    pub ino: u64,
}

/// Bind the bridge at `path` (folder checked or created first). `Ok(None)`: another bridge already answers there.
pub fn bind_bridge(path: &Path) -> Result<Option<BoundBridge>, String> {
    let euid = euid();
    let dir = path.parent().ok_or_else(|| format!("MCP bridge socket path {} has no folder", path.display()))?;
    ensure_private_dir(dir, euid)?;
    // The folder is 0700 and ours, so from here only this user (or root) can change entries in it.
    let facts = lstat(path).map_err(|e| format!("MCP bridge socket {}: {e}", path.display()))?;
    match server_entry_decision(path, facts, euid) {
        EntryDecision::Refuse(e) => return Err(e),
        EntryDecision::Free => {}
        EntryDecision::Probe => match std::os::unix::net::UnixStream::connect(path) {
            Ok(_) => return Ok(None),
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
                std::fs::remove_file(path)
                    .map_err(|e| format!("Cannot remove stale MCP bridge socket {}: {e}", path.display()))?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("Cannot probe MCP bridge socket {}: {e}", path.display())),
        },
    }

    // umask is process-wide: set it right before bind and restore it right after, nothing else in between, so
    // the window is one syscall and a file another thread creates in it only gets stricter bits. 0o177 (not
    // 0o077) because Linux creates the socket with 0o777 & !umask, and the target is 0600 without a chmod.
    // SAFETY: umask has no preconditions and cannot fail.
    let old = unsafe { libc::umask(0o177) };
    let bound = std::os::unix::net::UnixListener::bind(path);
    // SAFETY: as above, restores the previous mask.
    unsafe { libc::umask(old) };
    let listener = bound.map_err(|e| format!("Cannot bind MCP bridge socket {}: {e}", path.display()))?;

    let facts = lstat(path).map_err(|e| format!("MCP bridge socket {}: {e}", path.display()))?;
    match facts {
        Some(f) if f.kind == Kind::Socket && f.uid == euid && f.mode == 0o600 => {
            Ok(Some(BoundBridge { listener, path: path.to_path_buf(), dev: f.dev, ino: f.ino }))
        }
        other => {
            if let Some(f) = other {
                remove_socket_if_same(path, f.dev, f.ino);
            }
            Err(format!("MCP bridge socket {} is not a 0600 socket owned by uid {euid} after bind ({other:?})", path.display()))
        }
    }
}

/// Unlink `path` only when it is still the socket with this dev/ino (never someone else's file). True if removed.
pub fn remove_socket_if_same(path: &Path, dev: u64, ino: u64) -> bool {
    match lstat(path) {
        Ok(Some(f)) if f.kind == Kind::Socket && f.dev == dev && f.ino == ino => std::fs::remove_file(path).is_ok(),
        _ => false,
    }
}

static GUI_SOCKET: OnceLock<(PathBuf, u64, u64)> = OnceLock::new();

/// Remember the GUI's own socket so `remove_gui_socket` can delete exactly that file on shutdown.
pub fn remember_gui_socket(b: &BoundBridge) {
    let _ = GUI_SOCKET.set((b.path.clone(), b.dev, b.ino));
}

pub fn remove_gui_socket() {
    if let Some((path, dev, ino)) = GUI_SOCKET.get() {
        remove_socket_if_same(path, *dev, *ino);
    }
}

/// Client side. `Ok(None)`: no bridge there (no folder, no socket, or nobody listening).
/// `Err`: something is there that must not be used (wrong owner or mode, symlink, other peer uid).
pub async fn connect_bridge(path: &Path) -> Result<Option<tokio::net::UnixStream>, String> {
    let euid = euid();
    let dir = path.parent().ok_or_else(|| format!("MCP bridge socket path {} has no folder", path.display()))?;
    match check_dir(dir, lstat(dir).map_err(|e| e.to_string())?, euid) {
        DirDecision::Missing => return Ok(None),
        DirDecision::Refuse(e) => return Err(e),
        DirDecision::Ok => {}
    }
    let Some(facts) = lstat(path).map_err(|e| e.to_string())? else {
        return Ok(None);
    };
    client_entry_check(path, facts, euid)?;
    let stream = match tokio::net::UnixStream::connect(path).await {
        Ok(s) => s,
        Err(e) if matches!(e.kind(), io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound) => return Ok(None),
        Err(e) => return Err(format!("Cannot connect to MCP bridge socket {}: {e}", path.display())),
    };
    let peer = stream.peer_cred().ok().map(|c| c.uid());
    if !peer_allowed(peer, euid) {
        return Err(format!("MCP bridge socket {} is served by uid {peer:?}, not by this user; refusing to use it", path.display()));
    }
    Ok(Some(stream))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn facts(kind: Kind, uid: u32, mode: u32) -> Facts {
        Facts { kind, uid, mode, dev: 1, ino: 2 }
    }

    #[test]
    fn path_prefers_a_private_xdg_runtime_dir_else_tmp() {
        let tmp = Path::new("/tmp");
        let xdg = Path::new("/run/user/1000");
        let good = Some(facts(Kind::Dir, 1000, 0o700));
        assert_eq!(choose_dir(Some(xdg), good, tmp, 1000), PathBuf::from("/run/user/1000/firesend"));
        let fallback = PathBuf::from("/tmp/firesend-1000");
        assert_eq!(choose_dir(None, None, tmp, 1000), fallback);
        assert_eq!(choose_dir(Some(Path::new("run/user")), good, tmp, 1000), fallback, "relative");
        assert_eq!(choose_dir(Some(xdg), None, tmp, 1000), fallback, "missing");
        assert_eq!(choose_dir(Some(xdg), Some(facts(Kind::Dir, 1001, 0o700)), tmp, 1000), fallback, "other owner");
        assert_eq!(choose_dir(Some(xdg), Some(facts(Kind::Dir, 1000, 0o770)), tmp, 1000), fallback, "group writable");
        assert_eq!(choose_dir(Some(xdg), Some(facts(Kind::Dir, 1000, 0o702)), tmp, 1000), fallback, "other writable");
        assert_eq!(choose_dir(Some(xdg), Some(facts(Kind::Symlink, 1000, 0o777)), tmp, 1000), fallback, "symlink");
        assert_eq!(
            choose_dir(Some(xdg), Some(facts(Kind::Dir, 1000, 0o755)), tmp, 1000),
            PathBuf::from("/run/user/1000/firesend"),
            "0755 is not writable by others"
        );
    }

    #[test]
    fn socket_path_from_env_uses_a_real_temp_runtime_dir() {
        let base = crate::test_dir::tempdir().unwrap();
        let me = euid();
        let got = socket_path_from(Some(base.path().as_os_str().to_owned()), Path::new("/nowhere"), me);
        assert_eq!(got, base.path().join(DIR_NAME).join(SOCKET_NAME));
        let got = socket_path_from(Some(OsString::new()), Path::new("/nowhere"), me);
        assert_eq!(got, Path::new("/nowhere").join(format!("firesend-{me}")).join(SOCKET_NAME));
    }

    #[test]
    fn dir_and_entry_decisions_with_injected_uids() {
        let d = Path::new("/x/firesend");
        assert_eq!(check_dir(d, None, 5), DirDecision::Missing);
        assert_eq!(check_dir(d, Some(facts(Kind::Dir, 5, 0o700)), 5), DirDecision::Ok);
        for f in [
            facts(Kind::Symlink, 5, 0o777),
            facts(Kind::Other, 5, 0o700),
            facts(Kind::Dir, 6, 0o700),
            facts(Kind::Dir, 5, 0o750),
            facts(Kind::Dir, 5, 0o1700),
        ] {
            assert!(matches!(check_dir(d, Some(f), 5), DirDecision::Refuse(_)), "{f:?}");
        }
        let s = Path::new("/x/firesend/mcp-bridge.sock");
        assert_eq!(server_entry_decision(s, None, 5), EntryDecision::Free);
        assert_eq!(server_entry_decision(s, Some(facts(Kind::Socket, 5, 0o600)), 5), EntryDecision::Probe);
        for f in [facts(Kind::Symlink, 5, 0o777), facts(Kind::Other, 5, 0o600), facts(Kind::Dir, 5, 0o700), facts(Kind::Socket, 6, 0o600)] {
            assert!(matches!(server_entry_decision(s, Some(f), 5), EntryDecision::Refuse(_)), "{f:?}");
        }
        assert!(client_entry_check(s, facts(Kind::Socket, 5, 0o600), 5).is_ok());
        assert!(client_entry_check(s, facts(Kind::Socket, 5, 0o666), 5).is_err());
        assert!(client_entry_check(s, facts(Kind::Socket, 6, 0o600), 5).is_err());
        assert!(peer_allowed(Some(5), 5));
        assert!(!peer_allowed(Some(6), 5));
        assert!(!peer_allowed(Some(0), 5), "root is a different uid too");
        assert!(!peer_allowed(None, 5), "unknown peer");
    }

    #[test]
    fn bind_creates_a_0700_dir_and_a_0600_socket_and_cleanup_removes_only_ours() {
        let base = crate::test_dir::tempdir().unwrap();
        let path = base.path().join(DIR_NAME).join(SOCKET_NAME);
        let b = bind_bridge(&path).unwrap().expect("bound");
        let dir = lstat(path.parent().unwrap()).unwrap().unwrap();
        assert_eq!((dir.kind, dir.mode, dir.uid), (Kind::Dir, 0o700, euid()));
        let sock = lstat(&path).unwrap().unwrap();
        assert_eq!((sock.kind, sock.mode, sock.uid), (Kind::Socket, 0o600, euid()));
        drop(b.listener);
        assert!(!remove_socket_if_same(&path, b.dev, b.ino + 1), "other inode is left alone");
        assert!(path.exists());
        assert!(remove_socket_if_same(&path, b.dev, b.ino));
        assert!(!path.exists());
    }

    #[test]
    fn bind_refuses_symlinks_files_and_a_wrong_mode_dir() {
        let base = crate::test_dir::tempdir().unwrap();
        let elsewhere = base.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o700)).unwrap();

        // Symlink at the folder.
        let linked = base.path().join("linked");
        symlink(&elsewhere, &linked).unwrap();
        let err = bind_bridge(&linked.join(SOCKET_NAME)).err().unwrap();
        assert!(err.contains("symbolic link"), "{err}");
        assert!(!elsewhere.join(SOCKET_NAME).exists());

        // Wrong-mode folder: refused and left as it was.
        let loose = base.path().join("loose");
        std::fs::create_dir(&loose).unwrap();
        std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o755)).unwrap();
        let err = bind_bridge(&loose.join(SOCKET_NAME)).err().unwrap();
        assert!(err.contains("expected 700"), "{err}");
        assert_eq!(lstat(&loose).unwrap().unwrap().mode, 0o755);

        // Symlink at the socket path: refused, link and target kept.
        let dir = base.path().join(DIR_NAME);
        ensure_private_dir(&dir, euid()).unwrap();
        let target = elsewhere.join("victim");
        std::fs::write(&target, b"keep").unwrap();
        let sock = dir.join(SOCKET_NAME);
        symlink(&target, &sock).unwrap();
        let err = bind_bridge(&sock).err().unwrap();
        assert!(err.contains("symbolic link"), "{err}");
        assert_eq!(lstat(&sock).unwrap().unwrap().kind, Kind::Symlink);
        assert_eq!(std::fs::read(&target).unwrap(), b"keep");

        // A regular file at the socket path: refused and kept.
        std::fs::remove_file(&sock).unwrap();
        std::fs::write(&sock, b"data").unwrap();
        let err = bind_bridge(&sock).err().unwrap();
        assert!(err.contains("not a socket"), "{err}");
        assert_eq!(std::fs::read(&sock).unwrap(), b"data");
    }

    #[test]
    fn stale_socket_is_replaced_and_a_live_one_is_not_stolen() {
        let base = crate::test_dir::tempdir().unwrap();
        let path = base.path().join(DIR_NAME).join(SOCKET_NAME);

        let first = bind_bridge(&path).unwrap().expect("bound");
        // Live: the probe connects, so no second listener and the file is untouched.
        assert!(bind_bridge(&path).unwrap().is_none());
        assert_eq!(lstat(&path).unwrap().unwrap().ino, first.ino);

        // Stale: the listener is gone but the file stays; the next bind replaces it.
        drop(first.listener);
        let refused = std::os::unix::net::UnixStream::connect(&path).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::ConnectionRefused, "the old socket is stale");
        let second = bind_bridge(&path).unwrap().expect("stale socket replaced");
        // The inode number may be reused at once, so prove the file is a live listener again instead.
        assert!(std::os::unix::net::UnixStream::connect(&path).is_ok());
        drop(second.listener);
    }

    #[tokio::test]
    async fn client_refuses_a_loose_dir_and_finds_nothing_when_absent() {
        let base = crate::test_dir::tempdir().unwrap();
        let dir = base.path().join(DIR_NAME);
        let path = dir.join(SOCKET_NAME);
        assert!(connect_bridge(&path).await.unwrap().is_none(), "no folder");
        ensure_private_dir(&dir, euid()).unwrap();
        assert!(connect_bridge(&path).await.unwrap().is_none(), "no socket");

        // A socket with a loose mode (as a squatter's or an old build's would be) is never used.
        let l = std::os::unix::net::UnixListener::bind(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
        let err = connect_bridge(&path).await.err().unwrap();
        assert!(err.contains("expected 600"), "{err}");
        drop(l);

        std::fs::remove_file(&path).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let err = connect_bridge(&path).await.err().unwrap();
        assert!(err.contains("expected 700"), "{err}");
    }
}
