//! CC4 v2 indices and bounded DFLT/RFPK shader members. DAT offsets are
//! little-endian, except the big-endian tables reached via the file pointer.
//! See nxnative issue 3595 and linterniGamer's ttgames_TSS.bms.
use super::{number, range};
use crate::split_aplib::{inflate_with, repeat};
use crate::split_binary::word;
use anyhow::{Context, Result, bail, ensure};
use flate2::Decompress;
use serde_json::{Value, json};
use std::collections::HashMap;

const MAX: usize = 64 << 20;

fn big(d: &[u8], at: usize) -> usize {
    u32::from_be_bytes(d[at..at + 4].try_into().unwrap()) as usize
}

fn long(d: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(d[at..at + 8].try_into().unwrap())
}

fn name_hash(name: &str, kind: i32) -> u64 {
    let (init, prime, mask) = if kind == -11 {
        (0x811c9dc5u64, 0x199933, u32::MAX as u64)
    } else {
        (0xcbf29ce484222325, 1099511628211, u64::MAX)
    };
    name.trim_start_matches(['/', '\\'])
        .replace('/', "\\")
        .to_uppercase()
        .bytes()
        .fold(init, |n, b| (n ^ u64::from(b)).wrapping_mul(prime))
        & mask
}

fn entries(d: &[u8], offset: usize, path: &str) -> Result<Value> {
    ensure!(
        d.len() >= 32 && d.len() <= MAX,
        "CC4 index: invalid length {}",
        d.len()
    );
    let (kind, version) = (big(d, 12) as i32, big(d, 16));
    ensure!(
        version == 2 && (-13..=-11).contains(&kind),
        "{path}: unsupported CC4 version {version}, layout {kind}"
    );
    ensure!(
        big(d, 0) + 4 == d.len(),
        "{path}: CC4 index length disagrees with its header"
    );
    let (count, names, strings) = (big(d, 20), big(d, 24), big(d, 28));
    let width = if kind == -11 { 4 } else { 8 };
    let names_at = 36 + strings;
    let files_at = names_at + 12 * names + 8;
    let hashes_at = files_at + 16 * count;
    range(32, strings, d.len(), "CC4 name strings")?;
    range(names_at, 12 * names + 8, d.len(), "CC4 name records")?;
    range(
        files_at,
        (16 + width) * count,
        d.len(),
        "CC4 files and hashes",
    )?;
    ensure!(
        big(d, files_at - 8) as i32 == kind && big(d, files_at - 4) == count,
        "{path}: CC4 file counts disagree"
    );

    // The file table need not be in name order. Duplicate hashes only
    // matter if a shader lookup actually consults that particular bucket.
    let mut hashes = HashMap::with_capacity(count);
    for i in 0..count {
        let at = hashes_at + i * width;
        let hash = if width == 4 {
            big(d, at) as u64
        } else {
            long(d, at)
        };
        hashes
            .entry(hash)
            .and_modify(|v| *v = None)
            .or_insert(Some(i));
    }
    let mut folders = HashMap::from([(0, String::new())]);
    let mut out = Vec::new();
    for i in 0..names {
        let at = names_at + i * 12;
        let off = big(d, at);
        if off == 0xffff_ffff {
            continue;
        }
        range(off, 1, strings, "CC4 name")?;
        let buf = &d[32 + off..32 + strings];
        let end =
            memchr::memchr(0, buf).with_context(|| format!("{path}: unterminated CC4 name"))?;
        let parent = u16::from_be_bytes([d[at + 4], d[at + 5]]) as usize;
        let mut full = folders
            .get(&parent)
            .with_context(|| format!("{path}: CC4 name {i} has an unknown parent {parent}"))?
            .clone();
        full.push_str(std::str::from_utf8(&buf[..end])?);
        ensure!(
            full.chars().count() <= 4096,
            "{path}: CC4 path exceeds 4096 characters"
        );
        if d[at + 10..at + 12] == [0, 0] && i + 1 < names {
            if i <= u16::MAX as usize {
                full.push('/');
                folders.insert(i, full);
            }
            continue;
        }
        if !full
            .as_bytes()
            .last_chunk::<12>()
            .is_some_and(|ext| ext.eq_ignore_ascii_case(b".nnx_shaders"))
        {
            continue;
        }
        let index = hashes
            .get(&name_hash(&full, kind))
            .with_context(|| format!("{path}/{full}: no matching CC4 file hash"))?
            .with_context(|| {
                format!("{path}/{full}: its CC4 file hash is shared by several files")
            })?;
        let row = files_at + 16 * index;
        let encoded = long(d, row);
        let pos = if kind == -13 {
            encoded & 0x00ff_ffff_ffff_ffff
        } else {
            encoded
        } as usize;
        let stored = big(d, row + 8);
        let raw = big(d, row + 12) & 0x7fff_ffff;
        range(pos, stored, offset, &format!("{path}/{full}"))?;
        ensure!(
            (1..=MAX).contains(&raw),
            "{path}/{full}: invalid shader member length {raw}"
        );
        ensure!(
            (1..=2 * MAX).contains(&stored),
            "{path}/{full}: invalid stored shader length {stored}"
        );
        out.push(json!([full, pos, stored, raw]));
    }
    Ok(Value::Array(out))
}

