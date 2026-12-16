use planner_mod_contract::{Error, ModPackage, HOST_API, MAX_MANIFEST_BYTES};
use std::io::{Cursor, Write};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

const REVIEW: &[u8] = include_bytes!("fixtures/review.json");
fn package(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for (name, bytes) in files {
        zip.start_file(*name, opts).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}
#[test]
fn third_party_manifest_from_zip_is_accepted_without_extracting() {
    let bytes = package(&[("manifest.json", REVIEW)]);
    let decoded = ModPackage::read(&bytes, &HOST_API).unwrap();
    assert_eq!(decoded.manifest().id(), "org.example.review");
    assert_eq!(decoded.manifest_bytes(), REVIEW);
}
#[test]
fn nested_or_extra_files_and_expanded_size_are_rejected() {
    for files in [
        vec![("nested/manifest.json", REVIEW)],
        vec![("manifest.json", REVIEW), ("readme.txt", b"extra")],
    ] {
        assert_eq!(
            ModPackage::read(&package(&files), &HOST_API).err(),
            Some(Error::Archive)
        );
    }
    let too_big = vec![b' '; MAX_MANIFEST_BYTES + 1];
    assert_eq!(
        ModPackage::read(&package(&[("manifest.json", &too_big)]), &HOST_API).err(),
        Some(Error::Size)
    );
}
