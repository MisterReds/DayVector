use crate::{Error, Manifest, Result, MAX_MANIFEST_BYTES};
use semver::Version;
use std::io::{Cursor, Read};
use zip::{CompressionMethod, ZipArchive};

pub const MAX_PACKAGE_BYTES: usize = 64 * 1024;

pub struct ModPackage {
    raw_manifest: Vec<u8>,
    manifest: Manifest,
}

impl ModPackage {
    /// Version 1 hosts a single declarative manifest. Nothing is extracted
    /// and unknown entries (including "resources" until supported) are denied.
    pub fn read(bytes: &[u8], host: &Version) -> Result<Self> {
        if bytes.len() > MAX_PACKAGE_BYTES {
            return Err(Error::Size);
        }
        let mut zip = ZipArchive::new(Cursor::new(bytes)).map_err(|_| Error::Archive)?;
        if zip.len() != 1
            || zip.has_duplicate_names()
            || zip.offset() != 0
            || zip.has_overlapping_entries().map_err(|_| Error::Archive)?
        {
            return Err(Error::Archive);
        }
        zip.validate_header_consistency()
            .map_err(|_| Error::Archive)?;
        let entry = zip.by_index(0).map_err(|_| Error::Archive)?;
        if entry.name_raw() != b"manifest.json"
            || !entry.is_file()
            || !matches!(
                entry.compression(),
                CompressionMethod::Stored | CompressionMethod::Deflated
            )
            || entry
                .unix_mode()
                .is_some_and(|m| !matches!(m & 0o170000, 0 | 0o100000))
        {
            return Err(Error::Archive);
        }
        if entry.size() > MAX_MANIFEST_BYTES as u64 {
            return Err(Error::Size);
        }
        let size = entry.size() as usize;
        let mut raw_manifest = Vec::with_capacity(size);
        entry
            .take((MAX_MANIFEST_BYTES + 1) as u64)
            .read_to_end(&mut raw_manifest)
            .map_err(|_| Error::Archive)?;
        if raw_manifest.len() != size {
            return Err(Error::Archive);
        }
        let manifest = Manifest::read(&raw_manifest, host)?;
        Ok(Self {
            raw_manifest,
            manifest,
        })
    }
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }
    pub fn manifest_bytes(&self) -> &[u8] {
        &self.raw_manifest
    }
}
