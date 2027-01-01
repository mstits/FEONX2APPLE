//! IDCL v12 (standard and extended), v13 and RES v5 archives.
//! RES patches are cumulative. The latest directory can name any earlier
//! part, including the original base archive.
use crate::split_aplib::{inflate_with, zlib_error};
use crate::split_binary::{pointer, word};
use crate::split_rdhs::magic_repr;
use anyhow::{Context, Result, bail, ensure};
use flate2::Decompress;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

const LIMIT: usize = 64 << 20;

fn idcl(d: &[u8], label: &str, probe: bool) -> Result<Value> {
    let v13 = d.starts_with(b"IDCL\r\0\0\0");
    ensure!(
        d.len() >= if v13 { 0x88 } else { 0x78 },
        "{label}: truncated IDCL header"
    );
    let (header, counts, tables) = if v13 {
        (0x88, 0x24, 0x44)
    } else if pointer(d, 0x50) == 0x7c {
        (0x7c, 0x20, 0x40)
    } else {
        (0x78, 0x28, 0x48)
    };
    let count = word(d, counts);
    let ids = word(d, counts + 8);
    let refs = word(d, counts + 12);
    let extra = if v13 { word(d, counts + 16) } else { 0 };
    let names = pointer(d, tables);
    let end = pointer(d, tables + 8);
    let directory = pointer(d, tables + 16);
    let id_at = pointer(d, tables + 32);
    let data = pointer(d, tables + 40);
    let references = id_at + (4 * ids + 16 * extra) as u128;
    let refs_end = references + (8 * refs) as u128;
    // Some empty archives end at the metadata footer before alignment.
    // Compare all 64-bit input offsets in wide arithmetic before slicing.
    ensure!(
        header <= directory
            && directory + (144 * count) as u128 <= names
            && names + 8 <= end
            && end <= id_at
            && refs_end <= data
            && refs_end <= d.len() as u128
            && (!v13 || pointer(d, 0x78) == refs_end),
        "{label}: IDCL directory or name tables outside the archive"
    );
    let names = names as usize;
    let n = pointer(d, names);
    let base = names as u128 + 8 * (n + 1);
    ensure!(
        base <= end,
        "{label}: IDCL string offsets outside the name table"
    );
    let string = |index: u128| -> Result<&[u8]> {
        ensure!(
            index < n,
            "{label}: IDCL string index {index} outside the name table"
        );
        let off = pointer(d, names + 8 * (index as usize + 1));
        ensure!(
            off < end - base,
            "{label}: IDCL string offset {off:#x} outside the name table"
        );
        Ok(&d[(base + off) as usize..end as usize])
    };
    let mut rows = Vec::new();
    let mut compressed = false;
    let mut last = None;
    let at = directory as usize;
    for row in d[at..at + 144 * count].as_chunks::<144>().0 {
        let reference = pointer(row, 0x20);
        ensure!(
            reference + 1 < refs as u128,
            "{label}: IDCL reference {reference} outside the type and name table"
        );
        let at = references as usize + 8 * reference as usize;
        let kind = pointer(d, at);
        if !matches!(last,Some((prev,_)) if prev==kind) {
            let name = string(kind)?;
            let selected = name.starts_with(b"renderProgResource\0")
                || name.starts_with(b"renderprogresource\0")
                || name.starts_with(b"renderprogdxrpipeline\0");
            last = Some((kind, selected));
        }
        if !matches!(last, Some((_, true))) {
            continue;
        }
        let bytes = string(pointer(d, at + 8))?;
        let stop = memchr::memchr(0, bytes)
            .with_context(|| format!("{label}: unterminated IDCL shader name"))?;
        let (start, stored, raw) = (pointer(row, 0x38), pointer(row, 0x40), pointer(row, 0x48));
        let name = || String::from_utf8_lossy(&bytes[..stop]);
        ensure!(
            start >= data && stored > 0 && raw > 0 && start + stored <= d.len() as u128,
            "{label}: IDCL shader {}: invalid payload range or size",
            name()
        );
        ensure!(
            stored.max(raw) <= LIMIT as u128,
            "{label}: IDCL shader {}: payload exceeds 64 MiB limit",
            name()
        );
        compressed |= stored != raw;
        if !probe {
            rows.push(json!([
                name(),
                start as usize,
                stored as usize,
                raw as usize
            ]));
        }
    }
    Ok(if probe {
        compressed.into()
    } else {
        Value::Array(rows)
    })
}

#[derive(Default)]
struct Archive<'a> {
    indices: BTreeMap<usize, &'a str>,
    parts: BTreeMap<usize, &'a str>,
}

fn jobs(f: &Value) -> Result<Value> {
    let files = f["files"].as_array().context("Missing RES file list")?;
    let mut heads = HashMap::new();
    for row in files {
        heads.insert(
            row[0].as_str().context("Missing RES filename")?,
            row[1] == true,
        );
    }
    let mut archives = BTreeMap::<&str, Archive>::new();
    for row in files {
        if row[1] != true {
            continue;
        }
        let path = row[0].as_str().context("Missing RES filename")?;
        if let Some(stem) = path.strip_suffix(".index") {
            if let Some((&base, _)) = heads.get_key_value(format!("{stem}.resources").as_str()) {
                let group = archives.entry(stem).or_default();
                group.indices.insert(0, path);
                group.parts.insert(0, base);
            }
            continue;
        }
        let Some((stem, ext @ ("patch" | "pindex"))) = path.rsplit_once('.') else {
            continue;
        };
        let (prefix, n) = stem
            .rsplit_once('_')
            .and_then(|(s, k)| {
                if k.len() != 3 || !k.bytes().all(|c| c.is_ascii_digit()) {
                    return None;
                }
                Some((s, k.parse::<usize>().ok()?))
            })
            .unwrap_or((stem, 1));
        if n == 0 {
            continue;
        }
        let group = archives.entry(prefix).or_default();
        let target = if ext == "patch" {
            &mut group.parts
        } else {
            &mut group.indices
        };
        target.insert(n, path);
    }
    let mut taken = Vec::new();
    let mut jobs = Vec::new();
    for group in archives.into_values() {
        if !group.indices.contains_key(&0) {
            continue;
        }
        taken.extend(group.indices.values().chain(group.parts.values()).copied());
        let index = group.indices.last_key_value().unwrap().1;
        let parts = group
            .parts
            .into_iter()
            .filter(|(_, p)| heads[p])
            .collect::<BTreeMap<_, _>>();
        jobs.push(json!([index, parts]));
    }
    Ok(json!([jobs, taken]))
}

