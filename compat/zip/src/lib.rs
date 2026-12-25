//! Narrow adapter for docx-rs and umya-spreadsheet until both accept zip 9.
//! All parsing and writing is performed by zip 9. Decode indexed names before
//! returning the entry so a malformed name propagates as a ZIP error.
use std::io::{Read, Seek};
use zip9::result::ZipResult;

pub use zip9::{CompressionMethod, ZipWriter, result, write};

pub mod read {
    pub use super::ZipArchive;
    pub use zip9::read::ZipFile;
}

pub struct ZipArchive<R>(zip9::ZipArchive<R>);

impl<R: Read + Seek> ZipArchive<R> {
    pub fn new(reader: R) -> ZipResult<Self> {
        zip9::ZipArchive::new(reader).map(Self)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn by_name(&mut self, name: &str) -> ZipResult<read::ZipFile<'_, R>> {
        self.0.by_name(name)
    }

    // Only the spreadsheet reader needs indexed access, for case-insensitive lookup.
    pub fn by_index(&mut self, index: usize) -> ZipResult<IndexedEntry> {
        let entry = self.0.by_index(index)?;
        Ok(IndexedEntry(entry.name()?.into_owned()))
    }
}

pub struct IndexedEntry(String);

impl IndexedEntry {
    pub fn name(&self) -> &str {
        &self.0
    }
}
