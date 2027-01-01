//! Decoded Unreal 4/5 shader archives and inline records, adapted from
//! nxnative's shader_split.py and uepak.py (MIT). The input is a decoded
//! shader library or cooked package. No container access is needed here.
use crate::split_binary::{CTL, Sections, check_rt, pointer, sph, word};
use anyhow::{Context, Result, bail, ensure};
use flate2::{Decompress, FlushDecompress, Status};
use memchr::{memchr_iter, memmem};
use serde_json::{Value, json};

const SAGE: &[u8; 8] = b"\x34\x12\x76\x98\xc9\0\0\0";
const LSLG: &[u8; 4] = b"LSLG";
const CLASSIC: [&str; 6] = ["vs", "hs", "ds", "ps", "gs", "cs"];
const UE5: [&str; 6] = ["vs", "ms", "ts", "ps", "gs", "cs"];
const UE4_MESH: [&str; 8] = ["vs", "ms", "ts", "hs", "ds", "ps", "gs", "cs"];

fn tag_stage(tag: &[u8]) -> Option<&'static str> {
    match tag {
        b"SV" => Some("vs"),
        b"SH" => Some("hs"),
        b"SD" => Some("ds"),
        b"SP" => Some("ps"),
        b"SG" => Some("gs"),
        b"SC" => Some("cs"),
        _ => None,
    }
}

fn ray_frequency(d: &[u8]) -> Option<usize> {
    match d.get(..6)? {
        b"LSLGS3" => Some(6),
        b"LSLGS2" => Some(7),
        b"LSLGS1" => Some(8),
        _ => None,
    }
}

// Both layouts store consecutive length-prefixed code and control sections.
// Their version determines which control word gives the code length.
fn sections(d: &[u8], ctl: usize, field: usize) -> Option<Sections> {
    if ctl < 8 || ctl + field + 4 > d.len() {
        return None;
    }
    let nc = word(d, ctl - 4);
    let nk = word(d, ctl + field);
    let code = ctl.checked_sub(4 + nk)?;
    (code >= 4 && word(d, code - 4) == nk && ctl + nc <= d.len()).then_some(Sections {
        ctl,
        nc,
        code,
        nk,
    })
}

fn maxwell(d: &[u8]) -> Option<Sections> {
    sections(d, memmem::find(d, CTL)?, 0x704)
}

fn untagged(d: &[u8]) -> Option<Sections> {
    let mut found = None;
    for ctl in memmem::find_iter(d, CTL) {
        if d[ctl..].starts_with(SAGE) {
            continue;
        }
        let Some(parts) = sections(d, ctl, 0x704) else {
            continue;
        };
        if parts.nc >= 0x880 && word(d, ctl + 0x20) == parts.nc && found.replace(parts).is_some() {
            return None;
        }
    }
    found
}

fn sage(d: &[u8]) -> Option<(Sections, Option<&'static str>)> {
    let at = memmem::find(d, SAGE).filter(|&at| at >= 12)?;
    let p = sections(d, at, 0x44)?;
    let st = match d[p.ctl..p.ctl + p.nc].get(0x56) {
        Some(5) => Some("cs"),
        Some(6) => Some("ts"),
        Some(7) => Some("ms"),
        Some(8) => Some("rt"),
        _ => sph(&d[p.code..p.code + p.nk]),
    };
    Some((p, st))
}

// LSLG ray records can contain more than one module. First walk the
// controls, whose metadata determines their sizes, then split the code area
// using each control's own length. Do not publish an incomplete group.
fn ray_sections(d: &[u8]) -> Option<Vec<Sections>> {
    let start = memmem::find(d, SAGE).filter(|&p| p >= 8)?;
    let end = start + word(d, start - 4);
    if end > d.len() || start == end {
        return None;
    }
    let mut list = Vec::new();
    let (mut pos, mut total) = (start, 0usize);
    while pos < end {
        let ctl = &d[pos..end];
        if ctl.len() < 0x68 || !ctl.starts_with(SAGE) || ctl[0x56] != 8 {
            return None;
        }
        let [n, offset, nk] = [0x5c, 0x60, 0x64].map(|at| word(ctl, at));
        let nc = offset + n + 16;
        if offset < 0x68 || n == 0 || nk == 0 || nc > ctl.len() {
            return None;
        }
        list.push(Sections {
            ctl: pos,
            nc,
            code: total,
            nk,
        });
        total = total.checked_add(nk)?;
        pos += nc;
    }
    let first = (start - 4).checked_sub(total)?;
    if first < 4 || word(d, first - 4) != total {
        return None;
    }
    for p in &mut list {
        p.code += first;
    }
    Some(list)
}

