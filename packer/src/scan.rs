//! Read the facts used by program selection from the same verified inventory
//! as extraction. A package reference is its position across the input NUPs.
use super::{Child, Source, Table, hex, nup_labels, selection, selection::Package, wide, word};
use crate::codec::Worker;
use anyhow::{Context, Result, ensure};
use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    io::{self, Write},
    path::Path,
};

const BASE: u8 = 0;
const UPDATE: u8 = 1;

// Authenticate the whole file with Worker::copy but retain only the two
// fixed-size regions needed for the ID, regardless of the claimed file size.
pub(crate) struct Npdm {
    header: [u8; 0x80],
    aci: [u8; 0x18],
    pos: u64,
}

impl Npdm {
    pub(crate) fn new() -> Self {
        Self {
            header: [0; 0x80],
            aci: [0; 0x18],
            pos: 0,
        }
    }

    pub(crate) fn id(&self) -> Result<u64> {
        ensure!(
            self.pos >= 0x80 && self.header.starts_with(b"META"),
            "not an NPDM"
        );
        let start = u64::from(word(&self.header, 0x70));
        let size = u64::from(word(&self.header, 0x74));
        ensure!(
            start >= 0x80
                && size >= 0x18
                && start + size <= self.pos
                && self.aci.starts_with(b"ACI0"),
            "no ACI0 section"
        );
        Ok(wide(&self.aci, 0x10))
    }
}

impl Write for Npdm {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let capture = |start: u64, target: &mut [u8]| {
            let from = start.max(self.pos);
            let to = (start + target.len() as u64).min(self.pos + bytes.len() as u64);
            if from < to {
                target[(from - start) as usize..(to - start) as usize]
                    .copy_from_slice(&bytes[(from - self.pos) as usize..(to - self.pos) as usize]);
            }
        };
        capture(0, &mut self.header);
        // A valid ACI0 can only start after the full header has arrived.
        let start = u64::from(word(&self.header, 0x70));
        if start >= 0x80 {
            capture(start, &mut self.aci);
        }
        self.pos += bytes.len() as u64;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// Metadata classification also needs to distinguish an NPDM from a NACP
// with a title beginning with the letters META.
pub(super) fn program_id(data: &[u8]) -> Result<u64> {
    let mut npdm = Npdm::new();
    npdm.write_all(data)?;
    npdm.id()
}

// Only the nonzero predicate of tree_bytes matters. Stop at the first
// nonempty file, and visit shared directory subtrees at most once.
fn nonempty(table: &Table<'_>, root: u32) -> Result<bool> {
    let mut pending = vec![root];
    let mut seen = HashSet::from([root]);
    while let Some(dir) = pending.pop() {
        for (_, child) in table.children(dir)? {
            match child {
                Child::Dir(id) if seen.insert(id) => pending.push(id),
                Child::File(file) if file.size != 0 => return Ok(true),
                _ => {}
            }
        }
    }
    Ok(false)
}

pub(super) fn kind_and_changes(table: &Table<'_>, row: &[u8; 64]) -> Result<(u8, bool)> {
    let changes = table.children(word(row, 8))?.any(|(name, child)| {
        matches!(child, Child::File(_))
            && matches!(name, b"CHANGED-FILES.txt" | b"REMOVED-FILES.txt")
    });
    // Some split containers number the first package as a base even when
    // it describes the changes relative to an earlier version.
    let kind = if row[24] == BASE && word(row, 20) != 0 && changes {
        UPDATE
    } else {
        row[24]
    };
    Ok((kind, changes))
}

fn package(table: &Table<'_>, row: &[u8; 64]) -> Result<Package> {
    let (kind, changes) = kind_and_changes(table, row)?;
    Ok(Package {
        kind,
        version: word(row, 20),
        title_id: wide(row, 0),
        standalone: row[25] & 1 != 0,
        changes,
        real: kind == BASE && nonempty(table, word(row, 8))?,
        romfs: table.rom(row)?.is_some(),
        program: None,
        ids: Default::default(),
    })
}

pub(super) fn package_name(path: &Path, row: &[u8; 64], kind: u8) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let label = match kind {
        BASE => "base".to_owned(),
        UPDATE => format!("update {}", word(row, 20)),
        2 => format!("addon {:016X}", wide(row, 0)),
        3 => "addon_update".to_owned(),
        _ => "system".to_owned(),
    };
    format!("{name} ({label})")
}

fn read_program(
    worker: &mut Worker,
    table: &Table<'_>,
    row: &[u8; 64],
    path: &Path,
    kind: u8,
) -> Result<Option<u64>> {
    let dir = word(row, 12);
    if dir == u32::MAX {
        return Ok(None);
    }
    if let Some(file) = table.file(dir, b"main.npdm")? {
        let mut npdm = Npdm::new();
        worker.copy(&file, &mut npdm).map_err(|_| {
            anyhow::anyhow!(
                "{}: main.npdm does not match its size or SHA-256 (damaged file)",
                path.display()
            )
        })?;
        return npdm.id().map(Some).map_err(|err| {
            let name = package_name(path, row, kind);
            anyhow::anyhow!("{name} exefs/main.npdm: {err}")
        });
    }
    Ok(None)
}

