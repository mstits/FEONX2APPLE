//! Shader archives with separately compressed members. Keep the RomFS mapping
//! in the caller and return ranges for the shared codec and GLSLC callbacks.
//! Adapted from nxnative's shader_split.py (MIT).
use crate::split_binary::{CTL, GFX, Sections, check_rt, pointer, span, stage, word};
use anyhow::{Context, Result, bail, ensure};
use memchr::{memchr, memmem};
use serde_json::{Value, json};

fn bundle(d: &[u8], label: &str, rows: &mut Vec<Value>) -> Result<()> {
    let head = format!("{label}: bnd2 header");
    span(d, 4, 20, &head)?;
    let (version, count, table) = (word(d, 4), word(d, 16), word(d, 20));
    let (blocks, stride) = match version {
        2 => (3, 64),
        3 => (4, 80),
        _ => (0, 0),
    };
    let end = table + count * stride;
    ensure!(
        blocks > 0 && table >= 48 && end <= d.len(),
        "{label}: bnd2 version {version} with {count} entries at {table:#x} is not a layout this reader knows"
    );
    let compressed = word(d, 24 + 4 * blocks) & 1 != 0;
    for entry in d[table..end].chunks_exact(stride) {
        let id = pointer(entry, 0) as u64;
        let kind = word(entry, 20 + 12 * blocks);
        for block in 0..blocks {
            let at = 16 + block * 4;
            let raw = word(entry, at) & 0x0fff_ffff;
            let stored = word(entry, at + 4 * blocks) & 0x0fff_ffff;
            let here = format!("{label}: bnd2 resource {id:016x} block {block}");
            if stored == 0 {
                ensure!(raw == 0, "{here}: declares {raw} bytes and has none stored");
                continue;
            }
            let start = word(d, 24 + 4 * block) + word(entry, at + 8 * blocks);
            ensure!(
                start >= end,
                "{here}: its data at {start:#x} starts inside the resource table"
            );
            span(d, start as u128, stored, &here)?;
            ensure!(
                compressed || raw == stored,
                "{here}: stored size differs from declared size {raw}"
            );
            rows.push(json!([
                id,
                kind,
                block,
                start,
                start + stored,
                raw,
                compressed,
                here
            ]));
        }
    }
    Ok(())
}

// SHARC v11 stores its properties, side records and names after the
// compressed payloads. Check those spans before asking the codec to run.
fn sharc(d: &[u8], label: &str, rows: &mut Vec<Value>) -> Result<()> {
    ensure!(d.len() >= 44, "{label}: truncated SHARC header");
    let (version, head) = (word(d, 4), word(d, 16));
    ensure!(
        version == 11 && head >= 44,
        "{label}: SHARC version {version}, header size {head:#x}: layout this reader does not know"
    );
    let table = head + word(d, 20) * 24;
    let end = table + word(d, 24) * 32;
    let mut pos = end + word(d, 28) * 20;
    ensure!(
        pos <= d.len(),
        "{label}: SHARC entry tables end at {pos:#x}, past the file size {:#x}",
        d.len()
    );
    for (i, meta) in d[head..table].as_chunks::<24>().0.iter().enumerate() {
        let count = u16::from_le_bytes([meta[4], meta[5]]);
        pos += word(meta, 0) + 5 * count as usize;
        ensure!(
            pos <= d.len(),
            "{label}: SHARC metadata {i} runs past the file"
        );
    }
    for (i, entry) in d[table..end].as_chunks::<32>().0.iter().enumerate() {
        let here = format!("{label}#{i}");
        let size = word(entry, 0);
        let start = span(
            d,
            pos as u128,
            size,
            &format!("{here}: SHARC compressed member"),
        )?;
        ensure!(size > 5, "{here}: short SHARC LZMA member");
        pos += size + 5 * word(entry, 4) + 16 * word(entry, 8);
        ensure!(
            pos <= d.len(),
            "{here}: SHARC property or side records run past the file"
        );
        for _ in 0..word(entry, 28) {
            span(d, pos as u128, 2, &format!("{here}: SHARC name header"))?;
            pos += 2 + d[pos + 1] as usize;
            ensure!(pos <= d.len(), "{here}: SHARC name runs past the file");
        }
        let props = d[start];
        let dict = word(d, start + 1).min(10_000_000);
        rows.push(json!([
            here,
            start + 5,
            start + size,
            dict,
            props % 9,
            props / 9 % 5,
            props / 45
        ]));
    }
    Ok(())
}