fn validate(d: &[u8], p: Sections, st: &str, source: &str) -> Result<()> {
    if st == "rt" {
        check_rt(&d[p.ctl..p.ctl + p.nc], p.nk, source)?;
    }
    p.check(d, st, source)
}

enum Origin {
    Inline {
        at: usize,
        frequency: Option<usize>,
    },
    Library {
        index: usize,
        frequency: usize,
        extended: bool,
    },
}

struct Shader {
    name: String,
    stage: Option<&'static str>,
    parts: Sections,
}

fn parse(d: &[u8], label: &str, origin: Origin) -> Result<Vec<Shader>> {
    let (name, source) = match origin {
        Origin::Library { index, .. } => (
            format!("{label}#UE{index}"),
            format!("{label}: shader {index}"),
        ),
        Origin::Inline { at, .. } => (
            format!("{label}#UE{at:x}"),
            format!("{label}: the shader record at {at:#x}"),
        ),
    };
    let tagged = d.starts_with(LSLG);
    let tag = d.get(4..6).unwrap_or_default();
    let text = || tag.iter().copied().map(char::from).collect::<String>();
    if let Some(freq) = ray_frequency(d) {
        if let Origin::Library { frequency, .. } = origin {
            ensure!(
                freq == frequency,
                "{source} has ray tag b'{}' but frequency {frequency}",
                text()
            );
        }
        let list = ray_sections(d)
            .with_context(|| format!("{source} has invalid LSLG ray module ranges"))?;
        return list
            .into_iter()
            .enumerate()
            .map(|(j, parts)| {
                let name = format!("{name}#RT{j}");
                validate(d, parts, "rt", &name)?;
                Ok(Shader {
                    name,
                    stage: Some("rt"),
                    parts,
                })
            })
            .collect();
    }

    let (parts, stage) = if tagged && let Some(p) = maxwell(d) {
        let st = tag_stage(tag);
        match origin {
            Origin::Library { frequency, .. } => ensure!(
                st.is_some() && CLASSIC.get(frequency).copied() == st,
                "{source} has tag {} but frequency {frequency}",
                text()
            ),
            Origin::Inline { .. } => ensure!(st.is_some(), "{source} has stage tag {}", text()),
        }
        (p, st)
    } else if let Some((p, st)) = sage(d) {
        match origin {
            Origin::Library {
                frequency,
                extended,
                ..
            } => {
                let table: &[&str] = if extended { &UE4_MESH } else { &UE5 };
                ensure!(
                    table.get(frequency).copied() == st,
                    "{source} is a {} shader but has frequency {frequency}",
                    st.unwrap_or("None")
                );
            }
            Origin::Inline { .. } if tagged => ensure!(
                st.is_some() && tag_stage(tag) == st,
                "{source} has stage tag {} (control says {})",
                text(),
                st.unwrap_or("None")
            ),
            Origin::Inline {
                at,
                frequency: Some(_),
            } => ensure!(st.is_some(), "{label}: shader at {at:#x} (None): no stage"),
            Origin::Inline { .. } => bail!("{source} is not an LSLG record of the known layout"),
        }
        (p, st)
    } else {
        match origin {
            Origin::Library { frequency, .. } => {
                let p = (!tagged).then(|| untagged(d)).flatten().with_context(|| {
                    format!("{source} has no recognized Unreal shader record layout")
                })?;
                let st = CLASSIC
                    .get(frequency)
                    .copied()
                    .with_context(|| format!("{source} has frequency {frequency}"))?;
                (p, Some(st))
            }
            Origin::Inline {
                frequency: Some(frequency),
                ..
            } if !tagged => {
                bail!("{source} (frequency {frequency}) is not a record of the known layout")
            }
            Origin::Inline { .. } => bail!("{source} is not an LSLG record of the known layout"),
        }
    };
    let st = stage.unwrap_or("None");
    let reason = match origin {
        Origin::Library { .. } => format!("{source} ({st})"),
        Origin::Inline { at, .. } => format!("{label}: shader at {at:#x} ({st})"),
    };
    ensure!(
        !tagged || !matches!(origin, Origin::Inline { .. }) || parts.nk != 0,
        "{reason}: empty code area"
    );
    validate(d, parts, st, &reason)?;
    Ok(vec![Shader { name, stage, parts }])
}

