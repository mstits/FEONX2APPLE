//! Falcom virtual packages and Shift's separate big-endian index and archive.
//! Adapted from nxnative shader_split.py (MIT). Borrow the index from
//! read-only file mappings so large archived payloads stay out of memory.
use crate::split_aplib::{inflate, zlib_error};
use crate::split_binary::{pointer, word};
use crate::split_mt::terminated;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::HashMap;

fn pkg(d: &[u8]) -> Value {
    if d.len() < 0x58 || word(d, 0) != 0 {
        return Value::Null;
    }
    let n = word(d, 4);
    let end = 8 + n * 0x50;
    if n == 0 || end > d.len() || word(d, 0x50) != end {
        return Value::Null;
    }
    let mut rows = Vec::new();
    for entry in d[8..end].as_chunks::<0x50>().0 {
        let (size, stored, off, flags) = (
            word(entry, 0x40),
            word(entry, 0x44),
            word(entry, 0x48),
            word(entry, 0x4c),
        );
        if off + stored > d.len() || (stored > 0 && off < end) {
            return Value::Null;
        }
        let name = String::from_utf8_lossy(terminated(&entry[..0x40]));
        rows.push(json!([name, size, stored, off, flags]));
    }
    Value::Array(rows)
}

// A virtual package can refer to a blob that another package already
// named. Borrow opaque IDs and names from the mapped index and keep
// only the first applicable name in package order.
fn pka(d: &[u8], label: &str) -> Result<Value> {
    let size = d.len();
    ensure!(
        size >= 12,
        "{label}: PKA archive is shorter than its header ({size} bytes)"
    );
    ensure!(
        word(d, 0) == 0x7ff7cf0d,
        "{label}: PKA header magic {:08x}, expected 0dcff77f",
        be32(d, 0)
    );
    let count = word(d, 4);
    ensure!(
        count <= (size - 12) / 36,
        "{label}: PKA header lists {count} packages, more than fit in the archive"
    );
    let mut names = HashMap::new();
    let mut at = 8;
    for i in 0..count {
        ensure!(
            at + 36 <= size,
            "{label}: PKA package {i} header runs past the end of the archive"
        );
        let pkg = terminated(&d[at..at + 32]);
        let n = word(d, at + 32);
        at += 36;
        ensure!(
            n <= (size - at) / 96,
            "{label}: PKA package {} lists {n} entries, more than fit in the archive",
            String::from_utf8_lossy(pkg)
        );
        for entry in d[at..at + 96 * n].as_chunks::<96>().0 {
            let name = terminated(&entry[..64]);
            if [b".dds.phyre".as_slice(), b".dae.phyre", b".xml"]
                .iter()
                .any(|suffix| {
                    name[name.len().saturating_sub(suffix.len())..].eq_ignore_ascii_case(suffix)
                })
            {
                continue;
            }
            names.entry(&entry[64..]).or_insert((pkg, name));
        }
        at += 96 * n;
    }
    ensure!(
        at + 4 <= size,
        "{label}: PKA file table count runs past the end of the archive"
    );
    let count = word(d, at);
    at += 4;
    ensure!(
        count <= (size - at) / 52,
        "{label}: PKA file table lists {count} files, more than fit in the archive"
    );
    let end = at + 52 * count;
    let mut rows = Vec::new();
    for (i, entry) in d[at..end].as_chunks::<52>().0.iter().enumerate() {
        let off = pointer(entry, 32) as usize;
        let stored = word(entry, 40);
        if stored == 0 {
            continue;
        }
        ensure!(
            off >= end && off <= size && stored <= size - off,
            "{label}: PKA file entry {i} ({stored:#x} bytes at {off:#x}) lies outside archive data ({end:#x}..{size:#x})"
        );
        if let Some(&(pkg, name)) = names.get(&entry[..32]) {
            rows.push(json!([
                String::from_utf8_lossy(pkg),
                String::from_utf8_lossy(name),
                off,
                stored,
                word(entry, 44),
                word(entry, 48)
            ]));
        }
    }
    Ok(Value::Array(rows))
}

fn be32(d: &[u8], at: usize) -> usize {
    u32::from_be_bytes(d[at..at + 4].try_into().unwrap()) as usize
}