// Validate the selected package itself even if its staged files match the
// recorded digests. The source payload may have changed since selection.
pub(super) fn require_program(
    table: &Table<'_>,
    row: &[u8; 64],
    path: &Path,
    expected: u64,
) -> Result<()> {
    let (kind, _) = kind_and_changes(table, row)?;
    let name = package_name(path, row, kind);
    let dir = word(row, 12);
    let actual = if dir != u32::MAX && table.file(dir, b"main")?.is_some() {
        read_program(&mut Worker::new(), table, row, path, kind)?
    } else {
        None
    }
    .with_context(|| format!("{name}: no exefs/main and exefs/main.npdm"))?;
    ensure!(
        actual == expected,
        "{name}: program ID {actual:016X}, the base is {expected:016X}"
    );
    Ok(())
}

pub(super) fn run(program: &Path, layers: &[OsString]) -> Result<()> {
    let program = match program.to_str().context("Invalid NUP program index")? {
        "-" => None,
        s => Some(s.parse::<u64>().context("Invalid NUP program index")?),
    };
    ensure!(
        !layers.is_empty() && layers.len().is_multiple_of(2),
        "Expected NUP paths and table digests"
    );
    let mut sources = Vec::new();
    let mut packages = Vec::new();
    let mut total = 0;
    let mut paths = Vec::new();
    for pair in layers.as_chunks::<2>().0 {
        let path = Path::new(&pair[0]);
        let source = Source::open(path)?;
        total += source.toc.len();
        ensure!(total <= 768 << 20, "Combined NUP indexes too large");
        ensure!(
            pair[1] == OsStr::new(&hex(&source.sha)),
            "Package index changed since selection"
        );
        let table = source.table()?;
        let first = packages.len();
        for row in table.packages {
            packages.push(package(&table, row)?);
        }
        paths.push(path.to_string_lossy());
        sources.push((path, source, first));
    }
    let paths = paths.join(", ");
    selection::check_base(&paths, &packages)?;
    // Like the driver, diagnose missing bases before decoding any payloads,
    // then inspect base programs before updates, independent of file order.
    let mut worker = Worker::new();
    for kind in [BASE, UPDATE] {
        for &(path, ref source, first) in &sources {
            let table = source.table()?;
            for (index, row) in table.packages.iter().enumerate() {
                let pkg = &mut packages[first + index];
                if pkg.kind == kind && (kind == UPDATE || pkg.real) {
                    pkg.program = read_program(&mut worker, &table, row, path, kind)?;
                }
            }
        }
    }
    // Carry the versions already consulted by selection back to the driver.
    // Other versions stay lazy, including malformed, unused metadata.
    let mut labels = Vec::new();
    let mut result = selection::scan(&paths, &packages, program, |i| {
        let source_index = sources.partition_point(|&(_, _, first)| first <= i) - 1;
        let (path, source, first) = &sources[source_index];
        let (ids, versions) = nup_labels::read(source, path, i - first)?;
        labels.push(serde_json::json!([i, versions]));
        Ok(ids)
    })?;
    // app_package uses the first base in inventory order, even when it
    // only carries metadata. Avoid rewalking its entire tree for the
    // edition fallback. A standalone update is not a base.
    if let Some((i, base)) = packages.iter().enumerate().find(|(_, p)| p.kind == BASE) {
        result["app_base"] = serde_json::json!([i, !base.real]);
    }
    result["labels"] = serde_json::Value::Array(labels);
    writeln!(io::stdout().lock(), "{result}")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_across_decoder_boundaries() -> Result<()> {
        let mut bytes = vec![0; 560];
        bytes[..4].copy_from_slice(b"META");
        // Text in the header is not the ACI0 section.
        bytes[0x20..0x24].copy_from_slice(b"ACI0");
        bytes[0x70..0x74].copy_from_slice(&515u32.to_le_bytes());
        bytes[0x74..0x78].copy_from_slice(&45u32.to_le_bytes());
        bytes[515..519].copy_from_slice(b"ACI0");
        let id = 0x8123_4567_89ab_cdefu64;
        bytes[531..539].copy_from_slice(&id.to_le_bytes());
        for n in 0..=bytes.len() {
            let mut npdm = Npdm::new();
            npdm.write_all(&bytes[..n])?;
            npdm.write_all(&bytes[n..])?;
            assert_eq!(npdm.id()?, id);
            if n < bytes.len() {
                assert!(program_id(&bytes[..n]).is_err());
            }
        }
        for (offset, size) in [(0x20u32, 0x18u32), (515, 23), (u32::MAX, u32::MAX)] {
            bytes[0x70..0x74].copy_from_slice(&offset.to_le_bytes());
            bytes[0x74..0x78].copy_from_slice(&size.to_le_bytes());
            assert!(program_id(&bytes).is_err());
        }
        Ok(())
    }
}