// A library starts with two arrays of opaque twenty-byte IDs, followed by
// maps, shader descriptors, ranges and indices. Descriptor offsets are
// relative to the end of all six arrays. Skip tables unrelated to the split.
fn index(d: &[u8]) -> Result<(&[u8], usize)> {
    let fail = |at: usize, n: usize| {
        anyhow::anyhow!(
            "shader code archive: {n:#x} bytes at {at:#x} do not fit in its {:#x}",
            d.len()
        )
    };
    let read = |at: usize| -> Result<usize> {
        ensure!(at + 4 <= d.len(), fail(at, 4));
        Ok(word(d, at))
    };
    ensure!(read(0)? == 2, "not a version 2 shader code archive");
    let mut pos = 4;
    let mut table = &d[0..0];
    for (width, each) in [
        (20, false),
        (20, false),
        (16, true),
        (17, true),
        (16, false),
        (4, false),
    ] {
        let size = width * read(pos)?;
        pos += 4;
        if size > d.len() - pos {
            if each {
                return Err(fail(pos + (d.len() - pos) / width * width, width));
            }
            return Err(fail(pos, size));
        }
        if width == 17 {
            table = &d[pos..pos + size];
        }
        pos += size;
    }
    Ok((table, pos))
}

// Python's LZ4 decoder requires at least five trailing literals after a
// match, with the last match starting at least twelve bytes before the end.
// Check lengths first so a false literal marker cannot trigger a large
// allocation based solely on an unrelated size field.
pub(crate) fn lz4(src: &[u8], raw: usize, body: &mut Vec<u8>) -> Option<()> {
    fn length(input: &mut &[u8], mut n: usize) -> Option<usize> {
        if n == 15 {
            loop {
                let (&c, tail) = input.split_first()?;
                *input = tail;
                n += usize::from(c);
                if c < 255 {
                    break;
                }
            }
        }
        Some(n)
    }
    if raw == 0 || raw > src.len().saturating_mul(255) {
        return None;
    }
    let (mut input, mut out) = (src, 0);
    loop {
        let (&token, rest) = input.split_first()?;
        input = rest;
        let literal = length(&mut input, (token >> 4) as usize)?;
        input = input.get(literal..)?;
        if input.is_empty() {
            if out + literal != raw || (out != 0 && literal < 5) {
                return None;
            }
            break;
        }
        out += literal;
        if input.len() < 8 || out + 12 > raw {
            return None;
        }
        let distance = u16::from_le_bytes([input[0], input[1]]) as usize;
        if distance == 0 || distance > out {
            return None;
        }
        input = &input[2..];
        out += 4 + length(&mut input, (token & 15) as usize)?;
        if out + 5 > raw {
            return None;
        }
    }
    body.resize(raw, 0);
    (lz4_flex::block::decompress_into(src, body).ok()? == raw).then_some(())
}

fn inflate(src: &[u8], decoder: &mut Decompress, body: &mut Vec<u8>) -> Option<()> {
    decoder.reset(true);
    let mut head = [0; 4];
    decoder
        .decompress(src, &mut head, FlushDecompress::None)
        .ok()?;
    if &head != LSLG {
        return None;
    }
    body.clear();
    body.extend_from_slice(&head);
    loop {
        let (i, n) = (decoder.total_in() as usize, body.len());
        body.reserve(8192);
        let status = decoder
            .decompress_vec(&src[i..], body, FlushDecompress::None)
            .ok()?;
        if status == Status::StreamEnd {
            return (decoder.total_in() as usize == src.len()).then_some(());
        }
        if decoder.total_in() as usize == i && n == body.len() {
            return None;
        }
    }
}

#[derive(Default)]
struct Output {
    rows: Vec<Value>,
    data: Vec<u8>,
    frames: Vec<[usize; 3]>,
}

