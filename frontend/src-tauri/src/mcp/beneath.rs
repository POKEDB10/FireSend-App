//! Linux: open a path beneath a held folder without following any link, so a folder swapped for a symlink after the
//! name checks cannot lead an MCP file operation outside its folder limit. `openat2` with `RESOLVE_BENEATH |
//! RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS` (Linux 5.6+); where the kernel has no `openat2` (`ENOSYS`) an
//! `O_NOFOLLOW` walk, one name at a time. The final change (create, mkdir, rename, unlink) then runs with `*at()` on
//! the folder fd this returns, so no name is resolved again from `/`.

use std::{
    io,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    path::{Component, Path},
};

use rustix::{
    fs::{self, AtFlags, FileType, Mode, OFlags, ResolveFlags},
    io::Errno,
};

/// Opens `rel` beneath `dir`: plain names only, no link anywhere (the last name included), never above `dir`.
/// An empty `rel` opens `dir` itself. `mode` must be empty unless `flags` has `CREATE`.
pub(crate) fn open(dir: BorrowedFd<'_>, rel: &Path, flags: OFlags, mode: Mode) -> io::Result<OwnedFd> {
    let rel = if rel.as_os_str().is_empty() { Path::new(".") } else { rel };
    let resolve = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS;
    // No O_NOFOLLOW here: with it a last-name link gives ENOTDIR (O_DIRECTORY) or the link itself (O_PATH); without
    // it RESOLVE_NO_SYMLINKS refuses a link anywhere, the last name included, with ELOOP.
    match fs::openat2(dir, rel, (flags - OFlags::NOFOLLOW) | OFlags::CLOEXEC, mode, resolve) {
        Err(Errno::NOSYS) => walk(dir, rel, flags, mode),
        other => other.map_err(io::Error::from),
    }
}

/// The fallback for kernels without `openat2`: each folder is opened from the one before with `O_PATH | O_DIRECTORY |
/// O_NOFOLLOW`, the last name with `flags | O_NOFOLLOW`. A link anywhere fails with `ELOOP`; `..`, a root or any
/// other non-plain component fails with `EXDEV` (what `RESOLVE_BENEATH` returns for an escape).
pub(crate) fn walk(dir: BorrowedFd<'_>, rel: &Path, flags: OFlags, mode: Mode) -> io::Result<OwnedFd> {
    let mut names = Vec::new();
    for component in rel.components() {
        match component {
            Component::Normal(name) => names.push(name),
            Component::CurDir => {}
            _ => return Err(Errno::XDEV.into()),
        }
    }
    let Some(last) = names.pop() else {
        return Ok(fs::openat(dir, ".", flags | OFlags::CLOEXEC, mode)?);
    };
    let mut folder: Option<OwnedFd> = None;
    for name in names {
        let at = folder.as_ref().map_or(dir, |fd| fd.as_fd());
        let next = fs::openat(at, name, OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())
            .map_err(|e| if e == Errno::NOTDIR && is_link(at, name) { Errno::LOOP } else { e })?;
        folder = Some(next);
    }
    let at = folder.as_ref().map_or(dir, |fd| fd.as_fd());
    let opened = fs::openat(at, last, flags | OFlags::NOFOLLOW | OFlags::CLOEXEC, mode)
        .map_err(|e| if e == Errno::NOTDIR && is_link(at, last) { Errno::LOOP } else { e })?;
    // `O_PATH | O_NOFOLLOW` opens a link as itself instead of failing: refuse it like openat2 does.
    if flags.contains(OFlags::PATH) && FileType::from_raw_mode(fs::fstat(&opened)?.st_mode) == FileType::Symlink {
        return Err(Errno::LOOP.into());
    }
    Ok(opened)
}

fn is_link(dir: BorrowedFd<'_>, name: &std::ffi::OsStr) -> bool {
    fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
        .is_ok_and(|st| FileType::from_raw_mode(st.st_mode) == FileType::Symlink)
}

