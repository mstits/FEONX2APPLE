//! Shared validated view of an indexed RomFS or Metal shader image.
//! Only the directory index is resident, even for multi-GB payloads.
use anyhow::{Context, Result, ensure};
use std::{fs::File, os::unix::fs::FileExt, path::Path};
#[path = "../../native/romfs.rs"]
pub(crate) mod romfs;

pub(crate) const HEADER: u64 = 32;
pub(crate) const ENTRY: usize = 24;
pub(crate) const MAGIC: &[u8; 8] = b"DMROMFS1";

fn word(bytes: &[u8], start: usize) -> u64 {
    u64::from_le_bytes(bytes[start..start + 8].try_into().unwrap())
}

pub(crate) struct Image {
    pub(crate) file: File,
    index: Vec<u8>,
    pool: usize,
}

pub(crate) struct Entry<'a> {
    pub(crate) name: &'a [u8],
    pub(crate) start: u64,
    pub(crate) size: u64,
    pub(crate) directory: bool,
    pub(crate) damaged: bool,
}

impl Image {
    pub(crate) fn from_file(file: File, path: &Path, max_index: u64) -> Result<Self> {
        let len = file.metadata()?.len();
        let mut header = [0; HEADER as usize];
        file.read_exact_at(&mut header, 0)?;
        let (at, size, count) = (word(&header, 8), word(&header, 16), word(&header, 24));
        ensure!(
            &header[..8] == MAGIC
                && at >= HEADER
                && at <= len
                && size <= len - at
                && (1..=u32::MAX as u64).contains(&count)
                && count <= size / ENTRY as u64,
            "Invalid image header in {}",
            path.display()
        );
        let end = at + size;
        if end != len {
            ensure!(len - end >= 64, "Incomplete Metal trailer");
            let mut footer = [0; 64];
            file.read_exact_at(&mut footer, len - 64)?;
            ensure!(
                romfs::valid_trailer(&footer, end, len - 64) && footer[40..].is_ascii(),
                "Invalid Metal trailer"
            );
        }
        // Only the index is resident. Shader and game payloads can span many GB.
        ensure!(size <= max_index, "Image index too large");
        let mut index = Vec::new();
        index
            .try_reserve_exact(size as usize)
            .context("Image index too large")?;
        index.resize(size as usize, 0);
        let mut image = Self {
            file,
            index,
            pool: count as usize * ENTRY,
        };
        image.file.read_exact_at(&mut image.index, at)?;
        ensure!(
            romfs::validate(&image.index, count as usize, at).is_some(),
            "Invalid image index in {}",
            path.display()
        );
        // Image path lookup treats both slashes as directory separators.
        for k in 1..image.len() {
            ensure!(
                !image.entry(k).name.contains(&b'\\'),
                "Invalid image filename"
            );
        }
        Ok(image)
    }

    pub(crate) fn len(&self) -> usize {
        self.pool / ENTRY
    }

    // All offsets, name lengths and directory ranges have been checked by
    // romfs::validate, including strict sibling ordering and reachability.
    pub(crate) fn entry(&self, k: usize) -> Entry<'_> {
        let row = &self.index[k * ENTRY..][..ENTRY];
        let i = self.pool + u32::from_le_bytes(row[16..20].try_into().unwrap()) as usize;
        let n = u16::from_le_bytes([row[20], row[21]]) as usize;
        Entry {
            name: &self.index[i..i + n],
            start: word(row, 0),
            size: word(row, 8),
            directory: row[22] == 0,
            damaged: row[23] != 0,
        }
    }
    pub(crate) fn contains(&self, marker: &str) -> Result<bool> {
        ensure!(
            !marker.starts_with(['/', '\\']) && !marker.contains('\0'),
            "Invalid marker"
        );
        let mut current = self.entry(0);
        for part in marker
            .split(['/', '\\'])
            .filter(|s| !s.is_empty() && *s != ".")
        {
            ensure!(part != "..", "Invalid marker component");
            if !current.directory {
                return Ok(false);
            }
            let mut lo = current.start as usize;
            let end = lo + current.size as usize;
            let mut hi = end;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if self.entry(mid).name < part.as_bytes() {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            if lo == end {
                return Ok(false);
            }
            current = self.entry(lo);
            if current.name != part.as_bytes() {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
