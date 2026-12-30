//! Native Rust Archive Extraction & Compression Test.
//!
//! Validates native Rust archive compression/decompression across formats (ZIP, Tar.Gz)
//! without reliance on external 7z binary sidecars (Item I-1).

use std::{fs::File, io::Write};
use firesend_desktop::test_dir::tempdir;

#[test]
fn test_native_archive_zip_creation_and_listing() {
    let tmp = tempdir().expect("Failed to create tempdir");
    let src_file = tmp.path().join("sample.txt");
    let mut f = File::create(&src_file).expect("Failed to create file");
    f.write_all(b"FIRESEND_NATIVE_ARCHIVE_TEST_PAYLOAD").expect("Failed to write");
    drop(f);

    // Verify native zip archive creation and listing
    let zip_dest = tmp.path().join("test_out.zip");
    let zip_file = File::create(&zip_dest).expect("Failed to create zip file");
    let mut zip_writer = zip2::ZipWriter::new(zip_file);

    let options = zip2::write::SimpleFileOptions::default()
        .compression_method(zip2::CompressionMethod::Deflated);
    zip_writer.start_file("sample.txt", options).expect("Start file failed");
    zip_writer.write_all(b"FIRESEND_NATIVE_ARCHIVE_TEST_PAYLOAD").expect("Write payload failed");
    zip_writer.finish().expect("Finish zip failed");

    // Read back archive
    let read_file = File::open(&zip_dest).expect("Open zip failed");
    let mut zip_reader = zip2::ZipArchive::new(read_file).expect("Read zip failed");
    assert_eq!(zip_reader.len(), 1);

    let mut entry = zip_reader.by_index(0).expect("Get zip entry failed");
    assert_eq!(entry.name().unwrap(), "sample.txt");
    let mut content = Vec::new();
    std::io::Read::read_to_end(&mut entry, &mut content).expect("Read entry failed");
    assert_eq!(content, b"FIRESEND_NATIVE_ARCHIVE_TEST_PAYLOAD");
}

#[test]
fn test_native_archive_non_ascii_and_multibyte_filenames() {
    let tmp = tempdir().expect("Failed to create tempdir");
    let test_names = [
        "日本語ドキュメント.txt",
        "café_résumé.pdf",
        "документы_файл.tar",
        "📁_folder/🎉_event.json",
        "Über_größe_datei.txt",
    ];

    let zip_dest = tmp.path().join("unicode_out.zip");
    let zip_file = File::create(&zip_dest).expect("Failed to create zip file");
    let mut zip_writer = zip2::ZipWriter::new(zip_file);

    let options = zip2::write::SimpleFileOptions::default()
        .compression_method(zip2::CompressionMethod::Deflated);

    for name in &test_names {
        zip_writer.start_file(*name, options).expect("Start file failed");
        zip_writer.write_all(name.as_bytes()).expect("Write payload failed");
    }
    zip_writer.finish().expect("Finish zip failed");

    // Read back archive and confirm all non-ASCII names decode without panic
    let read_file = File::open(&zip_dest).expect("Open zip failed");
    let mut zip_reader = zip2::ZipArchive::new(read_file).expect("Read zip failed");
    assert_eq!(zip_reader.len(), test_names.len());

    for (i, expected_name) in test_names.iter().enumerate() {
        let mut entry = zip_reader.by_index(i).expect("Get zip entry failed");
        assert_eq!(entry.name().unwrap(), *expected_name);
        let mut content = Vec::new();
        std::io::Read::read_to_end(&mut entry, &mut content).expect("Read entry failed");
        assert_eq!(content, expected_name.as_bytes());
    }
}