impl Output {
    // Raw records borrow slices of the input until the call returns. Copy
    // only the sections of compressed records, omitting source and padding.
    fn publish(&mut self, d: &[u8], base: Option<usize>, shaders: Vec<Shader>) {
        for Shader {
            name,
            stage,
            parts: p,
        } in shaders
        {
            let (ctl, code) = if let Some(offset) = base {
                (offset + p.ctl, offset + p.code)
            } else {
                let ctl = self.data.len();
                self.data.extend_from_slice(&d[p.ctl..p.ctl + p.nc]);
                self.data.extend_from_slice(&d[p.code..p.code + p.nk]);
                (ctl, ctl + p.nc)
            };
            self.rows
                .push(json!([name, stage, ctl, p.nc, code, p.nk, base.is_none()]));
        }
    }

    fn library(&mut self, d: &[u8], label: &str, table: &[u8], base: usize) -> Result<()> {
        let start = |row: &[u8]| (base as u128 + pointer(row, 0)).min(d.len() as u128) as usize;
        // UE4 with mesh/amplification inserted before hull/domain uses
        // frequencies 6 and 7. Ray tags reuse those values in UE5.
        let extended = table
            .as_chunks::<17>()
            .0
            .iter()
            .any(|row| matches!(row[16], 6 | 7) && ray_frequency(&d[start(row)..]).is_none());
        for (index, row) in table.as_chunks::<17>().0.iter().enumerate() {
            let size = word(row, 8);
            ensure!(
                size == word(row, 12),
                "{label}: shader {index} is still compressed (an archive the NSP script has not decoded)"
            );
            let at = start(row);
            let data = &d[at..(at + size).min(d.len())];
            let records = parse(
                data,
                label,
                Origin::Library {
                    index,
                    frequency: usize::from(row[16]),
                    extended,
                },
            )?;
            self.publish(data, Some(at), records);
        }
        Ok(())
    }

