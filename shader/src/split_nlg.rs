//! Next Level Games shader archives, adapted from nxnative's shader_split.py
//! (MIT). The file layer retains ownership of any RomFS mappings.
use crate::split_binary::{COMPUTE, CTL, GFX, Sections, span, stage, word};
use crate::split_rdhs::decode_zstd;
use anyhow::{Context, Result, bail, ensure};
use flate2::{Decompress, FlushDecompress, Status};
use memchr::memmem;
use ruzstd::decoding::FrameDecoder;
use serde_json::{Value, json};
use std::borrow::Cow;

fn half(data: &[u8], at: usize) -> usize {
    u16::from_le_bytes(data[at..at + 2].try_into().unwrap()) as usize
}

fn hex(data: &[u8]) -> String {
    data.iter()
        .map(|n| format!("{n:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

// Each variant owns a table and refers to up to sixteen data chunks. In this
// revision a zero section index is a sentinel, but chunk zero is a real table.
type Chunk = (usize, usize, usize, u8);

fn chunks(data: &[u8]) -> Vec<Chunk> {
    data.as_chunks::<16>()
        .0
        .iter()
        .map(|x| (word(x, 0), word(x, 4), word(x, 8), x[14]))
        .collect()
}

fn dictionary(d: &[u8], label: &str) -> Result<Value> {
    let invalid = || {
        format!(
            "{label}: the index ({:#x} bytes, header {}) is not in the layout of Luigi's Mansion 3's archives, the only one nlg_dict reads",
            d.len(),
            hex(&d[4.min(d.len())..16.min(d.len())])
        )
    };
    let header = d.get(..16).with_context(invalid)?;
    let (n, variants) = (header[12] as usize, header[13] as usize);
    let first = 16 + variants * 24;
    let end = first + n * 16;
    ensure!(end <= d.len() && variants <= n, "{}", invalid());
    let mut records = Vec::with_capacity(variants);
    for variant in d[16..first].as_chunks::<24>().0 {
        let sections = &variant[8..];
        ensure!(sections.iter().all(|&s| (s as usize) < n), "{}", invalid());
        records.push((half(variant, 4), sections));
    }
    let names: Vec<String> = d[end..]
        .split(|&b| b == 0)
        .take(header[14] as usize)
        .map(|bytes| bytes.iter().copied().map(char::from).collect())
        .collect();
    Ok(json!([header[6], records, chunks(&d[first..end]), names]))
}

// A splitter may have already emitted records when it encounters malformed
// input. Return those records before reporting the error, including nested
// BNSH containers in a revision-4 stream.
#[derive(Default)]
struct Output {
    rows: Vec<Value>,
    bytes: Vec<u8>,
}

impl Output {
    fn stage(&mut self, ctl: &[u8], code: &[u8], name: String, here: &str) -> Result<()> {
        let st = stage(ctl, code, true).with_context(|| format!("{here}: no stage"))?;
        if st == "rt" {
            crate::split_binary::check_rt(ctl, code.len(), here)?;
        }
        let parts = Sections {
            ctl: self.bytes.len(),
            nc: ctl.len(),
            code: self.bytes.len() + ctl.len(),
            nk: code.len(),
        };
        self.bytes.extend_from_slice(ctl);
        self.bytes.extend_from_slice(code);
        if let Err(error) = parts.check(&self.bytes, st, here) {
            self.bytes.truncate(parts.ctl);
            return Err(error);
        }
        self.rows.push(parts.row(name, st));
        Ok(())
    }

    fn nested(&mut self, name: &str, data: &[u8]) {
        if memmem::find(data, b"BNSH\0\0\0\0").is_some() {
            self.rows.push(json!([name, self.bytes.len(), data.len()]));
            self.bytes.extend_from_slice(data);
        }
    }

    fn finish(self, result: Result<()>) -> (Value, Vec<u8>) {
        let error = result.err().map(|e| format!("{e:#}"));
        (
            Value::Array(vec![Value::Array(self.rows), json!(error)]),
            self.bytes,
        )
    }
}

fn hsog(data: &[u8], label: &str, out: &mut Output) -> Result<()> {
    ensure!(
        data.len() >= 128 && data.starts_with(b"HSOG"),
        "{label}: missing HSOG header"
    );
    let end = 128 + word(data, 8);
    ensure!(
        end < data.len() && end + word(data, 12) == data.len(),
        "{label}: invalid HSOG lengths"
    );
    let (mut k, mut c) = (128, end);
    while c < data.len() {
        ensure!(
            c + 0x708 <= data.len() && data[c..].starts_with(CTL),
            "{label}: invalid HSOG control at {c:#x}"
        );
        let (nc, nk) = (word(data, c + 0x20), word(data, c + 0x704));
        ensure!(
            nc >= 0x708 && c + nc <= data.len() && nk > 0 && k + nk <= end,
            "{label}: invalid HSOG stage lengths"
        );
        ensure!(
            out.stage(
                &data[c..c + nc],
                &data[k..k + nk],
                format!("{label}#var"),
                label
            )
            .is_ok(),
            "{label}: invalid HSOG stage at {c:#x}"
        );
        k += nk;
        c += nc;
    }
    ensure!(k == end, "{label}: unused HSOG code");
    Ok(())
}

// Revision 1 tables live inside .data, while the dictionary holds only
// their chunk numbers and top-level entry counts.
fn index1(d: &[u8], label: &str) -> Result<Value> {
    span(d, 16, 4, label)?;
    let (bundles, variants) = (half(d, 16), d[18] as usize);
    let tables = 20 + variants * 12;
    let first = tables + bundles * variants * 4;
    let end = first + word(d, 8) * 16;
    ensure!(end <= d.len(), "{label}: truncated NLG chunk table");
    if d[19] == 0 || !d[end..].starts_with(b".data\0") {
        return Ok(Value::Null);
    }
    let entries = d[tables..first]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|row| (half(row, 0), half(row, 2)))
        .collect::<Vec<_>>();
    Ok(json!([entries, chunks(&d[first..end])]))
}

fn slice(data: &[u8], start: usize, len: usize) -> &[u8] {
    &data[start.min(data.len())..start.saturating_add(len).min(data.len())]
}

fn rev1(data: &[u8], fields: &Value, label: &str, out: &mut Output) -> Result<()> {
    let tables: Vec<(u16, u16)> = serde_json::from_value(fields["tables"].clone())?;
    let chunks: Vec<Chunk> = serde_json::from_value(fields["chunks"].clone())?;
    for (i, (top, ci)) in tables.into_iter().enumerate() {
        let &(start, size, stored, file) = chunks
            .get(ci as usize)
            .with_context(|| format!("{label}: invalid NLG table chunk {ci}"))?;
        if stored != 0 || file != 0 {
            continue;
        }
        let n = top as usize * 12;
        ensure!(n <= size, "{label}: truncated NLG entry table");
        let table = slice(data, start, n);
        ensure!(table.len() == n, "{label}: short NLG table read");
        let programs = table
            .as_chunks::<12>()
            .0
            .iter()
            .filter(|x| word(*x, 0) & 0x803f_ffff == 0x1b400)
            .map(|x| (word(x, 4), word(x, 8)))
            .collect::<Vec<_>>();
        let Some(extent) = programs.iter().map(|(n, off)| n + off).max() else {
            continue;
        };
        let (base, ..) = chunks
            .iter()
            .find(|&&(base, limit, stored, file)| {
                file == 0
                    && stored == 0
                    && limit >= extent
                    && slice(data, base.saturating_add(programs[0].1), 4) == b"HSOG"
            })
            .with_context(|| format!("{label}: missing HSOG program chunk"))?;
        for (size, off) in programs {
            hsog(
                slice(data, base.saturating_add(off), size),
                &format!("{label}#HSOG{i}@{off:#x}"),
                out,
            )?;
        }
    }
    Ok(())
}

// Base chunks use decompressobj().decompress (the stream can be unfinished).
// Update tables and bodies require a complete zlib stream. Count, but do not
// retain, excess bytes so the index discrepancy can be reported exactly.
pub(crate) fn inflate(input: &[u8], expected: usize, complete: bool) -> Result<(Vec<u8>, usize)> {
    let mut decoder = Decompress::new(true);
    let mut output = Vec::new();
    let mut block = [0; 32768];
    loop {
        let before = decoder.total_in() as usize;
        let old = decoder.total_out() as usize;
        let status = decoder
            .decompress(&input[before..], &mut block, FlushDecompress::None)
            .map_err(|e| anyhow::anyhow!(crate::split_aplib::zlib_error(&e)))?;
        let n = decoder.total_out() as usize;
        if n <= expected {
            output.extend_from_slice(&block[..n - old]);
        }
        if status == Status::StreamEnd {
            return Ok((output, n));
        }
        if decoder.total_in() as usize == before && n == old {
            ensure!(
                !complete,
                "Error -5 while decompressing data: incomplete or truncated stream"
            );
            return Ok((output, n));
        }
    }
}

// Tagged rows are child lists. Walk depth first without recursing on a file-
// supplied depth. A list may recur in separate branches but not in its own.
fn order(table: &[u8], top: usize) -> Result<Vec<usize>> {
    let count = table.len() / 12;
    ensure!(top <= count, "truncated NLG root table");
    let mut active = vec![false; count];
    let mut stack = vec![(None::<usize>, 0..top)];
    let mut result = Vec::new();
    while let Some((parent, rows)) = stack.last_mut() {
        let Some(i) = rows.next() else {
            if let Some(p) = *parent {
                active[p] = false;
            }
            stack.pop();
            continue;
        };
        let at = i * 12;
        if word(table, at) >> 31 == 0 {
            result.push(at);
            continue;
        }
        ensure!(!active[i], "cyclic NLG entry list");
        active[i] = true;
        let (n, first) = (word(table, at + 4), word(table, at + 8));
        ensure!(first + n <= count, "truncated NLG child table");
        stack.push((Some(i), first..first + n));
    }
    Ok(result)
}

struct Update<'a> {
    raw: &'a [u8],
    mask: u64,
    body: Vec<u8>,
}

impl<'a> Update<'a> {
    fn read(raw: &'a [u8], label: &str) -> Result<Self> {
        if raw.is_empty() {
            return Ok(Self {
                raw,
                mask: 0,
                body: Vec::new(),
            });
        }
        span(raw, 0, 20, label)?;
        let mask = u64::from_le_bytes(raw[..8].try_into().unwrap());
        let z = slice(raw, word(raw, 8), word(raw, 12));
        let expected = word(raw, 16);
        let (body, size) =
            inflate(z, expected, true).with_context(|| format!("{label}: NLG patch body"))?;
        ensure!(
            size == expected,
            "{label}: the patch body inflates to {size:#x} bytes, its header says {expected:#x}"
        );
        span(&body, 0, 64, label)?;
        Ok(Self { raw, mask, body })
    }

    fn variant(&self, v: usize, label: &str) -> Result<Option<Variant<'_>>> {
        let bit = 1u64.checked_shl(v as u32).unwrap_or_default();
        if self.mask & bit == 0 {
            return Ok(None);
        }
        let start = 0x18 + 0xd0 * (self.mask & (bit - 1)).count_ones() as usize;
        let record = self
            .raw
            .get(start..start + 0xd0)
            .with_context(|| format!("{label}: missing NLG variant {v}"))?;
        let z = slice(self.raw, word(record, 0), word(record, 4));
        let entries = word(record, 8);
        let (table, actual) = inflate(z, entries * 12, true)
            .with_context(|| format!("{label}: NLG variant {v} table"))?;
        ensure!(
            actual == 12 * entries,
            "{label}: variant {v} patch table has {actual} bytes for {entries} entries"
        );
        let order =
            order(&table, half(record, 12)).with_context(|| format!("{label}: NLG variant {v}"))?;
        Ok(Some(Variant {
            record,
            body: &self.body,
            table,
            order,
        }))
    }
}