fn big(d: &[u8], at: usize) -> usize {
    u32::from_be_bytes(d[at..at + 4].try_into().unwrap()) as usize
}

fn field<'a>(d: &'a [u8], pos: &mut usize, n: usize) -> Result<&'a [u8]> {
    let end = *pos + n;
    let value=d.get(*pos..end).with_context(||format!(
        "struct: unpack_from requires a buffer of at least {end} bytes for unpacking {n} bytes at offset {} (actual buffer size is {})",*pos,d.len()))?;
    *pos = end;
    Ok(value)
}

fn string<'a>(d: &'a [u8], pos: &mut usize, label: &str) -> Result<&'a [u8]> {
    let n = word(field(d, pos, 4)?, 0);
    ensure!(n <= d.len() - *pos, "{label}: RES string outside index");
    field(d, pos, n)
}

fn directory(data: &[u8], label: &str, patches: &Value, rows: &mut Vec<Value>) -> Result<()> {
    ensure!(
        data.len() >= 32 && data.starts_with(b"\x05SER"),
        "{label}: invalid RES index header"
    );
    let length = big(data, 4);
    ensure!(
        (4..=LIMIT).contains(&length),
        "{label}: invalid RES index length {length}"
    );
    let d = &data[32..];
    ensure!(
        d.len() == length,
        "{label}: RES index length does not match file"
    );
    let mut pos = 4;
    let mut groups = BTreeMap::<u8, Vec<Value>>::new();
    for _ in 0..big(d, 0) {
        pos += 4;
        let kind = string(d, &mut pos, label)?;
        string(d, &mut pos, label)?;
        let name = string(d, &mut pos, label)?;
        let tail = field(d, &mut pos, 21)?;
        if kind != b"renderProg" || !name.starts_with(b"generated/nx/") || !name.ends_with(b".sb") {
            continue;
        }
        let at = u64::from_be_bytes(tail[..8].try_into().unwrap());
        let (size, stored, patch) = (big(tail, 8), big(tail, 12), tail[20]);
        ensure!(
            (1..=LIMIT).contains(&size) && (1..=LIMIT).contains(&stored) && at >= 4,
            "{label}: invalid RES shader range for {}",
            magic_repr(name)
        );
        let name = String::from_utf8_lossy(name);
        if patches.is_null() {
            rows.push(json!([patch, name, at, stored, size]));
        } else {
            ensure!(
                !patches[patch.to_string()].is_null(),
                "RES shader references missing or invalid archive {patch}"
            );
            groups
                .entry(patch)
                .or_default()
                .push(json!([name, at, stored, size]));
        }
    }
    ensure!(
        pos == d.len(),
        "{label}: RES directory does not fill its index"
    );
    for (patch, mut members) in groups {
        members.sort_by_key(|r| r[1].as_u64());
        rows.push(Value::Array(vec![
            patches[patch.to_string()].clone(),
            Value::Array(members),
        ]));
    }
    Ok(())
}

fn shader(d: &[u8], f: &Value) -> Result<Vec<u8>> {
    let size = f["size"].as_u64().context("Missing RES shader size")? as usize;
    let stored = f["stored"].as_u64().context("Missing RES stored size")? as usize;
    ensure!(stored == d.len(), "truncated RES shader");
    let mut decoded = Vec::new();
    let data = if size == stored {
        d
    } else {
        let used = inflate_with(
            Decompress::new(false),
            d,
            &mut decoded,
            size.saturating_add(1),
        )
        .map_err(|e| anyhow::anyhow!("zlib: {}", zlib_error(&e)))?;
        // RES may end on a streaming Z_SYNC_FLUSH rather than a final block.
        ensure!(
            decoded.len() == size
                && (used == Some(stored) || used.is_none() && d.ends_with(b"\0\0\xff\xff")),
            "invalid RES shader Deflate stream"
        );
        &decoded
    };
    ensure!(
        data.len() >= 8 && big(data, 4) == data.len() - 8,
        "invalid RES shader binary length"
    );
    Ok(data[8..].to_vec())
}

pub(super) fn run(op: &str, d: &[u8], label: &str, f: &Value) -> Result<(Value, Vec<u8>)> {
    let info = match op {
        "idcl" => idcl(d, label, f["probe"] == true)?,
        "jobs" => jobs(f)?,
        "directory" => {
            let mut rows = Vec::new();
            let error = directory(d, label, &f["patches"], &mut rows)
                .err()
                .map(|e| e.to_string());
            Value::Array(vec![Value::Array(rows), json!(error)])
        }
        "shader" => return Ok((Value::Null, shader(d, f)?)),
        _ => bail!("Unknown id Tech resource operation"),
    };
    Ok((info, Vec::new()))
}
