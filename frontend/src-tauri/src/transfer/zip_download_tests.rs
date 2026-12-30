//! "Download as ZIP" (rounds 26, 26b): folders, links, special files, names, the archive check and Zip64. The live tests run the real
//! enqueue and queue against `tools/sftp_test_server.py` (port 0) with the stall watchdog's harness.

use super::stall_watchdog::tests::live::{live, pinned, Live};
use crate::models::{DownloadArchiveRequest, TransferListItem};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

fn zip_of(l: &Live, remote: &[&str], archive_name: &str) -> Result<TransferListItem, String> {
    let response = crate::transfer::enqueue_download_zip(
        l.observer(),
        Arc::clone(&l.state),
        DownloadArchiveRequest {
            remote_paths: remote.iter().map(|p| p.to_string()).collect(),
            local_dir: l.local.to_string_lossy().into_owned(),
            archive_name: archive_name.into(),
        },
    );
    match response.data {
        Some(item) if response.ok => Ok(item),
        _ => Err(response.error.unwrap_or_default()),
    }
}

/// Queues the ZIP and waits for it; the row must be completed.
fn completed_zip(l: &Live, remote: &[&str], archive_name: &str) -> TransferListItem {
    let item = zip_of(l, remote, archive_name).expect("queued");
    let row = l.settle(&item.id);
    assert_eq!(row.status, "completed", "{:?}; errors {:?}", row.error, l.errors(&item.id));
    row
}

/// (name, uncompressed size) of every entry, in archive order.
fn entries(path: &Path) -> Vec<(String, u64)> {
    let mut archive = zip2::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
    (0..archive.len())
        .map(|i| {
            let entry = archive.by_index(i).unwrap();
            (entry.name().unwrap().into_owned(), entry.size())
        })
        .collect()
}

fn unpacked(path: &Path, name: &str) -> Vec<u8> {
    let mut archive = zip2::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
    let mut data = Vec::new();
    archive.by_name(name).unwrap().read_to_end(&mut data).unwrap();
    data
}

fn files_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

fn quick() -> Duration {
    Duration::from_secs(30)
}

#[test]
fn live_empty_folders_are_kept_as_folder_entries() {
    let _pin = pinned("russh");
    let l = live(&[], false, quick());
    let root = l.server_root.join("d");
    fs::create_dir_all(root.join("empty")).unwrap();
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("sub").join("a.txt"), b"alpha").unwrap();
    let row = completed_zip(&l, &["/d"], "d");
    assert_eq!(row.error, None, "nothing was left out");
    let zip = l.local.join("d.zip");
    let names: Vec<String> = entries(&zip).into_iter().map(|(name, _)| name).collect();
    assert_eq!(names, ["d/", "d/empty/", "d/sub/", "d/sub/a.txt"]);
    assert_eq!(unpacked(&zip, "d/sub/a.txt"), b"alpha");
    assert_eq!(files_in(&l.local), ["d.zip"], "no temp left");
}

/// A folder link that points at its own ancestor is not followed (so the walk ends), a file link is stored as the
/// file it points to, a link with no target is skipped; both skips are named in the completion warning.
#[cfg(unix)]
#[test]
fn live_links_a_folder_loop_ends_and_a_file_link_is_stored_as_its_file() {
    use std::os::unix::fs::symlink;
    let _pin = pinned("russh");
    let l = live(&[], false, quick());
    let root = l.server_root.join("d");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("sub").join("a.txt"), b"alpha").unwrap();
    symlink("..", root.join("sub").join("loop")).unwrap();
    symlink("sub/a.txt", root.join("file_link")).unwrap();
    symlink("missing.txt", root.join("gone")).unwrap();
    let row = completed_zip(&l, &["/d"], "d");
    let zip = l.local.join("d.zip");
    assert_eq!(
        entries(&zip),
        [("d/".into(), 0), ("d/file_link".into(), 5), ("d/sub/".into(), 0), ("d/sub/a.txt".into(), 5)]
    );
    assert_eq!(unpacked(&zip, "d/file_link"), b"alpha", "the link's target content");
    assert_eq!(
        row.error.as_deref(),
        Some(
            "Some items are not in the archive. Links to folders are not followed: /d/sub/loop. \
             Links with a missing or unreadable target: /d/gone."
        )
    );
}