struct Variant<'a> {
    record: &'a [u8],
    body: &'a [u8],
    table: Vec<u8>,
    order: Vec<usize>,
}

impl Variant<'_> {
    fn size(&self, s: usize) -> usize {
        word(self.record, 16 + 4 * s)
    }

    // Offsets below the old length refer to the live, in-place buffer, except
    // for the preserved interval [cut, end). Offsets past it name new bytes.
    fn section(&mut self, s: usize, old: &[u8]) -> Result<Vec<u8>> {
        let size = self.size(s);
        let (cut, end) = (
            word(self.record, 144 + 4 * s),
            word(self.record, 80 + 4 * s),
        );
        let start = word(self.body, 4 * s);
        let stop = if s == 15 {
            self.body.len()
        } else {
            word(self.body, 4 * s + 4)
        };
        let body = slice(self.body, start, stop.saturating_sub(start));
        let mut buf = old.to_vec();
        buf.resize(old.len().max(size), 0);
        let mut cursor = 0usize;
        for &at in &self.order {
            let kind = word(&self.table, at);
            if kind >> 27 & 15 != s {
                continue;
            }
            let alignment = 1 << (kind >> 22 & 31);
            cursor = cursor.next_multiple_of(alignment);
            let n = word(&self.table, at + 4);
            let src = word(&self.table, at + 8);
            let dst = cursor..cursor + n;
            ensure!(
                dst.end <= buf.len(),
                "NLG update writes outside section {s}"
            );
            if let Some(new) = src.checked_sub(old.len()) {
                let part = body.get(new..new + n).context("short NLG patch data")?;
                buf[dst].copy_from_slice(part);
            } else if (cut..end).contains(&src) {
                let part = old
                    .get(src..src + n)
                    .filter(|_| src + n <= end)
                    .context("short NLG preserved data")?;
                buf[dst].copy_from_slice(part);
            } else if src != cursor {
                ensure!(src + n <= buf.len(), "short NLG in-place data");
                buf.copy_within(src..src + n, cursor);
            }
            self.table[at + 8..at + 12].copy_from_slice(&u32::try_from(cursor)?.to_le_bytes());
            cursor += n;
        }
        buf.truncate(size);
        Ok(buf)
    }
}

