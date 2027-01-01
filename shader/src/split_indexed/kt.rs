//! Koei Tecmo RDB shards and Team Ninja LNK/databin shader indices.
//! Adapted from nxnative's shader_split.py (MIT).
use super::{lz4, number};
use crate::split_aplib::{inflate, zlib_error};
use crate::split_binary::{pointer, span, word};
use anyhow::{Context, Result, bail, ensure};
use memchr::memmem;
use serde_json::{Value, json};
use std::collections::HashSet;

const IDRK: &[u8] = b"IDRK0000";
const TDPACK: &[u8] = b"tdpack\0\0";

fn header(d: &[u8], at: usize) -> Option<(usize, usize)> {
    let tail = d.get(at..)?;
    if tail.len() < 48 || !tail.starts_with(IDRK) {
        return None;
    }
    let size = pointer(tail, 8) as usize;
    let stored = pointer(tail, 16) as usize;
    (size >= 48 && size <= tail.len() && stored <= size).then(|| (at + size - stored, at + size))
}

// A signature inside a payload does not suffice for parallel shard cuts.
// Require the next header after the entry or its 16-byte / 64 KiB padding.
fn boundary(d: &[u8], start: usize) -> Option<usize> {
    memmem::find_iter(d.get(start..)?, IDRK)
        .map(|p| start + p)
        .find(|&p| {
            let Some((_, end)) = header(d, p) else {
                return false;
            };
            end == d.len()
                || [end, end.next_multiple_of(16), end.next_multiple_of(65536)]
                    .into_iter()
                    .any(|n| header(d, n).is_some())
        })
}

fn shards(d: &[u8], parts: usize) -> Result<Value> {
    ensure!(parts > 0, "invalid IDRK shard count");
    let step = (d.len() / parts).max(128 << 20);
    let mut start = 0;
    let mut rows = Vec::new();
    while let Some(next) = boundary(d, start + step) {
        rows.push(json!([start, next]));
        start = next;
    }
    if start != 0 {
        rows.push(json!([start, d.len()]));
    }
    Ok(Value::Array(rows))
}

fn decompress(data: &[u8], out: &mut Vec<u8>, limit: usize) -> Result<Option<usize>> {
    inflate(data, out, limit).map_err(|e| anyhow::anyhow!("zlib: {}", zlib_error(&e)))
}

fn payload(
    d: &[u8],
    mut at: usize,
    end: usize,
    flags: usize,
    head: Option<usize>,
) -> Result<Vec<u8>> {
    ensure!(at <= end && end <= d.len(), "invalid IDRK payload range");
    if flags & 0x500000 == 0 {
        return Ok(d[at..at + head.unwrap_or(end - at).min(end - at)].to_vec());
    }
    let mut out = Vec::new();
    while at + 4 <= end {
        let size = if flags & 0x400000 != 0 {
            let n = u16::from_le_bytes([d[at], d[at + 1]]) as usize;
            at += 10;
            n
        } else {
            let n = word(d, at);
            at += 4;
            n
        };
        if size == 0 {
            break;
        }
        let data = &d[at.min(d.len())..(at + size).min(d.len())];
        if flags & 0x500000 == 0x500000 {
            let mut chunk = lz4(data, (255 * size).min(0x4000), "")?;
            if let Some(limit) = head {
                chunk.truncate(limit);
                return Ok(chunk);
            }
            out.extend_from_slice(&chunk);
        } else if let Some(limit) = head {
            decompress(&data[..data.len().min(1024)], &mut out, limit)?;
            return Ok(out);
        } else {
            ensure!(
                decompress(data, &mut out, usize::MAX)?.is_some(),
                "zlib: Error -5 while decompressing data: incomplete or truncated stream"
            );
        }
        at += size;
    }
    Ok(out)
}

fn entries(d: &[u8], fields: &Value) -> Result<Value> {
    let mut pos = number(fields, "start")?;
    let end = fields["end"]
        .as_u64()
        .map_or(d.len(), |n| d.len().min(n as usize));
    let filter = fields["shaders"] == true;
    let finder = memmem::Finder::new(IDRK);
    let mut rows = Vec::new();
    while pos.saturating_add(48) <= end {
        let Some(delta) = finder.find(&d[pos..end]) else {
            break;
        };
        let at = pos + delta;
        if at + 48 > end {
            break;
        }
        let Some((a, b)) = header(d, at) else {
            pos = at + 8;
            continue;
        };
        let flags = word(d, at + 44);
        if !filter
            || matches!(
                payload(d, a, b, flags, Some(4))?.as_slice(),
                b"_S2G" | b"_DOK"
            )
        {
            rows.push(json!([a, b, flags]));
        }
        pos = b;
    }
    Ok(Value::Array(rows))
}

