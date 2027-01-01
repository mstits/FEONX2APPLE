//! Footer-indexed LSPK v13 packages, numbered parts and BSHD v1 records.
//! Layout per nxnative and LSLib, https://github.com/Norbyte/lslib/tree/master/LSLib/LS
use super::{lz4, number, range};
use crate::split_aplib::{inflate, zlib_error};
use crate::split_binary::word;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

const LIMIT: usize = 256 << 20;
const ENTRY: usize = 280;

fn decode(d: &[u8], size: usize, method: usize, label: &str) -> Result<Vec<u8>> {
    ensure!(size <= LIMIT, "{label}: decoded size exceeds {LIMIT} bytes");
    let out = match method {
        0 => d.to_vec(),
        1 => {
            let mut out = Vec::new();
            let used = inflate(d, &mut out, size + 1)
                .map_err(|e| anyhow::anyhow!("{label}: damaged zlib stream: {}", zlib_error(&e)))?;
            ensure!(
                used == Some(d.len()),
                "{label}: incomplete or oversized zlib stream"
            );
            out
        }
        2 => lz4(d, size, &format!("{label}: "))?,
        _ => bail!("{label}: unsupported compression {method}"),
    };
    ensure!(
        out.len() == size,
        "{label}: decoded size {} differs from {size}",
        out.len()
    );
    Ok(out)
}

// Inspect just the footer. The worker resolves part paths through its RomFS
// mount, then supplies their lengths together with the compressed table.
fn footer(d: &[u8], size: usize, path: &str) -> Result<Value> {
    if d.len() < 8 || !d.ends_with(b"LSPK") {
        return Ok(Value::Null);
    }
    let header = word(d, d.len() - 8);
    ensure!(
        header == 40 && d.len() == 40 && size >= header,
        "{path}: invalid LSPK header size {header}"
    );
    let version = word(d, 0);
    ensure!(version == 13, "{path}: unsupported LSPK version {version}");
    let parts = u16::from_le_bytes([d[12], d[13]]);
    ensure!(
        parts > 0 && d[14] & 4 == 0,
        "{path}: invalid part count or unsupported solid LSPK"
    );
    let (offset, stored) = (word(d, 4), word(d, 8));
    range(
        offset,
        stored,
        size - header,
        &format!("{path}: LSPK file table"),
    )?;
    ensure!(
        (4..=LIMIT).contains(&stored),
        "{path}: invalid LSPK table size {stored}"
    );
    Ok(json!([offset, stored, parts]))
}

fn table(d: &[u8], fields: &Value, path: &str) -> Result<Value> {
    let lengths = fields["lengths"]
        .as_array()
        .context("Missing LSPK part lengths")?;
    ensure!(d.len() >= 4, "{path}: truncated LSPK file table");
    let count = word(d, 0);
    ensure!(
        count <= LIMIT / ENTRY,
        "{path}: LSPK file count {count} is too large"
    );
    let table = decode(
        &d[4..],
        count * ENTRY,
        2,
        &format!("{path}: LSPK file table"),
    )?;
    let mut out = Vec::new();
    for (i, row) in table.as_chunks::<ENTRY>().0.iter().enumerate() {
        let end = memchr::memchr(0, &row[..256])
            .filter(|n| *n > 0)
            .with_context(|| format!("{path}: LSPK member {i} has an invalid name"))?;
        let name = std::str::from_utf8(&row[..end])?;
        let (at, n, part) = (word(row, 256), word(row, 260), word(row, 268));
        let method = word(row, 272) & 15;
        let raw = if method == 0 { n } else { word(row, 264) };
        let end = lengths
            .get(part)
            .and_then(Value::as_u64)
            .with_context(|| format!("{path}/{name}: invalid LSPK part {part}"))?;
        range(at, n, end as usize, &format!("{path}/{name}"))?;
        if fields["shaders"] != true
            || name
                .as_bytes()
                .last_chunk::<5>()
                .is_some_and(|ext| ext.eq_ignore_ascii_case(b".bshd"))
        {
            out.push(json!([name, part, at, n, raw, method]));
        }
    }
    Ok(Value::Array(out))
}

fn sections(d: &[u8], label: &str) -> Result<(Value, Vec<u8>)> {
    let header = u32::from_be_bytes(
        *d.first_chunk()
            .with_context(|| format!("{label}: truncated BSHD length"))?,
    ) as usize;
    let body = decode(&d[4..], header & 0x7fff_ffff, header >> 31, label)?;
    ensure!(
        body.len() >= 6 && body.starts_with(b"\xff\xff\xff\xff\x01"),
        "{label}: unsupported BSHD header"
    );
    let n = body[5] as usize;
    let start = 6 + 9 * n;
    ensure!(
        n != 0 && start <= body.len(),
        "{label}: truncated BSHD stage table"
    );
    let mut rows = Vec::with_capacity(n);
    for (i, row) in body[6..start].as_chunks::<9>().0.iter().enumerate() {
        let (offset, size) = (word(row, 1), word(row, 5));
        ensure!(
            offset >= start && size > 0,
            "{label}: invalid BSHD stage {i} range"
        );
        range(
            offset,
            size,
            body.len(),
            &format!("{label}: BSHD stage {i}"),
        )?;
        rows.push(json!([row[0], offset, offset + size]));
    }
    Ok((Value::Array(rows), body))
}

pub(super) fn run(op: &str, d: &[u8], fields: &Value, label: &str) -> Result<(Value, Vec<u8>)> {
    let value = match op {
        "footer" => footer(d, number(fields, "size")?, label)?,
        "table" => table(d, fields, label)?,
        "decode" => {
            return Ok((
                Value::Null,
                decode(d, number(fields, "size")?, number(fields, "method")?, label)?,
            ));
        }
        "bshd" => return sections(d, label),
        _ => bail!("Unknown LSPK reader"),
    };
    Ok((value, Vec::new()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_table_count_precedes_allocation() {
        assert!(
            table(&[255; 4], &json!({"lengths":[0]}), "pkg")
                .unwrap_err()
                .to_string()
                .contains("file count")
        );
        assert!(sections(&[0xff; 4], "stage").is_err());
    }
}
