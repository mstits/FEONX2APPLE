//! BHD5 index buckets, DCX compression envelopes, BND3/4 member ranges
//! and CGSB shader descriptors. Adapted from nxnative shader_split.py (MIT).
use crate::split_binary::{Sections, check_rt, nvn2, pointer, span, stage, word};
use anyhow::{Context, Result, bail, ensure};
use memchr::{memchr, memmem};
use serde_json::{Value, json};

fn bhd5(data: &[u8], label: &str, parts: Option<u64>) -> Result<Value> {
    ensure!(
        data.starts_with(b"BHD5\xff"),
        "{label}: not a little-endian BHD5 index"
    );
    span(data, 16, 16, label)?;
    let n = word(data, 16);
    let first = span(data, pointer(data, 24), n * 16, label)?;
    let mut entries = Vec::new();
    for bucket in data[first..first + n * 16].as_chunks::<16>().0 {
        let count = word(bucket, 0);
        let start = span(data, pointer(bucket, 8), count * 16, label)?;
        for row in data[start..start + count * 16].as_chunks::<16>().0 {
            entries.push((word(row, 0), pointer(row, 8) as u64, word(row, 4)));
        }
    }
    let Some(parts) = parts else {
        return Ok(json!(entries));
    };
    ensure!(parts > 0, "{label}: zero BDT parts");
    // Stable file order for equal offsets, with approximately equal stored
    // bytes per job. The original table order remains visible to callers
    // which only requested the entries.
    entries.sort_by_key(|x| x.1);
    let total: u128 = entries.iter().map(|x| x.2 as u128).sum();
    let target = total as f64 / parts as f64;
    let (mut start, mut size) = (0, 0u128);
    let mut jobs = Vec::new();
    for (i, e) in entries.iter().enumerate() {
        size += e.2 as u128;
        if size as f64 >= target || i + 1 == entries.len() {
            jobs.push(json!(entries[start..=i]));
            start = i + 1;
            size = 0;
        }
    }
    Ok(Value::Array(jobs))
}

fn dcx(data: &[u8]) -> Result<(Value, Vec<u8>)> {
    if data.get(0x44..0x48) != Some(b"DCA\0") || !matches!(&data[0x28..0x2c], b"DFLT" | b"KRAK") {
        return Ok((Value::Null, Vec::new()));
    }
    let big = |at| u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize;
    let (n, stored) = (big(0x1c), big(0x20));
    if &data[0x28..0x2c] == b"KRAK" {
        // Return only the range for the existing external decoder.
        return Ok((json!([n, stored]), Vec::new()));
    }
    let payload = data.get(0x4c..).unwrap_or_default();
    let (bytes, actual) =
        crate::split_nlg::inflate(&payload[..stored.min(payload.len())], n, true)?;
    Ok((json!([n, null, actual]), bytes))
}

fn bnd4(d: &[u8], label: &str, rows: &mut Vec<Value>) -> Result<()> {
    span(d, 0, 0x32, label)?;
    let (count, header, stride) = (word(d, 12), pointer(d, 16), pointer(d, 32));
    let (unicode, format) = (d[0x30] != 0, d[0x31]);
    ensure!(
        matches!(format, 0x54 | 0x74) && stride == 36,
        "{label}: BND4 format {format:#x}, entry size {stride:#x}: only formats 0x54 / 0x74 with 0x24-byte entries are known"
    );
    ensure!(
        header + stride * count as u128 <= d.len() as u128,
        "{label}: BND4 entry table past end"
    );
    for i in 0..count {
        let entry = header as usize + 36 * i;
        let (stored, size) = (pointer(d, entry + 8), pointer(d, entry + 16));
        let (offset, name) = (word(d, entry + 24), word(d, entry + 32));
        ensure!(
            stored == size,
            "{label}: BND4 entry {i} is compressed ({stored:#x} of {size:#x} bytes)"
        );
        ensure!(
            offset as u128 + stored <= d.len() as u128,
            "{label}: BND4 entry {i} past end ({offset:#x}+{stored:#x} > {:#x})",
            d.len()
        );
        let text = d.get(name..).unwrap_or_default();
        let len = if unicode {
            text.as_chunks::<2>()
                .0
                .iter()
                .take_while(|x| **x != [0, 0])
                .count()
                * 2
        } else {
            memchr(0, text).unwrap_or(text.len())
        };
        rows.push(json!([name, name + len, unicode, offset, stored as usize]));
    }
    Ok(())
}

fn signed_hex(n: i32) -> String {
    format!("{}{:#x}", if n < 0 { "-" } else { "" }, n.unsigned_abs())
}

fn bnd3(d: &[u8], label: &str, rows: &mut Vec<Value>) -> Result<()> {
    span(d, 0, 20, label)?;
    ensure!(
        matches!(d[12], 0x5c | 0x7c) && d[13] == 0,
        "{label}: BND3 format {:#x}, big-endian {}: only formats 0x5c and 0x7c, little-endian, are known",
        d[12],
        d[13]
    );
    let total = word(d, 16) as i32;
    for i in 0..total {
        let at = span(d, 32 + 28 * i as u128, 28, label)?;
        let (stored, size) = (word(d, at + 4) as i32, word(d, at + 24) as i32);
        ensure!(
            stored == size,
            "{label}: BND3 entry {i} is compressed ({} of {} bytes)",
            signed_hex(stored),
            signed_hex(size)
        );
        let (off, name) = (pointer(d, at + 8) as u64, word(d, at + 20));
        let len = memchr(0, d.get(name..).unwrap_or_default()).context("subsection not found")?;
        rows.push(json!([name, name + len, false, off, stored]));
    }
    Ok(())
}