/// The loop alone: a folder link to its own parent. The old walk followed it until the server refused the path; the
/// enqueue runs on a thread here so a walk without end fails the test instead of hanging it.
#[cfg(unix)]
#[test]
fn live_a_folder_link_loop_ends_and_is_reported() {
    use std::os::unix::fs::symlink;
    let _pin = pinned("russh");
    let l = Arc::new(live(&[], false, quick()));
    let root = l.server_root.join("d");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("sub").join("a.txt"), b"alpha").unwrap();
    symlink("..", root.join("sub").join("loop")).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let walker = Arc::clone(&l);
    std::thread::spawn(move || {
        let _ = tx.send(zip_of(&walker, &["/d"], "d"));
    });
    let item = rx.recv_timeout(Duration::from_secs(30)).expect("the walk ended").expect("queued");
    let row = l.settle(&item.id);
    assert_eq!(row.status, "completed", "{:?}", row.error);
    let names: Vec<String> = entries(&l.local.join("d.zip")).into_iter().map(|(name, _)| name).collect();
    assert_eq!(names, ["d/", "d/sub/", "d/sub/a.txt"]);
    assert_eq!(row.error.as_deref(), Some("Some items are not in the archive. Links to folders are not followed: /d/sub/loop."));
}

/// A name that is not UTF-8 cannot be a ZIP entry name: it is skipped, counted and named by its folder; the rest of
/// the archive is written. On Windows the fixture serves a lone UTF-16 surrogate as invalid UTF-8 bytes.
#[test]
fn live_a_name_that_is_not_utf8_is_skipped_and_reported() {
    let _pin = pinned("russh");
    let l = live(&[], false, quick());
    let root = l.server_root.join("d");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("ok.txt"), b"ok").unwrap();
    #[cfg(unix)]
    let bad = {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::OsStr::from_bytes(b"bad\xffname.txt").to_os_string()
    };
    #[cfg(windows)]
    let bad = {
        use std::os::windows::ffi::OsStringExt;
        std::ffi::OsString::from_wide(&[u16::from(b'b'), 0xDC80, u16::from(b'x')])
    };
    fs::write(root.join(bad), b"x").unwrap();
    let row = completed_zip(&l, &["/d"], "d");
    let names: Vec<String> = entries(&l.local.join("d.zip")).into_iter().map(|(name, _)| name).collect();
    assert_eq!(names, ["d/", "d/ok.txt"]);
    assert_eq!(
        row.error.as_deref(),
        Some("Some items are not in the archive. 1 name that is not UTF-8 was skipped (in /d).")
    );
}

/// Unicode names round-trip (the UTF-8 flag is set, or the reader would decode them as CP437); on Windows a name of
/// 300 UTF-8 bytes (150 UTF-16 units, so NTFS takes it) is stored whole; Linux file systems stop at 255 bytes.
#[test]
fn live_unicode_and_long_names_round_trip() {
    let _pin = pinned("russh");
    let l = live(&[], false, quick());
    let long = if cfg!(windows) { "é".repeat(150) } else { "é".repeat(127) };
    let root = l.server_root.join("Fotos 日本");
    fs::create_dir_all(root.join(&long)).unwrap();
    fs::write(root.join("Grüße 😀.txt"), b"hello").unwrap();
    fs::write(root.join(&long).join("x.txt"), b"x").unwrap();
    let row = completed_zip(&l, &["/Fotos 日本"], "Fotos 日本");
    assert_eq!(row.error, None);
    let zip = l.local.join("Fotos 日本.zip");
    let names: Vec<String> = entries(&zip).into_iter().map(|(name, _)| name).collect();
    assert_eq!(
        names,
        ["Fotos 日本/".to_string(), "Fotos 日本/Grüße 😀.txt".into(), format!("Fotos 日本/{long}/"), format!("Fotos 日本/{long}/x.txt")]
    );
    assert_eq!(unpacked(&zip, "Fotos 日本/Grüße 😀.txt"), b"hello");
}