// A final dynamic Huffman block is tagged type 0 in DFLT, versus type 2
// in standard raw DEFLATE. Fixed Huffman needs no conversion.
fn dflt(data: &[u8], size: usize, name: &str, out: &mut Vec<u8>) -> Result<()> {
    let mut patched;
    let header = data.first().context("empty DFLT block")? & 7;
    let src = match header {
        1 => {
            patched = data.to_vec();
            patched[0] |= 4;
            &patched[..]
        }
        3 => data,
        _ => bail!("{name}: unsupported DFLT block header {header:#x}"),
    };
    let end = out.len().saturating_add(size);
    let used = inflate_with(Decompress::new(false), src, out, end.saturating_add(1))
        .map_err(|_| anyhow::anyhow!("{name}: invalid DFLT stream"))?;
    ensure!(
        used == Some(src.len()) && out.len() == end,
        "{name}: DFLT stream disagrees with its chunk length"
    );
    Ok(())
}

fn rfpk(mut d: &[u8], size: usize, name: &str, out: &mut Vec<u8>) -> Result<()> {
    let start = out.len();
    while let Some((&op, rest)) = d.split_first() {
        d = rest;
        let truncated = || format!("{name}: truncated RFPK command");
        let op = usize::from(op);
        let (literal, len, distance) = match op {
            0..=0x7f => {
                let (&lo, tail) = d.split_first().with_context(truncated)?;
                d = tail;
                (
                    (op >> 2) & 3,
                    (op >> 4) + 3,
                    ((op & 3) << 8) + usize::from(lo) + 1,
                )
            }
            0x80..=0xbf => {
                let (&[hi, lo], tail) = d.split_first_chunk().with_context(truncated)?;
                d = tail;
                (
                    usize::from(hi >> 6),
                    (op & 63) + 4,
                    usize::from(u16::from_be_bytes([hi & 63, lo])) + 1,
                )
            }
            0xc0..=0xdf => {
                let (&[hi, lo, extra], tail) = d.split_first_chunk().with_context(truncated)?;
                d = tail;
                (
                    (op >> 3) & 3,
                    ((op & 7) << 7) + usize::from(extra) + 5,
                    usize::from(u16::from_be_bytes([hi, lo])) + 1,
                )
            }
            0xe0..=0xfb => (4 * (op - 0xdf), 0, 0),
            _ => (op & 3, 0, 0),
        };
        ensure!(d.len() >= literal, "{name}: truncated RFPK literals");
        ensure!(
            out.len() - start + literal + len <= size,
            "{name}: RFPK output exceeds chunk length"
        );
        out.extend_from_slice(&d[..literal]);
        d = &d[literal..];
        if len != 0 {
            // Matches cannot reach earlier chunks of the same member.
            ensure!(
                distance <= out.len() - start,
                "{name}: invalid RFPK backreference"
            );
            repeat(out, distance, len);
        }
    }
    ensure!(
        out.len() - start == size,
        "{name}: RFPK output disagrees with chunk length"
    );
    Ok(())
}

fn member(d: &[u8], stored: usize, size: usize, name: &str) -> Result<(Value, Vec<u8>)> {
    let codec = match d.get(..4) {
        Some(b"RFPK") => "RFPK",
        Some(b"DFLT") => "DFLT",
        Some(b"OODL") => "OODL",
        _ => bail!("{name}: unrecognized TT Games member"),
    };
    let (mut pos, mut decoded) = (0, 0);
    let mut out = Vec::new();
    let mut calls = Vec::new();
    while pos < stored {
        ensure!(
            stored - pos >= 12 && d.len() - pos >= 12,
            "{name}: truncated {codec} header"
        );
        let packed = word(d, pos + 4);
        let raw = word(d, pos + 8);
        ensure!(
            &d[pos..pos + 4] == codec.as_bytes()
                && packed != 0
                && raw != 0
                && packed <= (stored - pos - 12).min(MAX)
                && raw <= size - decoded,
            "{name}: invalid {codec} chunk header"
        );
        pos += 12;
        let data = d
            .get(pos..pos + packed)
            .with_context(|| format!("{name}: truncated {codec} chunk"))?;
        match codec {
            // Only OODL needs a callback, and only after validation. Return
            // offsets into the original buffer instead of copying the chunks.
            "OODL" => calls.push(json!([pos, packed, raw])),
            _ if packed == raw => out.extend_from_slice(data),
            "DFLT" => dflt(data, raw, name, &mut out)?,
            _ => rfpk(data, raw, name, &mut out)?,
        }
        pos += packed;
        decoded += raw;
    }
    ensure!(
        decoded == size,
        "{name}: {codec} decoded length disagrees with the index"
    );
    Ok((Value::Array(calls), out))
}

pub(super) fn run(op: &str, d: &[u8], fields: &Value, label: &str) -> Result<(Value, Vec<u8>)> {
    let mut out = Vec::new();
    let info = match op {
        "index" => entries(d, number(fields, "offset")?, label)?,
        "hash" => json!(name_hash(
            label,
            fields["layout"].as_i64().unwrap_or(-13) as i32
        )),
        "read" => return member(d, number(fields, "stored")?, number(fields, "size")?, label),
        "rfpk" | "dflt" => {
            let decode = if op == "rfpk" { rfpk } else { dflt };
            decode(d, number(fields, "size")?, label, &mut out)?;
            Value::Null
        }
        _ => bail!("Unknown CC4 reader"),
    };
    Ok((info, out))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lookup_folds_names() {
        assert_eq!(name_hash("/Shaders/sample.nnx_shaders", -11), 0x3105ba42);
        assert_eq!(name_hash("x/a", -12), name_hash("X\\A", -13));
    }
    #[test]
    fn chunk_local_overlap() {
        let mut out = vec![9; 4];
        assert!(rfpk(&[0, 0], 3, "x", &mut out).is_err());
        rfpk(&[4, 0, 7], 4, "x", &mut out).unwrap();
        assert_eq!(out, [9, 9, 9, 9, 7, 7, 7, 7]);
    }
}