fn pair_variant(
    parts: &[(usize, Cow<'_, [u8]>)],
    label: &str,
    v: usize,
    out: &mut Output,
) -> Result<()> {
    'controls: for (c, controls) in parts {
        if !controls.starts_with(CTL) {
            continue;
        }
        span(controls, 0x20, 4, label)?;
        let stride = word(controls, 0x20);
        let (rows, bytes) = (out.rows.len(), out.bytes.len());
        for (k, codes) in parts {
            if c == k {
                continue;
            }
            let (mut pos, mut at) = (0, 0);
            while controls.get(at..).is_some_and(|x| x.starts_with(CTL)) {
                let ctl = slice(controls, at, stride);
                if ctl.len() < 0x708 {
                    break;
                }
                let n = word(ctl, 0x704);
                let code = slice(codes, pos, n);
                let name = format!("{label}#NLG{v}:{c}@{at:#x}");
                if out.stage(ctl, code, name, label).is_err() {
                    break;
                }
                at += stride;
                pos += n;
            }
            if at > 0 && !controls.get(at..).is_some_and(|x| x.starts_with(CTL)) {
                continue 'controls;
            }
            // A match requires the whole sequence. No leading stages from
            // an unsuccessful candidate may leak into the next one.
            out.rows.truncate(rows);
            out.bytes.truncate(bytes);
        }
        bail!(
            "{label}: variant {v} section {c} holds control sections, but no section of the variant holds their code areas in order"
        );
    }
    Ok(())
}

fn legacy(mut data: &[u8], fields: &Value, label: &str, out: &mut Output) -> Result<()> {
    let compressed = fields["compressed"]
        .as_bool()
        .context("Missing NLG compression")?;
    let records: Vec<(u16, [u8; 16])> = serde_json::from_value(fields["records"].clone())?;
    let chunks: Vec<Chunk> = serde_json::from_value(fields["chunks"].clone())?;
    let lengths: Vec<Option<usize>> = serde_json::from_value(fields["lengths"].clone())?;
    let mut files = Vec::with_capacity(lengths.len());
    for len in lengths {
        let (file, rest) = data
            .split_at_checked(len.unwrap_or_default())
            .context("short NLG input")?;
        files.push(len.map(|_| file));
        data = rest;
    }
    let patch = Update::read(data, label)?;
    let mut cache = vec![None; chunks.len()];
    let file = |ci: usize| {
        chunks
            .get(ci)
            .and_then(|x| files.get(x.3 as usize))
            .copied()
            .flatten()
    };
    for (v, (_, ids)) in records.iter().enumerate() {
        // Some variants refer to debug files which are not distributed.
        if file(v).is_none() || ids.iter().any(|&id| id != 0 && file(id as usize).is_none()) {
            continue;
        }
        let mut variant = patch.variant(v, label)?;
        let live = |s: usize| variant.as_ref().map_or(ids[s] != 0, |p| p.size(s) != 0);
        let sections: Vec<_> = (0..16).filter(|&s| live(s)).collect();
        for &s in &sections {
            let id = ids[s] as usize;
            if id == 0 || cache[id].is_some() {
                continue;
            }
            let (start, n, stored, _) = chunks[id];
            let raw = slice(
                file(id).unwrap(),
                start,
                if compressed { stored } else { n },
            );
            let (bytes, size) = if compressed {
                let (raw, size) =
                    inflate(raw, n, false).with_context(|| format!("{label}: NLG chunk {id}"))?;
                (Cow::Owned(raw), size)
            } else {
                (Cow::Borrowed(raw), raw.len())
            };
            ensure!(
                size == n,
                "{label}: chunk {id} inflates to {size:#x} bytes, the index says {n:#x}"
            );
            cache[id] = Some(bytes);
        }
        let mut parts = Vec::with_capacity(sections.len());
        for s in sections {
            let old = cache[ids[s] as usize].as_deref().unwrap_or_default();
            let bytes = match &mut variant {
                Some(p) => Cow::Owned(
                    p.section(s, old)
                        .with_context(|| format!("{label}: NLG variant {v}"))?,
                ),
                None => Cow::Borrowed(old),
            };
            parts.push((s, bytes));
        }
        pair_variant(&parts, label, v, out)?;
    }
    Ok(())
}

// RFC 8878. Frames in a revision-4 data file can be padded independently.
fn frame_len(d: &[u8], at: usize) -> Result<usize> {
    span(d, at as u128, 5, "NLG frame")?;
    let f = d[at + 4] as usize;
    let single = f >> 5 & 1;
    let mut cursor = at + 5 + (1 - single) + [0, 1, 2, 4][f & 3] + [single, 2, 4, 8][f >> 6];
    loop {
        span(d, cursor as u128, 3, "NLG frame")?;
        let h = half(d, cursor) | (d[cursor + 2] as usize) << 16;
        cursor += 3 + if h >> 1 & 3 == 1 { 1 } else { h >> 3 };
        if h & 1 != 0 {
            cursor += f & 4;
            ensure!(cursor <= d.len(), "truncated NLG frame at {at:#x}");
            return Ok(cursor - at);
        }
    }
}

fn unzs(d: &[u8]) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut decoder = FrameDecoder::new();
    let mut pos = 0;
    while pos < d.len() {
        if d[pos] == 0 {
            pos += 1;
            continue;
        }
        ensure!(
            d[pos..].starts_with(b"\x28\xb5\x2f\xfd"),
            "not a zstd frame at {pos:#x} ({})",
            hex(&d[pos..d.len().min(pos + 8)])
        );
        let end = pos + frame_len(d, pos)?;
        decode_zstd(&d[pos..end], &mut output, &mut decoder, usize::MAX)?;
        pos = end;
    }
    Ok(output)
}

