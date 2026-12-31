//! Package handles for the Mac driver. Normal selection transfers only one
//! row per package. Detailed record lists and member reads are opt-in
//! inspection operations, each bound to the original validated table digest.
use super::{Child, Source, Table, Worker, control, hex, index, scan, wide, word};
use anyhow::{Context, Result, bail, ensure};
use serde::{Serialize, Serializer, ser::SerializeSeq};
use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    io::{self, BufWriter, Write},
    path::Path,
};

fn code_index(table: &Table<'_>, exefs: u32) -> Result<Option<usize>> {
    if exefs == u32::MAX {
        return Ok(None);
    }
    let mut main = false;
    let mut npdm = None;
    for (name, child, i) in table.indexed_children(exefs)? {
        if let Child::File(_) = child {
            match name {
                b"main" => main = true,
                b"main.npdm" => npdm = Some(i),
                _ => {}
            }
        }
    }
    Ok(if main { npdm } else { None })
}

#[derive(Serialize)]
struct Package {
    title_id: u64,
    root: u32,
    exefs: u32,
    romfs: u32,
    version: u32,
    kind: u8,
    flags: u8,
    meta_off: u64,
    meta_size: u32,
    lists_changes: bool,
    name: String,
    #[serde(rename = "_npdm")]
    npdm: Option<usize>,
}

fn inventory(table: &Table<'_>, path: &Path, out: &mut impl Write) -> Result<()> {
    let h = &table.source.header;
    let start = u64::from(u16::from_le_bytes([h[4], h[5]]));
    let blob = if wide(h, 8) == start {
        wide(h, 56)
    } else {
        start
    };
    let bytes: u128 = table.files.iter().map(|row| u128::from(wide(row, 8))).sum();
    let summary = (
        hex(&table.source.sha),
        hex(&h[80..96]),
        blob,
        table.dirs.len(),
        table.files.len(),
        bytes,
    );
    write!(out, "[")?;
    serde_json::to_writer(&mut *out, &summary)?;
    write!(out, ",")?;
    let mut ser = serde_json::Serializer::new(&mut *out);
    let mut rows = ser.serialize_seq(Some(table.packages.len()))?;
    for row in table.packages {
        let (kind, lists_changes) = scan::kind_and_changes(table, row)?;
        let exefs = word(row, 12);
        rows.serialize_element(&Package {
            title_id: wide(row, 0),
            root: word(row, 8),
            exefs,
            romfs: table.rom(row)?.unwrap_or(u32::MAX),
            version: word(row, 20),
            kind,
            flags: row[25],
            meta_off: wide(row, 32),
            meta_size: word(row, 40),
            lists_changes,
            name: scan::package_name(path, row, kind),
            npdm: code_index(table, exefs)?,
        })?;
    }
    rows.end()?;
    write!(out, "]")?;
    Ok(())
}

// Count shared subtrees once per incoming edge, just as a recursive walk
// would, but evaluate each directory only once and never recurse on input.
fn tree_bytes(table: &Table<'_>, root: u32) -> Result<u128> {
    let mut sizes = HashMap::new();
    let mut pending = vec![(root, table.children(root)?, 0u128)];
    while let Some((id, children, total)) = pending.last_mut() {
        let size = match children.next() {
            Some((_, Child::File(f))) => u128::from(f.size),
            Some((_, Child::Dir(child))) => {
                let Some(&size) = sizes.get(&child) else {
                    pending.push((child, table.children(child)?, 0));
                    continue;
                };
                size
            }
            None => {
                sizes.insert(*id, *total);
                let finished = *total;
                pending.pop();
                if let Some((_, _, parent)) = pending.last_mut() {
                    *parent = parent
                        .checked_add(finished)
                        .context("NUP tree size overflow")?;
                }
                continue;
            }
        };
        *total = total.checked_add(size).context("NUP tree size overflow")?;
    }
    Ok(sizes[&root])
}

fn records(table: &Table<'_>, name: &str, out: &mut impl Write) -> Result<()> {
    let mut ser = serde_json::Serializer::new(out);
    let mut rows = ser.serialize_seq(None)?;
    match name {
        "dirs" => {
            for d in table.dirs {
                rows.serialize_element(&(
                    hex(index::name(d, table.pool)?),
                    word(d, 8),
                    word(d, 12),
                ))?;
            }
        }
        "files" => {
            for f in table.files {
                rows.serialize_element(&(
                    hex(index::name(f, table.pool)?),
                    wide(f, 8),
                    hex(&f[32..64]),
                    wide(f, 16),
                    wide(f, 24),
                    f[64],
                ))?;
            }
        }
        "slots" => {
            for s in table.slots {
                rows.serialize_element(&u32::from_le_bytes(*s))?;
            }
        }
        _ => bail!("Unknown NUP record type"),
    }
    rows.end()?;
    Ok(())
}

pub(super) fn run(path: &Path, args: &[OsString]) -> Result<()> {
    let source = Source::open(path).map_err(|err| anyhow::anyhow!("{}: {err}", path.display()))?;
    let table = source.table()?;
    let mut out = BufWriter::new(io::stdout().lock());
    if args.is_empty() {
        inventory(&table, path, &mut out)?;
    } else {
        let [expected, mode, rest @ ..] = args else {
            bail!("Expected table digest and NUP query");
        };
        ensure!(
            expected == OsStr::new(&hex(&source.sha)),
            "Package index changed since selection"
        );
        let num = |s: &OsString| -> Result<usize> {
            Ok(s.to_str().context("Invalid NUP index")?.parse()?)
        };
        match (mode.to_str().context("Invalid NUP query")?, rest) {
            (name, []) => records(&table, name, &mut out)?,
            ("tree", [i]) => write!(out, "{}", tree_bytes(&table, u32::try_from(num(i)?)?)?)?,
            ("meta", [i]) => control::inspect(&table, path, num(i)?, &mut out)?,
            ("copy", [i]) | ("head", [i, _]) => {
                let row = table.files.get(num(i)?).context("Invalid NUP file index")?;
                let x = table.extent(row);
                let mut worker = Worker::new();
                let result = match rest.get(1) {
                    Some(limit) => worker.write_prefix(&x, num(limit)? as u64, &mut out),
                    None => worker.copy(&x, &mut out),
                };
                result.map_err(|err| {
                    let name = index::name(row, table.pool).unwrap();
                    let label = String::from_utf8_lossy(&name[..name.len().min(1024)]);
                    anyhow::anyhow!("{}: {label}: {err}", path.display())
                })?;
            }
            _ => bail!("Invalid NUP query arguments"),
        }
    }
    Ok(out.flush()?)
}