/// Opens the folder at `abs`, an absolute path with no link in it (a canonical path), from `/` with the same rules,
/// so a folder swapped for a link since it was canonicalized is refused rather than followed.
pub(crate) fn open_real_dir(abs: &Path) -> io::Result<OwnedFd> {
    let rel = abs.strip_prefix("/").map_err(|_| io::Error::from(Errno::INVAL))?;
    let slash = fs::openat(fs::CWD, "/", OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?;
    open(slash.as_fd(), rel, OFlags::PATH | OFlags::DIRECTORY, Mode::empty())
}

/// True for the errors this module returns when the way leads through a link or out of the folder.
pub(crate) fn is_refusal(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(code) if code == Errno::LOOP.raw_os_error() || code == Errno::XDEV.raw_os_error())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// base/root/a/b/f.txt, base/outside/secret.txt; root/link -> outside, root/a/lb -> outside, root/a/lf -> secret.
    fn tree() -> (crate::test_dir::TestDir, OwnedFd) {
        let base = crate::test_dir::tempdir().unwrap();
        let (root, outside) = (base.path().join("root"), base.path().join("outside"));
        std::fs::create_dir_all(root.join("a").join("b")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(root.join("a").join("b").join("f.txt"), b"in").unwrap();
        std::fs::write(outside.join("secret.txt"), b"out").unwrap();
        symlink(&outside, root.join("link")).unwrap();
        symlink(&outside, root.join("a").join("lb")).unwrap();
        symlink(outside.join("secret.txt"), root.join("a").join("lf")).unwrap();
        let fd = open_real_dir(&std::fs::canonicalize(&root).unwrap()).unwrap();
        (base, fd)
    }

    fn code(res: io::Result<OwnedFd>) -> Option<i32> {
        res.err().and_then(|e| e.raw_os_error())
    }

    /// `open` (openat2) and the ENOSYS fallback `walk` (tested directly) agree on every case.
    #[test]
    fn openat2_and_the_nofollow_walk_refuse_links_and_escapes_alike() {
        type Opener = fn(BorrowedFd<'_>, &Path, OFlags, Mode) -> io::Result<OwnedFd>;
        let (base, root) = tree();
        let (r, loop_, xdev) = (root.as_fd(), Some(Errno::LOOP.raw_os_error()), Some(Errno::XDEV.raw_os_error()));
        for (label, f) in [("openat2", open as Opener), ("walk", walk as Opener)] {
            let rd = |rel: &str| f(r, Path::new(rel), OFlags::RDONLY, Mode::empty());
            let path = |rel: &str| f(r, Path::new(rel), OFlags::PATH, Mode::empty());
            assert!(rd("a/b/f.txt").is_ok(), "{label}: plain path");
            assert!(rd("a/./b/f.txt").is_ok(), "{label}: `.` is fine");
            assert!(rd("").is_ok() && path("a").is_ok(), "{label}: the folder itself");
            assert_eq!(code(rd("link/secret.txt")), loop_, "{label}: link folder");
            assert_eq!(code(rd("a/lb/secret.txt")), loop_, "{label}: nested link folder");
            assert_eq!(code(rd("a/lf")), loop_, "{label}: link as the last name");
            assert_eq!(code(path("a/lf")), loop_, "{label}: O_PATH on a link");
            assert_eq!(code(path("link")), loop_, "{label}: O_PATH on a link folder");
            assert_eq!(code(rd("../outside/secret.txt")), xdev, "{label}: `..` out of the folder");
            assert_eq!(code(rd("a/../../outside/secret.txt")), xdev, "{label}: `..` deeper");
            assert_eq!(code(rd("/etc/passwd")), xdev, "{label}: absolute path");
            let made = f(r, Path::new("a/b/new.txt"), OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL, Mode::from_bits_truncate(0o600));
            assert!(made.is_ok(), "{label}: create");
            drop(made);
            std::fs::remove_file(base.path().join("root").join("a").join("b").join("new.txt")).unwrap();
            assert_eq!(
                code(f(r, Path::new("link/new.txt"), OFlags::WRONLY | OFlags::CREATE, Mode::from_bits_truncate(0o600))),
                loop_,
                "{label}: create through a link folder"
            );
        }
        assert!(is_refusal(&io::Error::from(Errno::LOOP)) && !is_refusal(&io::Error::from(Errno::NOENT)));
    }

    #[test]
    fn a_real_dir_path_with_a_link_in_it_is_refused() {
        let (base, _root) = tree();
        let real = std::fs::canonicalize(base.path()).unwrap();
        assert!(open_real_dir(&real.join("root").join("a")).is_ok());
        assert_eq!(code(open_real_dir(&real.join("root").join("link"))), Some(Errno::LOOP.raw_os_error()));
        assert!(open_real_dir(Path::new("relative")).is_err());
    }
}
