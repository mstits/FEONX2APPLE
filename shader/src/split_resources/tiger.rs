//! Foundation Engine TAFS part references, CDRM chunks and shader libraries.
//! The worker brings in one archive part at a time. Preserve source order
//! when reporting malformed references, including across part boundaries.
use crate::split_aplib::{inflate, zlib_error};
use crate::split_binary::{CTL, word};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const LIMIT: usize = 16 << 20;

fn locations(d: &[u8], label: &str, f: &Value, rows: &mut Vec<Value>) -> Result<()> {
    let sizes: Vec<usize> = serde_json::from_value(f["sizes"].clone())?;
    let within = |part: usize, at: usize, size: usize| {
        sizes.get(part).is_some_and(|&length| at + size <= length)
    };
    if f["ranges"].is_null() {
        // Read a bounded batch from the primary table. Packed locations
        // use the low four bits for the part, the next seven for archive ID.
        ensure!(d.len().is_multiple_of(16), "{label}: truncated Tiger table");
        for row in d.as_chunks::<16>().0 {
            let (size, packed) = (word(row, 8), word(row, 12));
            if size < 32 || packed & 0x7f0 != 0 {
                continue;
            }
            let (part, at) = (packed & 15, packed & !0x7ff);
            ensure!(
                within(part, at, size),
                "{label}: Tiger file entry at part {part} offset {at:#x} exceeds its part"
            );
            rows.push(json!([part, at, size]));
        }
        return Ok(());
    }
    let ranges: Vec<(usize, usize, usize)> = serde_json::from_value(f["ranges"].clone())?;
    for (_, at, size) in ranges {
        let collection = d
            .get(at..)
            .and_then(|r| r.get(..size))
            .with_context(|| format!("{label}: truncated Tiger collection"))?;
        if collection.len() < 32 || word(collection, 0) != 22 {
            continue;
        }
        // A resource can start with version 22 by coincidence. Confirm all
        // dependencies and both counted tables before following references.
        let n = word(collection, 24);
        let start = 32 + 20 * n + word(collection, 4) + word(collection, 8);
        if start + 16 * n != size {
            continue;
        }
        for row in collection[start..].as_chunks::<16>().0 {
            let key = word(row, 0);
            if key >> 24 != 9 {
                continue;
            }
            let (location, stored) = (word(row, 4), word(row, 8));
            let (part, offset) = (location & 15, location & !0x7ff);
            ensure!(
                location & 0x7f0 == 0
                    && (1..=LIMIT).contains(&stored)
                    && within(part, offset, stored),
                "{label}: invalid Tiger shader library {:#x} at {location:#x} ({stored:#x} bytes)",
                key & 0xffffff
            );
            rows.push(json!([part, offset, stored]));
        }
    }
    Ok(())
}

fn cdrm(d: &[u8], label: &str) -> Result<Vec<u8>> {
    ensure!(
        d.len() >= 16 && d.starts_with(b"CDRM\0\0\0\0"),
        "{label}: invalid CDRM header"
    );
    let count = word(d, 8);
    let end = 16 + 8 * count;
    ensure!(
        count != 0 && end <= d.len(),
        "{label}: invalid CDRM block table"
    );
    let mut at = end.next_multiple_of(16);
    let mut out = Vec::new();
    for (i, row) in d[16..end].as_chunks::<8>().0.iter().enumerate() {
        let (attr, stored) = (word(row, 0), word(row, 4));
        let (size, kind) = (attr >> 8, attr & 255);
        let before = out.len();
        ensure!(
            stored != 0 && at + stored <= d.len() && size != 0 && before + size <= LIMIT,
            "{label}: invalid CDRM block {i} range or size"
        );
        let block = &d[at..at + stored];
        match kind {
            1 => ensure!(
                stored == size,
                "{label}: CDRM block {i} decodes to {stored} bytes, expected {size}"
            ),
            2 => {
                let used = inflate(block, &mut out, before + size + 1).map_err(|e| {
                    anyhow::anyhow!("{label}: invalid CDRM zlib block {i}: {}", zlib_error(&e))
                })?;
                ensure!(
                    used == Some(stored),
                    "{label}: incomplete or overlong CDRM zlib block {i}"
                );
                let n = out.len() - before;
                ensure!(
                    n == size,
                    "{label}: CDRM block {i} decodes to {n} bytes, expected {size}"
                );
            }
            _ => bail!("{label}: unknown CDRM compression {kind} in block {i}"),
        }
        if kind == 1 {
            out.extend_from_slice(block);
        }
        at = (at + stored).next_multiple_of(16);
    }
    Ok(out)
}

fn sections(d: &[u8], label: &str, rows: &mut Vec<Value>) -> Result<()> {
    ensure!(
        d.len() >= 12,
        "{label}: truncated Tiger shader library header"
    );
    let (version, len) = (word(d, 0), word(d, 4));
    let end = 12 + len;
    ensure!(
        matches!(version, 1 | 2)
            && word(d, 8) + 4 == d.len()
            && len != 0
            && end <= d.len()
            && len.is_multiple_of(if version == 1 { 4 } else { 16 }),
        "{label}: invalid Tiger shader library layout (version {version})"
    );
    // Offsets start at the version word's end. Version 2 has four slots
    // per variant and an absent slot is encoded as 0xffffffff.
    let offsets = d[12..end]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|s| word(s, 0))
        .filter(|&off| off != 0xffff_ffff)
        .map(|off| off + 4)
        .collect::<BTreeSet<_>>();
    let mut it = offsets.into_iter().peekable();
    while let Some(at) = it.next() {
        let limit = it.peek().copied().unwrap_or(d.len());
        ensure!(
            at >= end && at + 24 <= limit && limit <= d.len(),
            "{label}+{at:#x}: Tiger shader record outside its data range"
        );
        let tail = at + word(d, at + 4);
        let (code, ctl) = (word(d, at + 16) >> 16, word(d, at + 20) & 65535);
        ensure!(
            word(d, at) == 0xbaadf00d
                && tail <= limit
                && tail >= at + 24 + code + ctl
                && code > 0
                && ctl >= 0x760
                && d[tail - ctl..tail].starts_with(CTL),
            "{label}+{at:#x}: invalid Tiger shader record"
        );
        rows.push(json!([at, tail - ctl - code, tail - ctl, tail]));
    }
    Ok(())
}

pub(super) fn run(op: &str, d: &[u8], label: &str, f: &Value) -> Result<(Value, Vec<u8>)> {
    let mut rows = Vec::new();
    let mut body = Vec::new();
    let status = match op {
        "locations" => locations(d, label, f, &mut rows),
        "cdrm" => {
            body = cdrm(d, label)?;
            Ok(())
        }
        "sections" => sections(d, label, &mut rows),
        "library" => {
            body = cdrm(d, label)?;
            sections(&body, label, &mut rows)
        }
        _ => bail!("Unknown Tiger resource operation"),
    };
    let error = status.err().map(|e| e.to_string());
    Ok((Value::Array(vec![Value::Array(rows), json!(error)]), body))
}
