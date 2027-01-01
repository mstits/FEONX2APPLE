//! RDHS and FZLC caches, chunked shadercache.nx streams and FXP groups.
//! Rows refer to the original buffer unless the reader returns inflated data.
//! This keeps mapped static caches and uncompressed packs out of the FFI result.
use crate::split_binary::{CTL, GFX, Sections, nvn2, pointer, span, sph, stage, word};
use anyhow::{Context, Result, bail, ensure};
use flate2::{Decompress, FlushDecompress, Status};
use memchr::memmem;
use ruzstd::decoding::{FrameDecoder, StreamingDecoder};
use serde_json::{Value, json};
use std::io::{self, Read};

const ZSTD: &[u8] = b"\x28\xb5\x2f\xfd";
const FXP: usize = 0x11223344;
const KEY_LEN: usize = 0x48;
const INCONSISTENT: &str = "inconsistent payload, code, control or metadata lengths";

type Scan = (Value, Vec<u8>);

fn footer(d: &[u8], distance: usize, size: usize, label: &str) -> Result<usize> {
    d.len().checked_sub(distance).with_context(|| {
        format!(
            "{label}: {size:#x} bytes at -{:#x} lie outside the {:#x} bytes there are",
            distance - d.len(),
            d.len()
        )
    })
}

fn payload(
    d: &[u8],
    start: usize,
    end: usize,
    label: &str,
    name: impl FnOnce(usize) -> String,
) -> Result<Value> {
    ensure!(
        end <= d.len() && end.saturating_sub(start) >= 0x30,
        "{label}: truncated shader descriptor"
    );
    let k = start + 0x30;
    let (nk, nc, entries) = (
        word(d, start + 8),
        word(d, start + 12),
        word(d, start + 0x2c),
    );
    ensure!(
        nc >= KEY_LEN && nk >= 4 && end - k == nk + nc + 3 * entries,
        "{label}: {INCONSISTENT}"
    );
    let c = k + nk;
    let ctl = &d[c..c + nc];
    ensure!(
        nvn2(ctl) && word(ctl, 0x30) == nc,
        "{label}: invalid NVN2 control section"
    );
    let st = stage(ctl, &d[k..c], false)
        .with_context(|| format!("{label}: unrecognized NVN2 shader stage"))?;
    ensure!(
        !matches!(st, "vs" | "hs" | "ds" | "gs" | "ps") || nk >= 0x80,
        "{label}: truncated NVN2 graphics header"
    );
    let parts = Sections {
        ctl: c,
        nc,
        code: k,
        nk,
    };
    let name = name(c);
    if st == "rt" {
        // Keep the context for the existing RT metadata parser.
        Ok(json!([name, st, c, nc, k, nk, label]))
    } else {
        parts.check(d, st, label)?;
        Ok(parts.row(name, st))
    }
}

// A v5 material record must be exactly one complete zlib stream. NX blocks
// stop at the first stream and only some revisions declare a decoded length.
enum Zlib {
    Material(usize),
    Block(Option<usize>),
}

fn inflate(
    decoder: &mut Decompress,
    src: &[u8],
    dest: &mut Vec<u8>,
    framing: Zlib,
    label: &str,
) -> Result<()> {
    decoder.reset(true);
    let mut chunk = [0; 32768];
    let mismatch = "zlib stream does not match the declared lengths";
    let (raw, exact) = match framing {
        Zlib::Material(n) => (Some(n), true),
        Zlib::Block(n) => (n, false),
    };
    let limit = raw.unwrap_or(usize::MAX);
    loop {
        let (before, written) = (decoder.total_in() as usize, decoder.total_out() as usize);
        let space = if exact {
            chunk.len().min(limit + 1 - written)
        } else {
            chunk.len()
        };
        let status = decoder
            .decompress(&src[before..], &mut chunk[..space], FlushDecompress::None)
            .map_err(|e| anyhow::anyhow!("{label}: invalid zlib stream ({e})"))?;
        let consumed = decoder.total_in() as usize;
        let count = decoder.total_out() as usize;
        if count <= limit {
            dest.extend_from_slice(&chunk[..count - written]);
        } else {
            ensure!(!exact, "{label}: {mismatch}");
        }
        if status == Status::StreamEnd {
            ensure!(
                !exact || (count == limit && consumed == src.len()),
                "{label}: {mismatch}"
            );
            ensure!(
                raw.is_none() || count == limit,
                "{label}: decompresses to {count} bytes, its header says {limit}"
            );
            return Ok(());
        }
        if count == written && consumed == before {
            ensure!(!exact, "{label}: {mismatch}");
            bail!(
                "{label}: invalid zlib stream (Error -5 while decompressing data: incomplete or truncated stream)"
            );
        }
    }
}