// Four entries per program: code and control for the shipped file, then
// two corresponding debug entries. The first program selects the type.
fn group(entry: &[u8], kind: usize) -> bool {
    entry
        .as_chunks::<12>()
        .0
        .iter()
        .enumerate()
        .all(|(i, row)| word(row, 0) == ((i + 1) << 24 | kind << 8 | (1 + i % 2)))
}

fn programs4(data: &[u8]) -> Vec<Sections> {
    for start in (0..data.len().saturating_sub(48)).step_by(4) {
        if data[start] != 1 || data[start + 3] != 1 {
            continue;
        }
        let kind = half(data, start + 1);
        if !(0x760..=0x880).contains(&word(data, start + 16))
            || !group(&data[start..start + 48], kind)
        {
            continue;
        }
        return data[start..]
            .as_chunks::<48>()
            .0
            .iter()
            .take_while(|entry| group(*entry, kind))
            .map(|entry| Sections {
                nk: word(entry, 4),
                code: word(entry, 8),
                nc: word(entry, 16),
                ctl: word(entry, 20),
            })
            .collect();
    }
    Vec::new()
}

// Each magic is searched on the four-byte grid of its first occurrence.
// Trying the largest relative offset first rules out candidates near EOF.
fn place(data: &[u8], mut offsets: Vec<usize>, magics: &[&[u8; 4]]) -> Option<usize> {
    if offsets.is_empty() {
        return Some(0);
    }
    offsets.sort_unstable();
    offsets.dedup();
    magics
        .iter()
        .filter_map(|&magic| {
            let mut hits = memmem::find_iter(data, magic).peekable();
            let first = *hits.peek()?;
            hits.filter(|q| (q - first).is_multiple_of(4))
                .find_map(|q| {
                    let base = q.checked_sub(offsets[0])?;
                    offsets
                        .iter()
                        .rev()
                        .all(|off| {
                            data.get(base + off..)
                                .and_then(|x| x.first_chunk::<4>())
                                .is_some_and(|x| magics.contains(&x))
                        })
                        .then_some(base)
                })
        })
        .min()
}