fn pak_header(head: &[u8]) -> Option<(usize, usize)> {
    if head.len() != 12 || !head.starts_with(b"PAK") || head[3] > 1 || (word(head, 8) as i32) < 0 {
        return None;
    }
    let size = word(head, 4);
    (13..=1 << 28)
        .contains(&size)
        .then(|| (size - 12, 64 * head[3] as usize))
}

// A PAK directory stores its children inline. Restore the parent path length
// when the last child is consumed, without recursing on untrusted nesting.
fn pak(data: &[u8], mut at: usize) -> Option<Vec<Value>> {
    let mut result = Vec::new();
    let mut pending = vec![(1i32, 0usize)];
    let mut path = String::new();
    while let Some((left, len)) = pending.last_mut() {
        path.truncate(*len);
        if *left <= 0 {
            pending.pop();
            continue;
        }
        *left -= 1;
        let n = *data.get(at)? as usize;
        let name = std::str::from_utf8(data.get(at + 1..at + 1 + n)?).ok()?;
        let flags = *data.get(at + 1 + n)?;
        at += n + 2;
        if !name.is_empty() {
            path.push('/');
            path.push_str(name);
        }
        let rest = data.get(at..)?;
        if flags & 1 != 0 {
            let count = i32::from_le_bytes(*rest.first_chunk()?);
            pending.push((count, path.len()));
            at += 4;
            continue;
        }
        let offset = if flags & 2 != 0 {
            at += 8;
            let number = f64::from_le_bytes(*rest.first_chunk()?);
            if !number.is_finite() {
                return None;
            }
            number
        } else {
            at += 4;
            i32::from_le_bytes(*rest.first_chunk()?) as f64
        };
        let entry = data.get(at..at + 8)?;
        result.push(json!([path, offset, word(entry, 0) as i32]));
        at += 8;
    }
    (data.get(at..at + 4)? == b"DATA").then_some(result)
}

fn comments(d: &[u8], label: &str, rows: &mut Vec<Value>) {
    for at in memmem::find_iter(d, b"//BIN=") {
        let start = at + 6;
        let mut end = start;
        while d
            .get(end)
            .is_some_and(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'+' | b'/'))
        {
            end += 1;
        }
        if end == start {
            continue;
        }
        for _ in 0..2 {
            if d.get(end) == Some(&b'=') {
                end += 1;
            }
        }
        if d.get(end) == Some(&b'#') {
            rows.push(json!([format!("{label}@{at:#x}"), start, end]));
        }
    }
}

fn hvp(d: &[u8], label: &str, rows: &mut Vec<Value>) -> Result<()> {
    span(d, 0, 20, label)?;
    let table = 20 + word(d, 16);
    let end = table + word(d, 8) * 28;
    ensure!(end <= d.len(), "{label}: HVP index runs past the archive");
    let names = &d[20..table];
    for entry in d[table..end].as_chunks::<28>().0 {
        let flags = word(entry, 4);
        if flags == 4 {
            continue;
        }
        let at = word(entry, 16);
        let tail = names.get(at..).unwrap_or_default();
        let len =
            memchr(0, tail).with_context(|| format!("{label}: invalid HVP name offset {at:#x}"))?;
        let raw = &tail[..len];
        if !raw.ends_with(b".zfx") {
            continue;
        }
        let name = std::str::from_utf8(raw)?;
        let (offset, stored, size) = (word(entry, 20), word(entry, 24), word(entry, 12));
        let here = format!("{label}#HVP@{offset:#x}/{name}");
        ensure!(
            offset >= end
                && stored != 0
                && offset + stored <= d.len()
                && (1..1 << 28).contains(&size),
            "{here}: invalid HVP effect size or location"
        );
        rows.push(json!([here, offset, offset + stored, size, flags]));
    }
    Ok(())
}