fn static_start(d: &[u8], label: &str) -> Result<usize> {
    const MAGIC: &[u8; 8] = b"\x34\x12\x76\x98\xc9\0\0\0";
    for c in memmem::find_iter(&d[..d.len() - KEY_LEN + MAGIC.len()], MAGIC) {
        let (nc, nk) = (word(d, c + 0x30), word(d, c + 0x44));
        let Some(start) = c.checked_sub(nk + 0x3c) else {
            continue;
        };
        if nc < KEY_LEN || nk < 4 {
            continue;
        }
        let end = start + 12 + word(d, start + 8);
        if (word(d, start + 20), word(d, start + 24)) == (nk, nc) && c + nc <= end && end <= d.len()
        {
            return Ok(start);
        }
    }
    bail!("{label}: cannot find the first static shader record")
}

// v5 static records have 16-byte keys. v8 static caches have 8-byte keys
// after optional metadata. The two material caches end at an explicit index.
fn rdhs(d: &[u8], label: &str, version: u8) -> Result<Scan> {
    let (mut at, end, count, header) = match version {
        5 => {
            let idx = pointer(d, footer(d, 16, 8, label)?) as usize;
            if d.len() >= 32 && idx == pointer(d, d.len() - 32) as usize {
                ensure!(
                    idx > 0 && idx <= d.len() - 32,
                    "{label}: invalid material index offset {idx:#x}"
                );
                (0, idx, None, 17)
            } else {
                let end = footer(d, 28, 4, label)?;
                let count = word(d, end);
                ensure!(
                    count <= end / 20,
                    "{label}: invalid static shader count {count}"
                );
                (0, end, Some(count), 20)
            }
        }
        8 => {
            let count = word(d, footer(d, 28, 4, label)?);
            let end = d.len().saturating_sub(32);
            ensure!(
                count > 0 && count <= end / (0x3c + KEY_LEN + 4),
                "{label}: invalid static shader count {count}"
            );
            (static_start(&d[..end], label)?, end, Some(count), 12)
        }
        _ => {
            let idx = pointer(d, footer(d, 40, 8, label)?) as usize;
            ensure!(
                idx > 0 && idx <= d.len().saturating_sub(48),
                "{label}: invalid material index offset {idx:#x}"
            );
            (0, idx, None, 20)
        }
    };
    let mut out = Vec::new();
    let mut inflated = Vec::new();
    let mut decoder = None;
    while at < end {
        let here = format!("{label} RDHS record at {at:#x}");
        let body = at + header;
        let name = |c| {
            if version == 5 {
                format!("{label}#RDHS5@{at:#x}")
            } else {
                format!("{label}#RDHS4@{c:#x}")
            }
        };
        if header == 17 {
            ensure!(body <= end, "{here}: truncated material record header");
            let (flag, raw, size) = (d[at + 8], word(d, at + 9), word(d, at + 13));
            ensure!(
                flag == 1 && size > 0 && size <= end - body,
                "{here}: invalid compressed record flag {flag} or length {size}"
            );
            let start = inflated.len();
            inflate(
                decoder.get_or_insert_with(|| Decompress::new(true)),
                &d[body..body + size],
                &mut inflated,
                Zlib::Material(raw),
                &here,
            )?;
            out.push(payload(&inflated, start, inflated.len(), &here, name)?);
            at = body + size;
        } else {
            if version == 5 {
                ensure!(body <= end, "{here}: truncated static record header");
            } else {
                ensure!(body + 0x30 <= end, "{here}: truncated shader descriptor");
            }
            let next = body + word(d, body - 4);
            ensure!(
                version != 5 || next <= end,
                "{here}: payload runs past the static footer"
            );
            ensure!(
                next <= end && (version == 5 || next >= body + 0x30),
                "{here}: {INCONSISTENT}"
            );
            out.push(payload(d, body, next, &here, name)?);
            at = next;
        }
    }
    if let Some(count) = count {
        ensure!(
            out.len() == count,
            "{label}: read {} static shaders, expected {count}",
            out.len()
        );
    }
    Ok((Value::Array(out), inflated))
}