    fn inline(&mut self, d: &[u8], label: &str, frames: bool) -> Result<()> {
        let mut body = Vec::new();
        let mut decoder = None;
        // Zlib streams precede the stored/LZ4 pass in discovery order.
        for at in memchr_iter(0x78, d) {
            if at < 4 || !matches!(d.get(at + 1), Some(0x01 | 0x5e | 0x9c | 0xda)) {
                continue;
            }
            let size = word(d, at - 4);
            if size < 2 || size > d.len() - at {
                continue;
            }
            let decoder = decoder.get_or_insert_with(|| Decompress::new(true));
            if inflate(&d[at..at + size], decoder, &mut body).is_some() {
                let parsed = parse(
                    &body,
                    label,
                    Origin::Inline {
                        at,
                        frequency: None,
                    },
                )?;
                self.publish(&body, None, parsed);
            }
        }
        for i in memmem::find_iter(d, LSLG) {
            if i < 4 {
                continue;
            }
            let size = word(d, i - 4);
            if size >= 2
                && let Some(s) = d.get(i..i + size)
                && let Ok(parsed) = parse(
                    s,
                    label,
                    Origin::Inline {
                        at: i,
                        frequency: None,
                    },
                )
            {
                self.publish(s, Some(i), parsed);
                continue;
            }
            // A literal may be inside an LZ4 block. Look back across the
            // extended length bytes to find its token and stored length.
            for at in (i.saturating_sub(6).max(4)..i).rev() {
                let extra = &d[at + 1..i];
                let extended = extra
                    .split_last()
                    .is_some_and(|(&last, rest)| last < 255 && rest.iter().all(|&x| x == 255));
                if !(if d[at] >> 4 == 15 {
                    extended
                } else {
                    extra.is_empty()
                }) {
                    continue;
                }
                let size = word(d, at - 4);
                let end = at + size;
                if size < 8 || end + 5 > d.len() {
                    continue;
                }
                if lz4(&d[at..end], word(d, end), &mut body).is_none() || !body.starts_with(LSLG) {
                    continue;
                }
                let parsed = parse(
                    &body,
                    label,
                    Origin::Inline {
                        at,
                        frequency: None,
                    },
                )?;
                self.publish(&body, None, parsed);
                break;
            }
        }
        if frames {
            for at in memchr_iter(0x8c, d) {
                if at < 12 || !matches!(d.get(at + 1), Some(6 | 10 | 11 | 12)) {
                    continue;
                }
                let raw = pointer(d, at - 12) as usize;
                let n = word(d, at - 4);
                if (0x710..=1 << 26).contains(&raw) && (8..raw).contains(&n) && n <= d.len() - at {
                    self.frames.push([at, n, raw]);
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn run(d: &[u8], fields: &Value) -> Result<(Value, Vec<u8>)> {
    let label = fields["label"]
        .as_str()
        .context("Missing Unreal shader label")?;
    let mut out = Output::default();
    let status = match fields["op"].as_str() {
        Some("archive") => {
            // The existing driver distinguishes a malformed archive index
            // (ValueError) from validation failures inside a record (red).
            let (table, base) = index(d)?;
            out.library(d, label, table, base)
        }
        Some("inline") => out.inline(d, label, fields["frames"] == true),
        Some(op @ ("entry" | "probe")) => {
            let at = fields["at"]
                .as_u64()
                .context("Missing Unreal record location")? as usize;
            let frequency = fields["frequency"].as_u64().map(|n| n as usize);
            match parse(d, label, Origin::Inline { at, frequency }) {
                Ok(records) => {
                    out.publish(d, Some(0), records);
                    Ok(())
                }
                Err(_) if op == "probe" => Ok(()),
                Err(e) => Err(e),
            }
        }
        _ => bail!("Unknown Unreal shader operation"),
    };
    let error = json!(status.err().map(|e| format!("{e:#}")));
    Ok((
        Value::Array(vec![Value::Array(out.rows), error, json!(out.frames)]),
        out.data,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;

    #[test]
    fn raw_lz4_and_zlib_require_a_complete_single_stream() {
        let (mut body, mut z) = (Vec::new(), Decompress::new(true));
        for i in 0..256 {
            let mut src = LSLG.to_vec();
            src.extend((0..i * 32).map(|x| (x * 37 + i) as u8));
            let compressed = lz4_flex::block::compress(&src);
            lz4(&compressed, src.len(), &mut body).unwrap();
            assert_eq!(body, src);
            assert!(lz4(&compressed, src.len() + 1, &mut body).is_none());
            assert!(lz4(&compressed[..compressed.len() - 1], src.len(), &mut body).is_none());
            let mut encoder = ZlibEncoder::new(Vec::new(), Compression::new(i % 10));
            encoder.write_all(&src).unwrap();
            let mut stream = encoder.finish().unwrap();
            inflate(&stream, &mut z, &mut body).unwrap();
            assert_eq!(body, src);
            assert!(inflate(&stream[..stream.len() - 1], &mut z, &mut body).is_none());
            stream.push(0);
            assert!(inflate(&stream, &mut z, &mut body).is_none());
        }
    }

    #[test]
    fn all_archive_tables_are_checked_before_descriptors_are_read() {
        let mut library = 2u32.to_le_bytes().to_vec();
        for width in [20, 20, 16, 17, 16, 4] {
            library.extend_from_slice(&3u32.to_le_bytes());
            library.resize(library.len() + 3 * width, 0);
        }
        for cut in 0..library.len() {
            assert!(index(&library[..cut]).is_err());
        }
        let (table, offset) = index(&library).unwrap();
        assert_eq!(table.len(), 3 * 17);
        assert_eq!(offset, library.len());
    }

    #[test]
    fn ray_group_must_account_for_every_control_and_code_byte() {
        let mut record = b"LSLGS1".to_vec();
        record.extend_from_slice(&32u32.to_le_bytes());
        record.extend_from_slice(&[0; 32]);
        record.extend_from_slice(&256u32.to_le_bytes());
        for _ in 0..2 {
            let mut ctl = [0; 128];
            ctl[..8].copy_from_slice(SAGE);
            ctl[0x56] = 8;
            ctl[0x5c] = 8;
            ctl[0x60] = 0x68;
            ctl[0x64] = 16;
            record.extend_from_slice(&ctl);
        }
        let modules = ray_sections(&record).unwrap();
        assert_eq!(modules.len(), 2);
        assert_eq!(modules[0].code, 10);
        assert_eq!(modules[1].code, 26);
        record[6] = 31;
        assert!(ray_sections(&record).is_none());
    }
}