fn pkh(d: &[u8], label: &str, size: Option<u64>) -> Result<Value> {
    ensure!(
        d.len() >= 8,
        "{label}: PKH index is shorter than its header ({} bytes)",
        d.len()
    );
    ensure!(
        d.starts_with(b"PKH\0"),
        "{label}: PKH header magic {:08x}, expected 504b4800",
        be32(d, 0)
    );
    let count = be32(d, 4);
    let need = 8 + count * 24;
    ensure!(
        d.len() == need,
        "{label}: PKH index is {} bytes, expected {need} for {count} entries",
        d.len()
    );
    // When stat fails the caller must still diagnose a broken index first.
    let Some(size) = size else {
        return Ok(Value::Null);
    };
    let mut rows = Vec::new();
    for (i, entry) in d[8..].as_chunks::<24>().0.iter().enumerate() {
        let flags = be32(entry, 4);
        ensure!(
            flags == 0,
            "{label}: PKH entry {i} has unexpected flags {flags:#x}"
        );
        let off = u64::from_be_bytes(entry[8..16].try_into().unwrap());
        let raw = be32(entry, 16);
        let compressed = be32(entry, 20);
        let stored = if compressed != 0 { compressed } else { raw };
        ensure!(
            stored == 0 || (off <= size && stored as u64 <= size - off),
            "{label}: PKH entry {i} ({stored:#x} bytes at {off:#x}) lies outside .pk ({size:#x} bytes)"
        );
        if raw > 0 {
            rows.push(json!([i, be32(entry, 0), off, raw, compressed]));
        }
    }
    Ok(Value::Array(rows))
}

fn skip(d: &[u8]) -> bool {
    matches!(
        d.first_chunk::<4>(),
        Some(
            b"BNTX"
                | b"@UTF"
                | b"AFS2"
                | b"@EFF"
                | b"<?xm"
                | b"\xff\xfeT\0"
                | b"80AE"
                | b"BLP\0"
                | b"TTBI"
        )
    )
}

fn shift(d: &[u8], label: &str, entry: &Value) -> Result<(Value, Vec<u8>)> {
    let [i, h, off, size, packed]: [usize; 5] = serde_json::from_value(entry.clone())?;
    let name = format!("{label}#{i}:{h:08x}");
    let stored = if packed != 0 { packed } else { size };
    let tail = d.get(off..).unwrap_or_default();
    let data = &tail[..stored.min(tail.len())];
    let mut buf = Vec::new();
    // Probe at most 512 bytes before decoding a potentially large texture.
    let ignored = if packed != 0 {
        inflate(&data[..data.len().min(512)], &mut buf, 16).is_ok() && skip(&buf)
    } else {
        skip(data)
    };
    if ignored {
        return Ok((Value::Null, Vec::new()));
    }
    ensure!(
        data.len() == stored,
        "{name}: short read ({:#x} of {stored:#x} bytes)",
        data.len()
    );
    if packed == 0 {
        return Ok((json!([name, off, size]), Vec::new()));
    }
    buf.clear();
    let consumed = inflate(data, &mut buf, usize::MAX)
        .map_err(|e| anyhow::anyhow!("{name}: zlib error: {}", zlib_error(&e)))?;
    if consumed.is_none() {
        bail!(
            "{name}: zlib error: Error -5 while decompressing data: incomplete or truncated stream"
        )
    }
    ensure!(
        buf.len() == size,
        "{name}: inflated to {:#x} bytes, expected {size:#x}",
        buf.len()
    );
    Ok((json!([name, 0, size]), buf))
}

pub(crate) fn run(d: &[u8], fields: &Value) -> Result<(Value, Vec<u8>)> {
    let label = fields["label"].as_str().context("Missing package label")?;
    let mode = fields["mode"]
        .as_str()
        .context("Missing package reader mode")?;
    let result = match mode {
        "pkg" => pkg(d),
        "pka" => pka(d, label)?,
        "pkh" => pkh(d, label, fields["size"].as_u64())?,
        "shift" => return shift(d, label, &fields["entry"]),
        _ => bail!("Unknown package reader {mode}"),
    };
    Ok((result, Vec::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn big_endian_indices_use_the_combined_file_extent() -> Result<()> {
        for i in 0..256_u64 {
            let mut index = b"PKH\0\0\0\0\x01".to_vec();
            let at = (i << 32) + i;
            let n = 1 + i as u32;
            index.extend_from_slice(&n.to_be_bytes());
            index.extend_from_slice(&[0; 4]);
            index.extend_from_slice(&at.to_be_bytes());
            index.extend_from_slice(&n.to_be_bytes());
            index.extend_from_slice(&[0; 4]);
            let size = at + u64::from(n);
            assert_eq!(pkh(&index, "data", Some(size))?, json!([[0, n, at, n, 0]]));
            assert!(pkh(&index, "data", Some(size - 1)).is_err());
            index[16..24].fill(0xff);
            assert!(pkh(&index, "data", Some(u64::MAX)).is_err());
        }
        Ok(())
    }

    #[test]
    fn index_truncation_and_unrelated_files_are_distinct() {
        assert!(pkg(&[0; 4096]).is_null());
        assert!(pka(&[0; 11], "data").is_err());
        assert!(pkh(b"PKH\0\0\0\0\0", "data", Some(0)).is_ok());
        assert!(pkh(b"PKH\0\0\0\0\x01", "data", Some(0)).is_err());
    }
}