/// The archive's own file name follows the local-name rules: no separators or `..`; on Windows a reserved name
/// gets the usual `_` (CON -> CON_.zip), as a downloaded file would.
#[test]
fn live_the_archive_name_follows_the_local_name_rules() {
    let _pin = pinned("russh");
    let l = live(&[], false, quick());
    fs::write(l.server_root.join("a.txt"), b"alpha").unwrap();
    let refused = zip_of(&l, &["/a.txt"], "../escape").expect_err("a name with a separator is refused");
    assert!(refused.contains("not a safe local file name") || refused.contains("cannot be saved on Windows"), "{refused}");
    if cfg!(windows) {
        let row = completed_zip(&l, &["/a.txt"], "CON");
        assert_eq!(row.name, "CON_.zip");
        assert_eq!(files_in(&l.local), ["CON_.zip"]);
    }
}

/// A finished archive that no longer reads back (cut short after `finish`) fails the transfer at once, with no retry
/// (each would download everything again): the temp is removed and a zip already at the target is left byte for byte.
#[test]
fn live_a_damaged_archive_fails_at_once_and_leaves_the_existing_zip() {
    use sha2::{Digest, Sha256};
    let _pin = pinned("russh");
    let l = live(&[], false, quick());
    fs::write(l.server_root.join("a.txt"), b"alpha").unwrap();
    let mut old = zip2::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    old.start_file("old.txt", zip2::write::SimpleFileOptions::default()).unwrap();
    old.write_all(b"the user's old archive").unwrap();
    fs::write(l.local.join("broken.zip"), old.finish().unwrap().into_inner()).unwrap();
    let before = Sha256::digest(fs::read(l.local.join("broken.zip")).unwrap());
    super::download::TRUNCATE_FINISHED_ZIP.lock().unwrap().push("broken.zip".into());
    let item = zip_of(&l, &["/a.txt"], "broken").expect("queued");
    let row = l.settle(&item.id);
    super::download::TRUNCATE_FINISHED_ZIP.lock().unwrap().clear();
    assert_eq!(row.status, "permanently_failed", "{:?}", row.error);
    let error = row.error.unwrap_or_default();
    assert!(error.starts_with("The ZIP archive did not read back correctly"), "{error}");
    assert_eq!(l.errors(&item.id).len(), 1, "one attempt, no retry: {:?}", l.errors(&item.id));
    assert_eq!(Sha256::digest(fs::read(l.local.join("broken.zip")).unwrap()), before, "the existing zip is untouched");
    assert_eq!(files_in(&l.local), ["broken.zip"], "no temp left");
}

/// Queues on a thread and waits for the row, so a walk or a read that never ends fails the test instead of hanging it.
fn zip_within(l: &Arc<Live>, remote: &'static [&'static str], archive_name: &'static str) -> TransferListItem {
    let (tx, rx) = std::sync::mpsc::channel();
    let walker = Arc::clone(l);
    std::thread::spawn(move || {
        let row = zip_of(&walker, remote, archive_name).map(|item| walker.settle(&item.id));
        let _ = tx.send(row);
    });
    let row = rx.recv_timeout(Duration::from_secs(60)).expect("the ZIP download ended").expect("queued");
    assert_eq!(row.status, "completed", "{:?}", row.error);
    row
}

fn names_in(path: &Path) -> Vec<String> {
    entries(path).into_iter().map(|(name, _)| name).collect()
}

/// A link to a folder that the user selected is followed (once per real folder); a folder link inside it is not, and
/// is named; the same folder selected again (here as itself) is not walked twice.
#[cfg(unix)]
#[test]
fn live_a_selected_folder_link_is_followed_once() {
    use std::os::unix::fs::symlink;
    let _pin = pinned("russh");
    let l = Arc::new(live(&[], false, quick()));
    let root = l.server_root.join("d");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::create_dir_all(l.server_root.join("other")).unwrap();
    fs::write(root.join("sub").join("a.txt"), b"alpha").unwrap();
    fs::write(l.server_root.join("other").join("b.txt"), b"beta").unwrap();
    symlink("../../other", root.join("sub").join("inner")).unwrap();
    symlink("d", l.server_root.join("l")).unwrap();
    let row = zip_within(&l, &["/l", "/d"], "l");
    let zip = l.local.join("l.zip");
    assert_eq!(names_in(&zip), ["l/", "l/sub/", "l/sub/a.txt"]);
    assert_eq!(unpacked(&zip, "l/sub/a.txt"), b"alpha");
    assert_eq!(
        row.error.as_deref(),
        Some(
            "Some items are not in the archive. Links to folders are not followed: /l/sub/inner. \
             Folders already in the archive through another selected item: /d."
        )
    );
}

