//! Read plain PFS0 and HFS0 directory metadata. Keep the header probe
//! separate so an incomplete download can be identified without listing it.
use crate::metadata::regular;
use anyhow::{Context, Result, bail, ensure};
use std::{
    borrow::Cow,
    fs::File,
    io,
    ops::Range,
    os::{fd::AsFd, unix::fs::FileExt},
    path::{Path, PathBuf},
};

// Bound both on-disk metadata and decoded names. Repeated offsets into
// one long string can otherwise expand a small table many times over.
const MAX_TABLE: usize = 16 * 1024 * 1024;

struct Entry {
    name: String,
    range: Range<u64>,
}

struct Container<'a> {
    file: File,
    size: u64,
    label: Cow<'a, str>,
}

impl<'a> Container<'a> {
    fn open(path: &'a Path) -> Result<Self> {
        let file = regular(path)?;
        Ok(Self {
            size: file.metadata()?.len(),
            file,
            label: path.file_name().unwrap_or_default().to_string_lossy(),
        })
    }

    fn magic(&self, at: u64, expected: &[u8; 4]) -> Result<bool> {
        if self.size.saturating_sub(at) < 4 {
            return Ok(false);
        }
        let mut tag = [0; 4];
        self.file.read_exact_at(&mut tag, at)?;
        Ok(&tag == expected)
    }

    fn probe(&self) -> Result<(u64, bool)> {
        Ok((
            self.size,
            self.magic(0, b"PFS0")? || self.magic(0x100, b"HEAD")?,
        ))
    }

    // The returned position is the first data byte, also the cursor the
    // driver's file-based HFS0 helper leaves after reading the directory.
    fn directory(&self, span: Range<u64>, hfs: bool) -> Result<(u64, Vec<Entry>)> {
        let (kind, stride) = if hfs { ("HFS0", 64) } else { ("PFS0", 24) };
        let label = &self.label;
        let len = span
            .end
            .checked_sub(span.start)
            .context("Invalid directory range")?;
        let mut header = [0; 16];
        let read = len.min(16);
        self.file
            .read_exact_at(&mut header[..read as usize], span.start)?;
        if &header[..4] != kind.as_bytes() {
            return Ok((span.start + read, vec![]));
        }
        ensure!(read == 16, "truncated {kind} header: {label}");
        let count = u32::from_le_bytes(header[4..8].try_into()?) as usize;
        let strings = u32::from_le_bytes(header[8..12].try_into()?) as usize;
        // Both fields are u32 and our target is 64-bit.
        let table = count * stride + strings;
        ensure!(
            table as u64 <= len - 16,
            "truncated {kind} file-name table: {label}"
        );
        ensure!(table <= MAX_TABLE, "oversized {kind} directory: {label}");
        let mut bytes = vec![0; table];
        self.file.read_exact_at(&mut bytes, span.start + 16)?;
        let data = span.start + 16 + table as u64;
        let (rows, names) = bytes.split_at(count * stride);
        let mut entries = Vec::with_capacity(count);
        let mut budget = MAX_TABLE;
        for row in rows.chunks_exact(stride) {
            let off = u64::from_le_bytes(row[..8].try_into()?);
            let size = u64::from_le_bytes(row[8..16].try_into()?);
            let index = u32::from_le_bytes(row[16..20].try_into()?) as usize;
            ensure!(
                index < strings,
                "{kind} file-name offset outside the string table: {label}"
            );
            let tail = &names[index..];
            let end = match tail.iter().position(|&b| b == 0) {
                Some(n) => n,
                // Older PFS0 writers omitted the last name's terminator.
                None if !hfs => tail.len(),
                None => bail!("unterminated HFS0 file name: {label}"),
            };
            let name = String::from_utf8_lossy(&tail[..end]);
            budget = budget
                .checked_sub(name.len())
                .context("Directory names too large")?;
            ensure!(
                off <= span.end - data && size <= span.end - data - off,
                "{kind} entry outside its partition: {label}"
            );
            entries.push(Entry {
                name: name.into_owned(),
                range: data + off..data + off + size,
            });
        }
        Ok((data, entries))
    }

    fn package(&self) -> Result<Vec<Entry>> {
        if !self.magic(0x100, b"HEAD")? {
            return Ok(self.directory(0..self.size, false)?.1);
        }
        let mut offset = [0; 8];
        self.file
            .read_exact_at(&mut offset, 0x130)
            .context("truncated card header")?;
        let root = self
            .directory(u64::from_le_bytes(offset)..self.size, true)?
            .1;
        // Preserve the driver's last-entry-wins lookup.
        let Some(part) = root.into_iter().rev().find(|p| p.name == "secure") else {
            return Ok(vec![]);
        };
        Ok(self.directory(part.range, true)?.1)
    }
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let (mode, paths) = args.split_first().context("Missing inventory mode")?;
    let out = io::stdout().lock();
    match (mode.to_str(), paths) {
        (Some("probe"), _) => {
            let rows = paths
                .iter()
                .map(|p| Container::open(p)?.probe())
                .collect::<Result<Vec<_>>>()?;
            serde_json::to_writer(out, &rows)?;
        }
        (Some("names" | "pfs0"), [path]) => {
            let source = Container::open(path)?;
            let entries = if mode == Path::new("pfs0") {
                source.directory(0..source.size, false)?.1
            } else {
                source.package()?
            };
            serde_json::to_writer(
                out,
                &entries.into_iter().map(|e| e.name).collect::<Vec<_>>(),
            )?;
        }
        (Some("hfs0"), [offset]) => {
            // Read the same file the driver already holds, even if its
            // directory entry has since been replaced or unlinked.
            let file = File::from(io::stdin().as_fd().try_clone_to_owned()?);
            let meta = file.metadata()?;
            ensure!(meta.is_file(), "Expected a regular HFS0 input file");
            let source = Container {
                file,
                size: meta.len(),
                label: Cow::Borrowed("HFS0 input"),
            };
            let at = offset
                .to_str()
                .context("Invalid directory offset")?
                .parse()?;
            let (cursor, entries) = source.directory(at..source.size, true)?;
            let rows = entries
                .into_iter()
                .map(|e| (e.name, e.range.start))
                .collect::<Vec<_>>();
            serde_json::to_writer(out, &(cursor, rows))?;
        }
        _ => {
            bail!("Expected container-inventory probe|names|pfs0 PATH or hfs0 OFFSET < FILE")
        }
    }
    Ok(())
}