fn effect(d: &[u8], label: &str, fields: &Value, rows: &mut Vec<Value>) -> Result<()> {
    ensure!(
        fields["flags"].as_u64().is_some_and(|x| x <= 1)
            && fields["size"].as_u64() == Some(d.len() as u64)
            && d.get(4..8) == Some(b"SERZ"),
        "{label}: invalid HVP effect encoding"
    );
    for c in memmem::find_iter(d, CTL) {
        if c + 0x760 > d.len() {
            break;
        }
        let nk = word(d, c + 0x704);
        let Some(k) = c.checked_sub(nk) else {
            continue;
        };
        if k < 8 || !d[k..].starts_with(GFX) {
            continue;
        }
        let nc = word(d, c + 0x20);
        ensure!(
            word(d, k - 8) == nk && word(d, k - 4) == nc && (0x760..=d.len() - c).contains(&nc),
            "{label}: invalid NVN stage lengths at {k:#x}"
        );
        let ctl = &d[c..c + nc];
        let st =
            stage(ctl, &d[k..c], true).with_context(|| format!("{label}: unknown NVN stage"))?;
        if st == "rt" {
            check_rt(ctl, nk, label)?;
        }
        let parts = Sections {
            ctl: c,
            nc,
            code: k,
            nk,
        };
        parts.check(d, st, label)?;
        rows.push(parts.row(format!("{label}@{k:#x}"), st));
    }
    Ok(())
}

const VARIANT: &[u8] = b"GRSC\x02\0\0\0NVNC\x02\0\0\0";

// The intermediate representation and a GLSLC result use the same record
// layout. Skip frame magic inside a previously accepted specialization.
fn cache(d: &[u8], label: &str, rows: &mut Vec<Value>) -> Result<()> {
    ensure!(
        d.starts_with(b"GDSC\x04\0\0\0"),
        "{label}: expected a GDSC v4 shader cache"
    );
    span(d, 8, 4, label)?;
    let mut at = 12;
    for variant in 0..word(d, 8) {
        span(d, at as u128, 4, label)?;
        let size = word(d, at);
        let start = span(d, (at + 4) as u128, size, label)?;
        at = start + size;
        if size == 0 {
            continue;
        }
        let body = &d[start..at];
        ensure!(
            body.starts_with(VARIANT),
            "{label}: variant {variant} has an unsupported shader binary"
        );
        let mut end = VARIANT.len();
        for offset in memmem::find_iter(body, b"\x28\xb5\x2f\xfd") {
            if offset & 3 != 0 || offset < end + 16 {
                continue;
            }
            let (key, stored, codec, raw) = (
                word(body, offset - 16),
                word(body, offset - 12),
                word(body, offset - 8),
                word(body, offset - 4),
            );
            if codec != 1
                || !(1..=body.len() - offset).contains(&stored)
                || !(1..=16 << 20).contains(&raw)
            {
                continue;
            }
            end = offset + stored;
            let here = format!("{label}#GLSLC@{variant}.{key:08x}#var");
            rows.push(json!([here, start + offset, start + end, raw]));
        }
    }
    ensure!(
        at == d.len(),
        "{label}: unexpected data after the last shader variant"
    );
    Ok(())
}