fn lnk(d: &[u8], label: &str, rows: &mut Vec<Value>) -> Result<()> {
    ensure!(d.len() >= 32, "{label}: truncated lnk header");
    let count = pointer(d, 8);
    ensure!(
        pointer(d, 16) == d.len() as u128
            && pointer(d, 24) != 0
            && 32 + count * 32 <= d.len() as u128,
        "{label}: invalid lnk header"
    );
    let mut seen = HashSet::new();
    for (i, row) in d[32..32 + count as usize * 32]
        .as_chunks::<32>()
        .0
        .iter()
        .enumerate()
    {
        let (at, raw, stored, flags) = (
            pointer(row, 0),
            pointer(row, 8),
            pointer(row, 16),
            pointer(row, 24),
        );
        if raw == 0 {
            continue;
        }
        ensure!(
            stored != 0 && at + stored <= d.len() as u128 && flags <= 1,
            "{label}#{i}: invalid lnk member range or flags {flags}"
        );
        if !seen.insert((at, raw, stored, flags)) {
            continue;
        }
        let (at, raw, stored) = (at as usize, raw as usize, stored as usize);
        let probe;
        let magic = if flags == 0 {
            &d[at..at + stored.min(8)]
        } else {
            probe = crate::split_aplib::run(
                d,
                &json!({"codec":"lnk","offset":at,"stored":stored,"n":raw,"limit":8}),
            )
            .with_context(|| format!("{label}#{i}"))?
            .1;
            &probe[..]
        };
        if magic == TDPACK || magic == b"_S2G3000" {
            rows.push(json!([i, at, stored, raw, flags != 0]));
        }
    }
    Ok(())
}

fn databin(d: &[u8], label: &str, rows: &mut Vec<Value>) -> Result<()> {
    span(d, 16, 8, label)?;
    let (start, length) = (word(d, 16), word(d, 20));
    let end = start + length;
    ensure!(
        start == 32 && end <= d.len() && length >= 16,
        "{label}: invalid databin index range"
    );
    let (n, map) = (word(d, start), word(d, start + 4));
    ensure!(
        n != 0 && n == word(d, start + 8) && map == 16 + n * 4 && map <= length,
        "{label}: invalid databin record table"
    );
    let table = start + map;
    let shift = if n > 1 && word(d, start + 20) == word(d, start + 16) + 24 {
        8
    } else {
        0
    };
    let aligned = end.next_multiple_of(65536);
    let payload = if aligned <= d.len() && d[end..aligned].iter().all(|&b| b == 0) {
        aligned
    } else {
        end
    };
    let mut seen = HashSet::new();
    for i in 1..n {
        let r = word(d, start + 16 + i * 4);
        ensure!(
            r >= table && r + shift + 16 <= end,
            "{label}#{i}: invalid databin record offset"
        );
        // Wide external records point past a sentinel, compact ones may
        // instead point into a zero-terminated rom:/ path.
        if shift == 0 && r >= table + 40 && d[r - 40..r - 28] == [0xff; 12] {
            continue;
        }
        let (offset, raw, stored) = (
            pointer(d, r + shift),
            word(d, r + shift + 8),
            word(d, r + shift + 12),
        );
        if raw == 0 {
            continue;
        }
        let at = payload as u128 + offset;
        if stored == 0 || at + stored as u128 > d.len() as u128 {
            if shift != 0
                && let Some(p) = d
                    .get(table + 24..r + 5)
                    .and_then(|data| memmem::rfind(data, b"rom:/"))
            {
                let name = table + 24 + p;
                if d[name - 24..name - 16] == [0xff; 8]
                    && !d[name..r].contains(&0)
                    && d[r..end].contains(&0)
                {
                    continue;
                }
            }
            bail!("{label}#{i}: invalid databin member range");
        }
        let at = at as usize;
        if !seen.insert((at, raw, stored)) {
            continue;
        }
        let mut probe = Vec::new();
        let magic = if raw == stored {
            &d[at..at + stored.min(8)]
        } else {
            decompress(&d[at..at + stored.min(256)], &mut probe, 8)?;
            &probe[..]
        };
        if magic == TDPACK {
            rows.push(json!([i, at, stored, raw, raw != stored]));
        }
    }
    Ok(())
}

pub(super) fn run(op: &str, d: &[u8], f: &Value, label: &str) -> Result<(Value, Vec<u8>)> {
    let info = match op {
        "valid" => json!(
            f["start"]
                .as_u64()
                .is_some_and(|n| header(d, n as usize).is_some())
        ),
        "boundary" => json!(boundary(d, number(f, "start")?)),
        "shards" => shards(d, number(f, "parts")?)?,
        "entries" => entries(d, f)?,
        "payload" => {
            return Ok((
                Value::Null,
                payload(
                    d,
                    number(f, "start")?,
                    number(f, "end")?,
                    number(f, "flags")?,
                    f["head"].as_u64().filter(|&n| n != 0).map(|n| n as usize),
                )?,
            ));
        }
        "lnk" | "databin" => {
            let mut rows = Vec::new();
            let scan = if op == "lnk" { lnk } else { databin };
            // Publish any earlier shaders / errors in source order.
            let err = scan(d, label, &mut rows).err().map(|e| format!("{e:#}"));
            Value::Array(vec![Value::Array(rows), json!(err)])
        }
        "tdpack" => {
            let size = number(f, "size")?;
            let mut body = Vec::new();
            let used = decompress(d, &mut body, size.saturating_add(1))?;
            ensure!(
                used == Some(d.len()) && body.len() == size,
                "{label}: invalid tdpack inflated size"
            );
            return Ok((Value::Null, body));
        }
        _ => bail!("Unknown KTGL reader"),
    };
    Ok((info, Vec::new()))
}