fn members(d: &[u8], label: &str, version4: bool) -> Value {
    // Members are yielded in order. A malformed later member must not
    // suppress a valid earlier one or its nested reader's diagnostic.
    let mut rows = Vec::new();
    let result = if version4 {
        bnd4(d, label, &mut rows)
    } else {
        bnd3(d, label, &mut rows)
    };
    let error = result.err().map(|e| format!("{e:#}"));
    Value::Array(vec![Value::Array(rows), json!(error)])
}

fn cgsb(data: &[u8], base: usize, label: &str, rows: &mut Vec<Value>) -> Result<()> {
    if data.len() < 0x68 || !data.starts_with(b"CGSB") {
        return Ok(());
    }
    let nvn = pointer(data, 16);
    ensure!(
        word(data, 4) == 0x00112233
            && nvn + 0x50 <= data.len() as u128
            && data[nvn as usize..].starts_with(b"NVN "),
        "{label}: unsupported CGSB header"
    );
    let block = nvn as usize;
    let (nc, nk) = (
        pointer(data, block + 40) as usize,
        pointer(data, block + 24) as usize,
    );
    let ctl = span(data, pointer(data, block + 32), nc, label)?;
    let code = span(data, pointer(data, block + 16), nk, label)?;
    let control = &data[ctl..ctl + nc];
    ensure!(nvn2(control), "{label}: CGSB control section is not NVN2");
    let st = stage(control, &data[code..code + nk], false)
        .with_context(|| format!("{label}: CGSB shader stage unknown"))?;
    if st == "rt" {
        check_rt(control, nk, label)?;
    }
    let mut parts = Sections { ctl, nc, code, nk };
    parts.check(data, st, label)?;
    parts.ctl += base;
    parts.code += base;
    rows.push(parts.row(label.to_owned(), st));
    Ok(())
}

fn embedded(data: &[u8], label: &str) -> Result<Value> {
    let mut rows = Vec::new();
    for p in memmem::find_iter(data, b"CGSB\x33\x22\x11\x00") {
        let d = &data[p..];
        if d.len() < 0x68 {
            break;
        }
        if pointer(d, 16) != 0x18 || &d[24..28] != b"NVN " {
            continue;
        }
        let end = (pointer(d, 40) + pointer(d, 48)).max(pointer(d, 56) + pointer(d, 64));
        if end <= d.len() as u128 {
            cgsb(
                &d[..end as usize],
                p,
                &format!("{label}#CGSB@{p:#x}"),
                &mut rows,
            )?;
        }
    }
    Ok(Value::Array(rows))
}

pub(crate) fn run(data: &[u8], fields: &Value) -> Result<(Value, Vec<u8>)> {
    let label = fields["label"].as_str().context("Missing BND label")?;
    let value = match fields["mode"].as_str() {
        Some("index") => bhd5(data, label, fields["parts"].as_u64())?,
        Some("dcx") => return dcx(data),
        Some("bnd3") => members(data, label, false),
        Some("bnd4") => members(data, label, true),
        Some("shader") => {
            let mut rows = Vec::new();
            cgsb(data, 0, label, &mut rows)?;
            Value::Array(rows)
        }
        Some("scan") => embedded(data, label)?,
        _ => bail!("Unknown BND reader"),
    };
    Ok((value, Vec::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_and_lengths_are_wide_before_slicing() {
        let mut data = [0; 0x68];
        data[..8].copy_from_slice(b"CGSB\x33\x22\x11\0");
        data[16] = 24;
        data[24..28].copy_from_slice(b"NVN ");
        data[40..72].fill(0xff);
        let mut rows = Vec::new();
        assert!(cgsb(&data, 0, "bad", &mut rows).is_err());
        assert_eq!(embedded(&data, "scan").unwrap(), json!([]));
        data[16..24].fill(0xff);
        assert!(cgsb(&data, 0, "bad", &mut rows).is_err());
        assert!(rows.is_empty());
    }

    #[test]
    fn only_members_before_first_invalid_entry_are_exposed() {
        let mut d = [0; 0x40 + 2 * 36];
        d[12] = 2;
        d[16] = 0x40;
        d[32] = 36;
        d[0x31] = 0x54;
        d[0x40 + 36 + 8..0x40 + 36 + 24].fill(0xff);
        let value = members(&d, "short", true);
        assert_eq!(value[0].as_array().unwrap().len(), 1);
        assert!(value[1].as_str().unwrap().contains("BND4 entry 1 past end"));
    }

    #[test]
    fn jobs_preserve_total_order_and_empty_members() {
        let mut d = Vec::from(b"BHD5\xff".as_slice());
        d.resize(48, 0);
        d[16] = 1;
        d[24] = 32;
        d[32] = 5;
        d[40] = 48;
        for i in 0..5u32 {
            d.extend(i.to_le_bytes());
            d.extend(0u32.to_le_bytes());
            d.extend((1u64 - u64::from(i % 2)).to_le_bytes());
        }
        let batches = bhd5(&d, "index", Some(2)).unwrap();
        assert_eq!(
            batches,
            json!([
                [[1, 0, 0]],
                [[3, 0, 0]],
                [[0, 1, 0]],
                [[2, 1, 0]],
                [[4, 1, 0]]
            ])
        );
    }
}