fn pck(d: &[u8], label: &str, rows: &mut Vec<Value>) -> Result<()> {
    span(d, 20, 20, label)?;
    let (flags, base, index) = (word(d, 20), pointer(d, 24), pointer(d, 32));
    ensure!(
        flags == 2,
        "{label}: unsupported Godot PCK v3 flags {flags:#x}"
    );
    ensure!(
        base >= 40 && base <= index && index + 4 <= d.len() as u128,
        "{label}: invalid Godot PCK index or data offset"
    );
    let mut tail = &d[index as usize..];
    let count = word(tail, 0);
    tail = &tail[4..];
    ensure!(
        count <= tail.len() / 40,
        "{label}: Godot PCK directory count exceeds file bounds"
    );
    for _ in 0..count {
        span(tail, 0, 4, label)?;
        let n = word(tail, 0);
        tail = &tail[4..];
        ensure!(
            n > 0 && n + 36 <= tail.len(),
            "{label}: invalid Godot PCK path length"
        );
        let raw = &tail[..n];
        let raw = &raw[..raw.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1)];
        let name = raw.strip_prefix(b"res://").unwrap_or(raw);
        let (off, size, extra) = (pointer(tail, n), pointer(tail, n + 8), word(tail, n + 32));
        tail = &tail[n + 36..];
        if name.starts_with(b".godot/shader_cache/") && name.ends_with(b".nvn.cache") {
            ensure!(
                extra == 0 && size > 0 && base + off + size <= index,
                "{label}: invalid Godot PCK shader cache member {}",
                crate::split_rdhs::magic_repr(raw)
            );
            rows.push(json!([
                std::str::from_utf8(name)?,
                (base + off) as usize,
                (base + off + size) as usize
            ]));
        }
    }
    Ok(())
}

pub(crate) fn run(data: &[u8], fields: &Value) -> Result<(Value, Vec<u8>)> {
    let label = fields["label"].as_str().context("Missing archive label")?;
    let mut rows = Vec::new();
    let status = match fields["mode"].as_str() {
        Some("bundle") => bundle(data, label, &mut rows),
        Some("sharc") => sharc(data, label, &mut rows),
        Some("head") => return Ok((json!(pak_header(data)), Vec::new())),
        Some("pak") => {
            let start = fields["start"].as_u64().context("Missing PAK version")? as usize;
            return Ok((
                pak(data, start).map_or(Value::Null, Value::Array),
                Vec::new(),
            ));
        }
        Some("comments") => {
            comments(data, label, &mut rows);
            Ok(())
        }
        Some("hvp") => hvp(data, label, &mut rows),
        Some("effect") => effect(data, label, fields, &mut rows),
        Some("cache") => cache(data, label, &mut rows),
        Some("pck") => {
            pck(data, label, &mut rows)?;
            Ok(())
        }
        _ => bail!("Unknown shader archive reader"),
    };
    let error = status.err().map(|e| format!("{e:#}"));
    Ok((
        Value::Array(vec![Value::Array(rows), json!(error)]),
        Vec::new(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep_pak_directories_do_not_consume_the_native_stack() {
        let mut nodes = Vec::new();
        for _ in 0..224 {
            nodes.extend([1, b'd', 1, 1, 0, 0, 0]);
        }
        let mut root = nodes.clone();
        root.extend([1, b'x', 0]);
        root.extend([0; 12]);
        root.extend(b"DATA");
        let files = pak(&root, 0).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0][0], format!("{}/x", "/d".repeat(224)));
        for length in 0..nodes.len() {
            assert!(pak(&root[..length], 0).is_none());
        }
    }

    #[test]
    fn huge_counts_fail_before_any_directory_allocation() {
        let mut d = vec![0xff; 48];
        let mut rows = Vec::new();
        assert!(hvp(&d, "hvp", &mut rows).is_err());
        d[20..24].copy_from_slice(&2u32.to_le_bytes());
        d[24..32].copy_from_slice(&40u64.to_le_bytes());
        d[32..40].copy_from_slice(&40u64.to_le_bytes());
        assert!(pck(&d, "pck", &mut rows).is_err());
        d[..8].copy_from_slice(b"GDSC\x04\0\0\0");
        assert!(cache(&d, "cache", &mut rows).is_err());
        assert!(rows.is_empty());
    }

    #[test]
    fn only_whole_base64_comments_are_selected() {
        let src = b"//BIN=# //BIN=bad===# //BIN=x#//BIN=x+=#//BIN=foo==#";
        let mut rows = Vec::new();
        comments(src, "cache", &mut rows);
        let found: Vec<_> = rows
            .iter()
            .map(|r| &src[r[1].as_u64().unwrap() as usize..r[2].as_u64().unwrap() as usize])
            .collect();
        assert_eq!(found, [&b"x"[..], b"x+=", b"foo=="]);
    }
}