// One stored entry can concatenate Zstandard frames. Reuse the frame history
// allocation across entries, but never carry dictionary data into a new frame.
pub(crate) fn decode_zstd(
    mut input: &[u8],
    output: &mut Vec<u8>,
    decoder: &mut FrameDecoder,
    raw: usize,
) -> Result<usize> {
    let mut actual = 0usize;
    while !input.is_empty() {
        if input.len() >= 8 && (0x184d2a50..=0x184d2a5f).contains(&word(input, 0)) {
            input = input
                .get(8 + word(input, 4)..)
                .context("truncated skippable frame")?;
            continue;
        }
        ensure!(
            input.starts_with(ZSTD),
            "Unable to decompress Zstandard data: Unknown frame descriptor"
        );
        let flags = *input.get(4).context("truncated frame header")?;
        ensure!(
            flags & 8 == 0,
            "Unable to decompress Zstandard data: Unsupported frame parameter"
        );
        let mut stream = StreamingDecoder::new_with_decoder(&mut input, &mut *decoder)?;
        // A bad declared length must not grow the returned buffer beyond it.
        // Count any excess so the caller can still report the exact discrepancy.
        let left = raw.saturating_sub(actual);
        let written = stream.by_ref().take(left as u64).read_to_end(output)?;
        let extra = if !stream.decoder.is_finished() || stream.decoder.can_collect() != 0 {
            io::copy(&mut stream, &mut io::sink())?
        } else {
            0
        };
        let size = written as u64 + extra;
        actual = actual
            .checked_add(size as usize)
            .context("frame length overflow")?;
        ensure!(decoder.is_finished(), "incomplete stream");
        ensure!(
            flags & 0xe0 == 0 || decoder.content_size() == size,
            "inconsistent frame size"
        );
        if let Some(checksum) = decoder.get_checksum_from_data() {
            ensure!(
                decoder.get_calculated_checksum() == Some(checksum),
                "Unable to decompress Zstandard data: Restored data doesn't match checksum"
            );
        }
    }
    Ok(actual)
}

pub(crate) fn magic_repr(magic: &[u8]) -> String {
    let quote = if magic.contains(&b'\'') && !magic.contains(&b'"') {
        '"'
    } else {
        '\''
    };
    let mut s = format!("b{quote}");
    for &v in magic {
        match v {
            b'\n' => s.push_str("\\n"),
            b'\t' => s.push_str("\\t"),
            b'\r' => s.push_str("\\r"),
            32..=126 => {
                if v as char == quote || v == b'\\' {
                    s.push('\\');
                }
                s.push(v as char);
            }
            _ => s.push_str(&format!("\\x{v:02x}")),
        }
    }
    s.push(quote);
    s
}

fn legacy(d: &[u8], label: &str, mut pos: usize, first: usize) -> Result<Scan> {
    let footer = footer(d, 16, 16, label)?;
    let (idx, magic, ver) = (
        pointer(d, footer) as usize,
        &d[footer + 8..footer + 12],
        word(d, footer + 12),
    );
    ensure!(
        magic == b"RDHS" && ver == 3 && idx <= footer,
        "{label}: footer {} version {ver}, index {idx:#x}: not a version 3 RDHS shader cache",
        magic_repr(magic)
    );
    ensure!(pos <= idx, "{label}: invalid record offset");
    let mut chunks = Vec::new();
    let mut rows = Vec::new();
    let mut decoder = FrameDecoder::new();
    decoder.set_max_window_size(128 << 20);
    // Return bounded groups of whole outputs for the existing GLSLC callback.
    while pos < idx && chunks.len() < 16 << 20 {
        let n = first
            .checked_add(rows.len())
            .context("record number overflow")?;
        let here = format!("{label}: record {n} at {pos:#x}");
        let base = chunks.len();
        let end = match legacy_record(d, pos, idx, &here, &mut chunks, &mut decoder) {
            Ok(end) => end,
            Err(e) if rows.is_empty() => return Err(e),
            Err(e) => {
                // Earlier outputs must reach GLSLC before a later record's
                // error can be reported. A malformed first output wins.
                chunks.truncate(base);
                return Ok((json!([rows, null, e.to_string()]), chunks));
            }
        };
        let size = chunks.len() - base;
        rows.push(json!([pos, base, size]));
        pos = end;
    }
    let batch = Value::Array(vec![
        Value::Array(rows),
        json!((pos < idx).then_some(pos)),
        Value::Null,
    ]);
    Ok((batch, chunks))
}