/// A selected link to its own ancestor: followed once, the same link met inside is not followed, so the walk ends;
/// selected next to the folder it points to, it is not walked again.
#[cfg(unix)]
#[test]
fn live_a_selected_link_loop_ends() {
    use std::os::unix::fs::symlink;
    let _pin = pinned("russh");
    let l = Arc::new(live(&[], false, quick()));
    let root = l.server_root.join("d");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("sub").join("a.txt"), b"alpha").unwrap();
    symlink("..", root.join("sub").join("loop")).unwrap();
    let row = zip_within(&l, &["/d/sub/loop"], "loop");
    assert_eq!(names_in(&l.local.join("loop.zip")), ["loop/", "loop/sub/", "loop/sub/a.txt"]);
    assert_eq!(
        row.error.as_deref(),
        Some("Some items are not in the archive. Links to folders are not followed: /d/sub/loop/sub/loop.")
    );
    let row = zip_within(&l, &["/d", "/d/sub/loop"], "both");
    assert_eq!(names_in(&l.local.join("both.zip")), ["d/", "d/sub/", "d/sub/a.txt"]);
    assert_eq!(
        row.error.as_deref(),
        Some(
            "Some items are not in the archive. Links to folders are not followed: /d/sub/loop. \
             Folders already in the archive through another selected item: /d/sub/loop."
        )
    );
}

/// Sockets, FIFOs and devices are never opened (a FIFO's open would block the server) and are named in the summary.
/// Linux: a real FIFO and a real socket; Windows has neither, so the fixture serves `*.fake-fifo` / `*.fake-sock` as
/// those types (and refuses to open them). The device is faked on both (mknod needs root).
#[test]
fn live_special_files_are_skipped_and_never_opened() {
    let _pin = pinned("russh");
    let l = Arc::new(live(&[], false, quick()));
    let root = l.server_root.join("d");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("a.txt"), b"alpha").unwrap();
    fs::write(root.join("tty.fake-chr"), b"").unwrap();
    #[cfg(unix)]
    let (_socket, fifo, socket) = {
        let fifo = std::ffi::CString::new(root.join("log.pipe").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) }, 0, "mkfifo");
        (std::os::unix::net::UnixListener::bind(root.join("app.sock")).unwrap(), "log.pipe", "app.sock")
    };
    #[cfg(windows)]
    let (fifo, socket) = {
        fs::write(root.join("log.fake-fifo"), b"").unwrap();
        fs::write(root.join("app.fake-sock"), b"").unwrap();
        ("log.fake-fifo", "app.fake-sock")
    };
    let row = zip_within(&l, &["/d"], "d");
    assert_eq!(names_in(&l.local.join("d.zip")), ["d/", "d/a.txt"]);
    assert_eq!(
        row.error,
        Some(format!("Downloaded 1 file, skipped 3 special files: d/{socket}, d/{fifo}, d/tty.fake-chr."))
    );
    let row = zip_within(&l, &["/d/tty.fake-chr", "/d/a.txt"], "one");
    assert_eq!(names_in(&l.local.join("one.zip")), ["a.txt"]);
    assert_eq!(row.error.as_deref(), Some("Downloaded 1 file, skipped 1 special file: tty.fake-chr."));
}

/// Counts bytes and position only, so a > 4 GiB entry needs no disk.
#[derive(Default)]
struct Sink {
    pos: u64,
    len: u64,
}

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.pos += buf.len() as u64;
        self.len = self.len.max(self.pos);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Seek for Sink {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.pos = match to {
            SeekFrom::Start(n) => n,
            SeekFrom::End(d) => (self.len as i64 + d) as u64,
            SeekFrom::Current(d) => (self.pos as i64 + d) as u64,
        };
        Ok(self.pos)
    }
}