fn starts(d: &[u8], programs: &[Sections], ctl: usize, code: usize) -> Option<(usize, usize)> {
    let controls = programs
        .iter()
        .filter_map(|p| p.ctl.checked_sub(ctl))
        .collect();
    let codes = programs
        .iter()
        .filter_map(|p| p.code.checked_sub(code))
        .collect();
    Some((
        place(d, controls, &[CTL])?,
        place(d, codes, &[GFX, COMPUTE])?,
    ))
}

fn rev4(input: &[u8], fields: &Value, label: &str, out: &mut Output) -> Result<()> {
    let n = fields["index"].as_u64().context("Missing NLG index size")? as usize;
    let m = fields["size"].as_u64().context("Missing NLG file size")? as usize;
    let (index, rest) = input.split_at_checked(n).context("Truncated NLG index")?;
    let (data, patch) = rest.split_at_checked(m).context("Truncated NLG file")?;
    let mut programs = programs4(&unzs(index.get(0x40..).unwrap_or_default())?);
    let data = unzs(data)?;
    let patched = !patch.is_empty();
    ensure!(
        !patched || patch.get(4..6) == Some(b"\x04\x05"),
        "{label}: the patch header {} is not a revision-4 patch",
        hex(slice(patch, 4, 4))
    );
    let body = unzs(patch.get(0x18..).unwrap_or_default())?;
    out.nested(label, &data);
    out.nested(&format!("{label}.patch"), &body);
    if programs.is_empty() {
        return Ok(());
    }

    let (cs0, ks0) = starts(&data, &programs, 0, 0)
        .with_context(|| format!("{label}: no start of the control / code section fits all {} programs of the shader table", programs.len()))?;
    let ctl_old = programs.iter().map(|p| p.ctl + p.nc).max().unwrap();
    let code_old = programs.iter().map(|p| p.code + p.nk).max().unwrap();
    let (cs1, ks1) = if patched {
        span(patch, 8, 4, label)?;
        let expected = word(patch, 8);
        ensure!(
            body.len() == expected,
            "{label}: the patch body inflates to {:#x} bytes, its header says {expected:#x}",
            body.len()
        );
        programs = programs4(&body);
        ensure!(
            !programs.is_empty(),
            "{label}: the patch body has no shader table"
        );
        starts(&body, &programs, ctl_old, code_old).with_context(|| {
            format!(
                "{label}: no start of the patch body's new control / code data fits its programs"
            )
        })?
    } else {
        (0, 0)
    };
    let at = |off: usize, len, boundary, orig, new| {
        if off < boundary {
            slice(&data, orig + off, len)
        } else {
            slice(&body, new + off - boundary, len)
        }
    };
    for (i, p) in programs.into_iter().enumerate() {
        let ctl = at(p.ctl, p.nc, ctl_old, cs0, cs1);
        let code = at(p.code, p.nk, code_old, ks0, ks1);
        let name = format!("{label}#NLG4{}:{i}", if patched { "p" } else { "" });
        let here = format!(
            "{label}: program {i} of the shader table{}",
            if patched { " (patched)" } else { "" }
        );
        out.stage(ctl, code, name, &here)?;
    }
    Ok(())
}