fn legacy_record(
    d: &[u8],
    pos: usize,
    idx: usize,
    here: &str,
    chunks: &mut Vec<u8>,
    decoder: &mut FrameDecoder,
) -> Result<usize> {
    let start = pos + 17;
    ensure!(
        start <= idx,
        "{here}: header runs past the index at {idx:#x}"
    );
    let (flag, raw, stored) = (d[pos + 8], word(d, pos + 9), word(d, pos + 13));
    let end = start + stored;
    ensure!(
        flag == 1 && end <= idx && d[start..end].starts_with(ZSTD),
        "{here}: flag {flag}, stored {stored}, not a zstd frame inside the records"
    );

    let size = decode_zstd(&d[start..end], chunks, decoder, raw)
        .map_err(|e| anyhow::anyhow!("{here}: invalid zstd frame ({e})"))?;
    ensure!(
        size == raw,
        "{here} decompresses to {size} bytes, its header says {raw}"
    );
    Ok(end)
}

fn fzlc(d: &[u8], label: &str) -> Result<Scan> {
    span(d, 4, 8, label)?;
    let (count, mut at) = (word(d, 4), word(d, 8));
    ensure!(
        12 + 12 * count <= at && at <= d.len(),
        "{label}: {count} chunks with data at {at:#x} in {} bytes",
        d.len()
    );
    let mut joined = Vec::new();
    let mut decoder = FrameDecoder::new();
    decoder.set_max_window_size(128 << 20);
    for i in 0..count {
        let entry = 12 + 12 * i;
        let (stored, raw, next) = (word(d, entry), word(d, entry + 4), word(d, entry + 8));
        let here = format!("{label}: chunk {i} at {at:#x}");
        if stored == 0 {
            ensure!(raw == 0, "{here}: {raw} decoded bytes but no stored data");
            continue;
        }
        let end = at + stored;
        ensure!(
            end <= d.len() && (i + 1 == count || next == end),
            "{here}: stored {stored}, next {next:#x}: inconsistent"
        );
        let data = &d[at..end];
        if stored == raw {
            joined.extend_from_slice(data);
        } else {
            ensure!(
                data.starts_with(ZSTD),
                "{here}: compressed data has no zstd frame header"
            );
            let size = decode_zstd(data, &mut joined, &mut decoder, raw)
                .map_err(|e| anyhow::anyhow!("{here}: invalid zstd frame ({e})"))?;
            ensure!(
                size == raw,
                "{here} decompresses to {size} bytes, its entry says {raw}"
            );
        }
        at = end;
    }
    Ok((Value::Null, joined))
}

// Probe both layouts without inflating any data. A valid table must exactly
// tile the input, and the stream headers must satisfy RFC 1950.
fn framing(d: &[u8]) -> Option<usize> {
    if d.len() < 16 || !(1..=0x100).contains(&word(d, 0)) || !(1..=1 << 20).contains(&word(d, 4)) {
        return None;
    }
    'layout: for width in [4, 8] {
        let mut at = 8;
        for _ in 0..word(d, 4) {
            if at + width > d.len() || (width == 8 && !(1..=1 << 24).contains(&word(d, at + 4))) {
                continue 'layout;
            }
            let size = word(d, at);
            at += width;
            if size < 8
                || at + size > d.len()
                || d[at] & 15 != 8
                || d[at] > 0x78
                || !u16::from_be_bytes([d[at], d[at + 1]]).is_multiple_of(31)
            {
                continue 'layout;
            }
            at += size;
        }
        if at == d.len() {
            return Some(width);
        }
    }
    None
}