/// An entry of 4 GiB + 1 MiB is accepted with the options the ZIP download picks from its size. Stored instead of
/// Deflated only to keep an unoptimised test build fast; the Zip64 choice is the same option either way.
#[test]
fn an_entry_over_4_gib_is_accepted() {
    let size = (4u64 << 30) + (1 << 20);
    let mut zip = zip2::ZipWriter::new(Sink::default());
    let options = super::download::archive_entry_options(size, None).compression_method(zip2::CompressionMethod::Stored);
    zip.start_file("big.bin", options).unwrap();
    let chunk = vec![0u8; 4 << 20];
    let mut left = size;
    while left > 0 {
        let n = left.min(chunk.len() as u64) as usize;
        zip.write_all(&chunk[..n]).expect("a > 4 GiB entry must be accepted");
        left -= n as u64;
    }
    let sink = zip.finish().expect("finish");
    assert!(sink.len > size);
}

/// A folder tree deeper than the cap stops at the cap and says where (unix: a 258-level path is too long for the
/// Windows fixture).
#[cfg(unix)]
#[test]
fn live_a_tree_deeper_than_the_cap_stops_there_and_is_reported() {
    let _pin = pinned("russh");
    let l = live(&[], false, quick());
    let mut deepest = l.server_root.join("d");
    for _ in 0..257 {
        deepest = deepest.join("a");
    }
    fs::create_dir_all(&deepest).unwrap();
    fs::write(deepest.join("bottom.txt"), b"b").unwrap();
    let row = completed_zip(&l, &["/d"], "d");
    let names: Vec<String> = entries(&l.local.join("d.zip")).into_iter().map(|(name, _)| name).collect();
    assert_eq!(names.len(), super::queue::ARCHIVE_MAX_DEPTH, "/d and 255 folders below it");
    let skipped = format!("/d{}", "/a".repeat(super::queue::ARCHIVE_MAX_DEPTH));
    assert_eq!(
        row.error.as_deref(),
        Some(format!("Some items are not in the archive. Folders more than 256 levels deep were skipped: {skipped}.").as_str())
    );
}

/// Rows queued before this change hold a plain array without `is_dir`; they still run as files.
#[test]
fn a_manifest_queued_before_folders_and_warnings_still_decodes() {
    let (entries, warning) =
        super::download::decode_archive_manifest(r#"[{"remote_path":"/a.txt","archive_path":"a.txt","size":5}]"#).unwrap();
    assert_eq!((entries.len(), entries[0].is_dir, entries[0].size, warning), (1, false, 5, None));
    let entry = super::types::ArchiveSourceEntry { remote_path: "/d".into(), archive_path: "d".into(), size: 0, is_dir: true, mtime: None };
    let raw = super::download::encode_archive_manifest(&[entry], Some("Some items are not in the archive. x")).unwrap();
    let (entries, warning) = super::download::decode_archive_manifest(&raw).unwrap();
    assert_eq!((entries[0].is_dir, warning.as_deref()), (true, Some("Some items are not in the archive. x")));
}

#[test]
fn the_warning_counts_and_shortens_its_lists() {
    let mut skips = super::queue::ArchiveSkips::default();
    assert_eq!(skips.warning(3), None);
    skips.non_utf8 = vec!["/d".into(), "/d".into(), "/e".into()];
    skips.folder_links = (0..12).map(|i| format!("/l{i}")).collect();
    assert_eq!(
        skips.warning(3).unwrap(),
        "Some items are not in the archive. Links to folders are not followed: /l0, /l1, /l2, /l3, /l4, /l5, /l6, \
         /l7, /l8, /l9 and 2 more. 3 names that are not UTF-8 were skipped (in /d, /e)."
    );
    skips.special = (0..11).map(|i| format!("s{i}.sock")).collect();
    assert_eq!(
        skips.warning(41).unwrap(),
        "Downloaded 41 files, skipped 11 special files: s0.sock, s1.sock, s2.sock, s3.sock, s4.sock, s5.sock, \
         s6.sock, s7.sock, s8.sock, s9.sock and 1 more. Some items are not in the archive. Links to folders are not \
         followed: /l0, /l1, /l2, /l3, /l4, /l5, /l6, /l7, /l8, /l9 and 2 more. 3 names that are not UTF-8 were \
         skipped (in /d, /e)."
    );
    let mut only_special = super::queue::ArchiveSkips::default();
    only_special.special = vec!["app.sock".into()];
    assert_eq!(only_special.warning(0).unwrap(), "Skipped 1 special file: app.sock.");
}