pub(crate) fn run(data: &[u8], fields: &Value) -> Result<(Value, Vec<u8>)> {
    let label = fields["label"].as_str().context("Missing NLG label")?;
    let mut out = Output::default();
    match fields["mode"].as_str().context("Missing NLG mode")? {
        "hsog" => {
            let result = hsog(data, label, &mut out);
            Ok(out.finish(result))
        }
        "index1" => Ok((index1(data, label)?, Vec::new())),
        "legacy" => {
            let result = legacy(data, fields, label, &mut out);
            Ok(out.finish(result))
        }
        "rev4" => {
            let result = rev4(data, fields, label, &mut out);
            Ok(out.finish(result))
        }
        "rev1" => {
            let result = rev1(data, fields, label, &mut out);
            Ok(out.finish(result))
        }
        "dict" => Ok((dictionary(data, label)?, Vec::new())),
        "frame" => Ok((
            json!(frame_len(
                data,
                fields["offset"].as_u64().context("Missing frame offset")? as usize
            )?),
            Vec::new(),
        )),
        "unpack" => Ok((Value::Null, unzs(data)?)),
        mode => bail!("Unknown NLG format {mode}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_order_is_depth_first_and_cycles_are_rejected() {
        let row = |n: u32, first: u32| [0x8000_0000_u32, n, first].map(u32::to_le_bytes).concat();
        for depth in 1..=224 {
            let mut table = Vec::new();
            // A chain of lists, each with one plain sibling.
            for i in 0..depth {
                table.extend(row(2, 2 * i + 2));
                table.extend([0; 12]);
            }
            table.extend([0; 24]);
            let visited = order(&table, 2).unwrap();
            assert_eq!(visited.len(), depth as usize + 2);
            assert_eq!(visited[0], 24 * depth as usize);
            assert_eq!(visited.last(), Some(&12));
            let last = 24 * depth as usize;
            table[last..last + 12].copy_from_slice(&row(1, 0));
            assert_eq!(
                order(&table, 2).unwrap_err().to_string(),
                "cyclic NLG entry list"
            );
            assert!(order(&table[..last], 2).is_err());
        }
    }

    #[test]
    fn rle_frame_length_checks_the_stored_byte_and_checksum() {
        let mut data = b"\x28\xb5\x2f\xfd\x24\x40\x03\x02\x00A".to_vec();
        data.extend([0; 4]);
        assert_eq!(frame_len(&data, 0).unwrap(), data.len());
        for n in 0..data.len() {
            assert!(frame_len(&data[..n], 0).is_err());
        }
        assert!(frame_len(&data, usize::MAX).is_err());
    }

    #[test]
    fn only_complete_code_sequences_are_published() {
        let mut ctl = vec![0; 0x760];
        ctl[..4].copy_from_slice(CTL);
        ctl[32..36].copy_from_slice(&0x760_u32.to_le_bytes());
        ctl[0x704..0x708].copy_from_slice(&4_u32.to_le_bytes());
        let controls = ctl.repeat(2);
        let mut out = Output::default();
        let invalid = [
            (0, Cow::Borrowed(&COMPUTE[..])),
            (1, Cow::Borrowed(&controls[..])),
        ];
        assert!(pair_variant(&invalid, "archive", 1, &mut out).is_err());
        assert!(out.rows.is_empty() && out.bytes.is_empty());
        let mut valid = Vec::from(invalid);
        valid.push((2, Cow::Owned(COMPUTE.repeat(2))));
        pair_variant(&valid, "archive", 1, &mut out).unwrap();
        assert_eq!(out.rows.len(), 2);
        assert_eq!(out.bytes.len(), controls.len() + 8);
    }
}