fn shadercache(d: &[u8], label: &str, need: bool) -> Result<Scan> {
    span(d, 0, 8, label)?;
    let (ver, count) = (word(d, 0), word(d, 4));
    let width = framing(d).with_context(|| {
        format!("{label}: {ver} version, {count} blocks that do not fill the file")
    })?;
    let mut stream = Vec::new();
    let mut decoder = Decompress::new(true);
    let mut at = 8;
    for i in 0..count {
        let here = format!("{label}: block {i} at {at:#x}");
        let end = at + width + word(d, at);
        let raw = (width == 8).then(|| word(d, at + 4));
        inflate(
            &mut decoder,
            &d[at + width..end],
            &mut stream,
            Zlib::Block(raw),
            &here,
        )?;
        at = end;
    }
    // Control sections, including the magic itself, can cross any block boundary.
    let mut out = Vec::new();
    for c in memmem::find_iter(&stream, CTL) {
        if c + 0x880 > stream.len() {
            break;
        }
        let n = word(&stream, c + 0x704);
        if n < 0x40 || n + 16 > c {
            continue;
        }
        let k = c - n;
        if !(0x880..=0x1000).contains(&word(&stream, k - 16))
            || word(&stream, k - 12) != n
            || !stream[k..c].starts_with(GFX)
        {
            continue;
        }
        let here = format!("{label}#NXBLK@{c:#x}");
        let st = sph(&stream[k + 0x30..c])
            .with_context(|| format!("{here}: stage None with a graphics code area"))?;
        let parts = Sections {
            ctl: c,
            nc: 0x880,
            code: k,
            nk: n,
        };
        parts.check(&stream, st, &here)?;
        out.push(parts.row(here, st));
    }
    ensure!(
        !out.is_empty() || !need,
        "{label}: {ver} version, {count} blocks, no NVN record"
    );
    if out.is_empty() {
        stream = Vec::new()
    }
    Ok((Value::Array(out), stream))
}

fn fxp(d: &[u8], label: &str) -> Result<Scan> {
    let mut rows = Vec::new();
    let mut at = 0;
    while at < d.len() {
        span(d, at as u128, 8, label)?;
        let (count, next) = (word(d, at), word(d, at + 4));
        // In a compute group, the second word already belongs to record 0.
        let groups: &[(&str, usize, usize)] = if next == FXP {
            at += 4;
            &[("cs", count, 0x30)]
        } else {
            at += 8;
            &[("vs", count, 0x28), ("ps", next, 0x50)]
        };
        for &(st, n, header) in groups {
            for _ in 0..n {
                let here = format!("{label}#FXP@{at:#x}");
                span(d, at as u128, 8, &here)?;
                ensure!(word(d, at) == FXP, "{here}: invalid shader record marker");
                let length = word(d, at + 4);
                let start = span(d, (at + header) as u128, length, &here)?;
                let body = &d[start..start + length];
                span(body, 0, 16, &here)?;
                let (co, nc, ko, nk) =
                    (word(body, 0), word(body, 4), word(body, 8), word(body, 12));
                ensure!(
                    co == 16 && ko == co + nc && nk != 0 && ko + nk == length,
                    "{here}: inconsistent control and code ranges"
                );
                let ctl = &body[co..ko];
                let length_at = if nvn2(ctl) {
                    0x30
                } else {
                    ensure!(nc >= 0x760, "{here}: NVN1 control section is too short");
                    0x20
                };
                ensure!(
                    word(ctl, length_at) == nc && stage(ctl, &body[ko..], true) == Some(st),
                    "{here}: control length or stage disagrees with the record"
                );
                let parts = Sections {
                    ctl: start + co,
                    nc,
                    code: start + ko,
                    nk,
                };
                parts.check(d, st, &here)?;
                rows.push(parts.row(here, st));
                at = start + length;
            }
        }
    }
    ensure!(!rows.is_empty(), "{label}: no shader records");
    Ok((Value::Array(rows), Vec::new()))
}

pub(crate) fn run(data: &[u8], fields: &Value) -> Result<Scan> {
    let label = fields["label"].as_str().context("Missing cache label")?;
    let offset = |key: &str| {
        fields[key]
            .as_u64()
            .map(|v| v as usize)
            .with_context(|| format!("Missing cache field {key}"))
    };
    match fields["mode"].as_str().context("Missing cache format")? {
        "payload" => {
            let row = payload(data, offset("payload")?, offset("end")?, label, |_| {
                label.to_owned()
            })?;
            Ok((Value::Array(vec![row]), Vec::new()))
        }
        "switch2" => rdhs(data, label, 5),
        "static" => rdhs(data, label, 8),
        "material" => rdhs(data, label, 10),
        "legacy" => legacy(data, label, offset("pos")?, offset("first")?),
        "fzlc" => fzlc(data, label),
        "framing" => Ok((json!(framing(data)), Vec::new())),
        "nx" => shadercache(data, label, fields["need"].as_bool().unwrap_or(true)),
        "fxp" => fxp(data, label),
        other => bail!("Unknown shader cache format {other}"),
    }
}
