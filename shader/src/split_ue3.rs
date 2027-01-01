//! Unreal Engine 3 package and shader cache readers, adapted from nxnative's
//! shader_split.py (MIT). Stored records refer to the caller's memory. Only
//! compact records and compressed DNBC blocks need new backing storage.
use crate::split_binary::{COMPUTE, CTL, GFX, Sections, check_rt, pointer, span, sph, stage, word};
use anyhow::{Context, Result, bail, ensure};
use memchr::memmem;
use regex::bytes::Regex;
use serde_json::{Value, json};
use std::{collections::HashSet, sync::LazyLock};

const TAG: &[u8; 4] = b"\xc1\x83\x2a\x9e";
const LZ4_PACKAGE: &[u8; 8] = b"\xc1\x83\x2a\x9e\xd7\x02\x4e\x00";
const DNBC_CACHE: &[u8; 12] = b"BMSG\xd7\x02\0\0\x4e\0\0\0";
const DNBC: &[u8; 8] = b"DNBC\x01\0\0\0";
const UNIS: &[u8; 8] = b"UNIS\x01\0\0\0";
const CONTROL: usize = 0x880;
const HEADER: usize = 0x30;
const MAX_RECORD: usize = 1 << 20;

// Each chunk declares a block size, compressed and uncompressed totals,
// then one size pair per block. A zero high word on the tag indicates the
// 64-bit variant. Do not reserve memory from a count until the table fits.
fn chunks(d: &[u8], mut i: usize, label: &str, blocks: &mut Vec<Value>) -> Result<()> {
    while i < d.len() {
        let tail = &d[i..];
        if tail.len() < 16 || !tail.starts_with(TAG) {
            if tail.iter().all(|&x| x == 0) {
                break;
            }
            bail!(
                "{label}: no compressed chunk at {i:#x} (the chunks do not run to the end of the package)"
            );
        }
        let wide = tail[4..8] == [0; 4];
        let width = if wide { 8 } else { 4 };
        let read = |at| {
            if wide {
                pointer(d, at) as usize
            } else {
                word(d, at)
            }
        };
        let source = format!("{label} chunk at {i:#x}");
        span(d, (i + width) as u128, 3 * width, &source)?;
        let [size, packed, raw] = [1, 2, 3].map(|n| read(i + n * width));
        ensure!(size != 0, "{label}: chunk at {i:#x} has block size 0");
        let count = raw.div_ceil(size);
        let table = i + 4 * width;
        let bytes = (2 * width) as u128 * count as u128;
        ensure!(
            bytes <= (d.len() - table) as u128,
            "{source} block table: {bytes:#x} bytes at {table:#x} lie outside the {:#x} bytes there are",
            d.len()
        );
        let start = table + bytes as usize;
        let mut pos = start;
        for k in 0..count {
            let at = table + 2 * width * k;
            let (stored, decoded) = (read(at), read(at + width));
            ensure!(
                stored > 0 && decoded == size.min(raw - k * size),
                "{label}: chunk at {i:#x} block {k} has inconsistent sizes"
            );
            span(d, pos as u128, stored, &format!("{source} block {k}"))?;
            let data = &d[pos..pos + stored];
            // RFC 1950 permits smaller windows with a CMF other than 0x78.
            let zlib = data.first_chunk().is_some_and(|&head: &[u8; 2]| {
                head[0] & 15 == 8 && head[0] <= 0x78 && u16::from_be_bytes(head).is_multiple_of(31)
            });
            blocks.push(json!([i, k, pos, stored, decoded, zlib]));
            pos += stored;
        }
        ensure!(
            pos - start == packed,
            "{label}: chunk at {i:#x} totals differ from its header"
        );
        i = pos;
    }
    Ok(())
}

fn put(d: &mut [u8], at: usize, fields: &[usize]) {
    for (dest, &value) in d[at..].as_chunks_mut::<4>().0.iter_mut().zip(fields) {
        dest.copy_from_slice(&(value as u32).to_le_bytes());
    }
}

// Compact v1 and v2 have no stored control section. The first module, its
// constants and optional Vertex B module occupy independently aligned ranges.
// Short metadata leaves missing fields zero, including the compile details.
fn build(region: &[u8], meta: &[u8], data: &mut Vec<u8>) -> Option<Sections> {
    let mut m = [0; 0x50];
    let len = meta.len().min(m.len());
    m[..len].copy_from_slice(&meta[..len]);
    let (flags, module_header, module, info) = match word(&m, 0) {
        1 => (0x14, HEADER, 0x1c, 0x28),
        2 => (0x18, word(&m, 0x28), 0x2c, 0x38),
        _ => return None,
    };
    let cs = word(&m, 4);
    let constants = word(&m, 8);
    let second = word(&m, module);
    let c1 = cs.next_multiple_of(256);
    if cs < 0x50
        || cs + constants + second != region.len()
        || c1 != (HEADER + cs).next_multiple_of(256)
        || (second > 0 && (second < 0x50 || !(HEADER..0x100).contains(&module_header)))
    {
        return None;
    }
    let end = c1 + constants.next_multiple_of(256);
    let start_b = end + module_header;
    let nk = if second > 0 {
        (start_b + second).next_multiple_of(256)
    } else {
        end
    };
    let at = data.len();
    data.resize(at + CONTROL + nk, 0);
    let (ctl, code) = data[at..].split_at_mut(CONTROL);
    ctl[..4].copy_from_slice(CTL);
    put(ctl, 4, &[1, 0x10, 0x120, 0xb, 0x878]);
    put(ctl, 0x20, &[CONTROL]);
    put(ctl, 0x6f0, &[CONTROL, 0, cs, constants, c1, nk, HEADER]);
    ctl[0x70c..0x714].copy_from_slice(&m[0xc..0x14]);
    put(
        ctl,
        0x714,
        &[m[flags] as usize, usize::from(m[flags + 1] != 0) << 16],
    );
    put(ctl, 0x724, &[word(&m, flags + 4)]);
    put(ctl, 0x734, &[m[flags + 2] as usize]);
    put(ctl, 0x790, &[0x2a0035, word(&m, module + 8)]);
    put(ctl, 0x7c8, &[CONTROL]);
    ctl[0x7d0..0x7e8].copy_from_slice(&m[info..info + 0x18]);
    put(ctl, 0x7e8, &[CONTROL]);
    put(ctl, 0x7f4, &[0xc]);
    if word(&m, 0) == 2 {
        ctl[0x71c..0x720].copy_from_slice(&m[0x14..0x18]);
        ctl[0x72c..0x734].copy_from_slice(&m[0x20..0x28]);
        ctl[0x828] = m[0x1b];
    }
    code[..4].copy_from_slice(GFX);
    code[HEADER..HEADER + cs].copy_from_slice(&region[..cs]);
    code[c1..c1 + constants].copy_from_slice(&region[cs..cs + constants]);
    if second > 0 {
        put(
            ctl,
            0x748,
            &[
                module_header,
                cs,
                word(&m, 0xc),
                start_b,
                second,
                word(&m, module + 4),
            ],
        );
        code[start_b..start_b + second].copy_from_slice(&region[cs + constants..]);
    }
    Some(Sections {
        ctl: at,
        nc: CONTROL,
        code: at + CONTROL,
        nk,
    })
}

#[derive(Default)]
struct Cache {
    rows: Vec<Value>,
    data: Vec<u8>,
}

impl Cache {
    fn compact(&mut self, d: &[u8], label: &str) {
        // Six zero bytes end the length and reserved fields, immediately
        // before the SPH version byte. Reject coincidental matches silently.
        static RECORD: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?-u:\x00{6}[\x41-\x65])").unwrap());
        let mut end = 0;
        for hit in RECORD.find_iter(d) {
            let Some(p) = hit.start().checked_sub(6).filter(|&p| p >= end) else {
                continue;
            };
            let (cl, ml) = (word(d, p), word(d, p + 4));
            let m = p + 12 + cl;
            if !(0x50..=MAX_RECORD).contains(&cl)
                || !(0x20..CONTROL).contains(&ml)
                || m + ml > d.len()
            {
                continue;
            }
            let Some(parts) = build(&d[p + 12..m], &d[m..m + ml], &mut self.data) else {
                continue;
            };
            let st = sph(&self.data[parts.code + HEADER..]);
            let second = word(&self.data, parts.ctl + 0x754);
            if second != 0
                && (st != Some("vs") || sph(&self.data[parts.code + second..]) != Some("vs"))
            {
                self.data.truncate(parts.ctl);
                continue;
            }
            if let Some(st) = st {
                self.rows.push(parts.row(format!("{label}#UE3@{p:x}"), st));
                end = m + ml;
            } else {
                self.data.truncate(parts.ctl);
            }
        }
    }
}

// Stored caches may put the control section first, including trailing
// reflection, or store the code before the control with an optional word.
fn stored(d: &[u8], c: usize) -> Option<(Sections, Option<&'static str>)> {
    if c + 0x708 > d.len() {
        return None;
    }
    let nk = word(d, c + 0x704);
    if c >= 16 {
        let nc = word(d, c - 16);
        let code = c + nc;
        if word(d, c - 8) == 0
            && word(d, c - 4) == nc
            && (0x760..=nc).contains(&word(d, c + 0x20))
            && nk != 0
            && word(d, c - 12) == nk
            && code + nk <= d.len()
        {
            let st = stage(&d[c..code], &d[code..code + nk], true);
            return Some((
                Sections {
                    ctl: c,
                    nc,
                    code,
                    nk,
                },
                st,
            ));
        }
    }
    let code = c.checked_sub(nk).filter(|&p| p >= 12)?;
    if !d[code..].starts_with(GFX) && !d[code..].starts_with(COMPUTE) {
        return None;
    }
    let nc = [code - 8, code - 12].into_iter().find_map(|at| {
        let nc = word(d, at + 4);
        (word(d, at) == nk && (0x760..=0x1000).contains(&nc)).then_some(nc)
    })?;
    if c + nc > d.len() {
        return None;
    }
    let st = stage(&[], &d[code..c], false);
    Some((
        Sections {
            ctl: c,
            nc,
            code,
            nk,
        },
        st,
    ))
}

fn checked(d: &[u8], parts: Sections, name: String, st: &str, source: &str) -> Result<Value> {
    if st == "rt" {
        check_rt(&d[parts.ctl..parts.ctl + parts.nc], parts.nk, source)?;
    }
    parts.check(d, st, source)?;
    Ok(parts.row(name, st))
}

impl Cache {
    fn shaders(&mut self, d: &[u8], label: &str) -> Result<()> {
        if d.starts_with(DNBC_CACHE) || d.starts_with(LZ4_PACKAGE) {
            return self.dnbc(d, label);
        }
        let mut hits = memmem::find_iter(d, CTL).peekable();
        if hits.peek().is_none() {
            self.compact(d, label);
        }
        for c in hits {
            let Some((parts, st)) = stored(d, c) else {
                continue;
            };
            let source = format!(
                "{label}: shader record at {c:#x} ({})",
                st.unwrap_or("None")
            );
            let st = st.with_context(|| format!("{source}: no stage in the code area header"))?;
            self.rows.push(checked(
                d,
                parts,
                format!("{label}#UE3@{c:x}"),
                st,
                &source,
            )?);
        }
        Ok(())
    }

    fn dnbc(&mut self, d: &[u8], label: &str) -> Result<()> {
        // Only a size-prefixed LZ4 block whose first literal starts with
        // DNBC v1 is evidence. Bogus candidates can occur in other data.
        static BLOCK: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?-u:[\x40-\xef]DNBC)").unwrap());
        let mut end = 8;
        let mut body = Vec::new();
        for hit in BLOCK.find_iter(d) {
            let at = hit.start();
            if at < end {
                continue;
            }
            let (raw, stored) = (word(d, at - 8), word(d, at - 4));
            if stored == 0 || stored > raw || raw > MAX_RECORD || at + stored > d.len() {
                continue;
            }
            if crate::split_unreal::lz4(&d[at..at + stored], raw, &mut body).is_none()
                || !body.starts_with(DNBC)
            {
                continue;
            }
            self.records(&body, label, at)?;
            end = at + stored;
        }
        Ok(())
    }

    fn records(&mut self, body: &[u8], label: &str, at: usize) -> Result<()> {
        let mut pos = 0;
        while pos < body.len() {
            let name = format!("{label}#UE3@{at:x}+{pos:x}");
            ensure!(
                body[pos..].starts_with(DNBC),
                "{name}: expected a DNBC v1 header"
            );
            span(body, (pos + 8) as u128, 24, &name)?;
            let [nk, code, nc, ctl, nr, reflection] =
                [8, 12, 16, 20, 24, 28].map(|offset| word(body, pos + offset));
            ensure!(
                code == 0 && ctl == nk && reflection == ctl + nc,
                "{name}: inconsistent DNBC shader ranges"
            );
            let start = pos + 32;
            for (offset, size) in [(code, nk), (ctl, nc), (reflection, nr)] {
                span(body, (start + offset) as u128, size, &name)?;
            }
            let sections = &body[start..start + reflection];
            let st = stage(&sections[nk..], &sections[..nk], true)
                .with_context(|| format!("{name}: unknown NVN stage"))?;
            // Retain only the two shader sections from each decoded block.
            let code = self.data.len();
            self.data.extend_from_slice(sections);
            let parts = Sections {
                ctl: code + nk,
                nc,
                code,
                nk,
            };
            self.rows
                .push(checked(&self.data, parts, name.clone(), st, &name)?);
            pos = start + reflection + nr;
        }
        Ok(())
    }
}

fn buffers(d: &[u8], label: &str) -> Result<Value> {
    span(d, 8, 4, label)?;
    let export = word(d, 8);
    ensure!(
        export >= 12
            && memmem::find(&d[..export.min(d.len())], b"\x10\0\0\0UniShaderBuffer\0").is_some(),
        "{label}: no UniShaderBuffer export"
    );
    let mut pos = export + 0x30;
    let mut ranges = Vec::new();
    for name in ["control", "code", "reflection"] {
        let source = format!("{label}: {name} array");
        span(d, pos as u128, 4, &format!("{source} size"))?;
        let size = word(d, pos);
        pos += 4;
        span(d, pos as u128, size, &source)?;
        if name != "reflection" {
            ranges.extend([pos, size]);
        }
        pos += size;
    }
    ensure!(
        pos == d.len(),
        "{label}: UniShaderBuffer arrays do not fill the export"
    );
    Ok(json!(ranges))
}

// The references point into two separate views in a sibling export. Keep
// discovery order and de-duplicate on both ranges, ignoring local reflection.
fn shared(d: &[u8], label: &str) -> Value {
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    for off in memmem::find_iter(d, UNIS) {
        if off < 4 || off + 32 > d.len() {
            continue;
        }
        let size = word(d, off - 4);
        let [nk, k, nc, c, nr, r] = [8, 12, 16, 20, 24, 28].map(|at| word(d, off + at));
        if size == 32 + r + nr
            && off + size <= d.len()
            && k & 255 == 0
            && c & 7 == 0
            && nk >= 0x34
            && nc >= 0x760
            && seen.insert((k, nk, c, nc))
        {
            rows.push(json!([format!("{label}#UE3@{off:x}"), c, nc, k, nk]));
        }
    }
    Value::Array(rows)
}

pub(crate) fn run(d: &[u8], fields: &Value) -> Result<(Value, Vec<u8>)> {
    let label = fields["label"].as_str().context("Missing UE3 label")?;
    let offset = |key: &str| {
        fields[key]
            .as_u64()
            .map(|n| n as usize)
            .filter(|&n| n <= d.len())
            .context("Invalid UE3 offset")
    };
    let mut cache = Cache::default();
    match fields["op"].as_str() {
        Some("chunks") => {
            // Publish prior blocks before any later framing error so the
            // decoder reports failures in the original order.
            let status = chunks(d, offset("start")?, label, &mut cache.rows);
            let error = json!(status.err().map(|e| e.to_string()));
            return Ok((
                Value::Array(vec![Value::Array(cache.rows), error]),
                Vec::new(),
            ));
        }
        Some("build") => {
            let (region, meta) = d.split_at(offset("size")?);
            let size = build(region, meta, &mut cache.data).map(|parts| parts.nc);
            return Ok((json!(size), cache.data));
        }
        Some("compact") => cache.compact(d, label),
        Some("dnbc") => cache.dnbc(d, label)?,
        Some("shaders") => cache.shaders(d, label)?,
        Some("buffers") => return Ok((buffers(d, label)?, Vec::new())),
        Some("shared") => return Ok((shared(d, label), Vec::new())),
        _ => bail!("Unknown UE3 cache operation"),
    }
    Ok((Value::Array(cache.rows), cache.data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_compact_versions_keep_module_alignment_and_metadata() {
        for round in 0..256 {
            let cs = 0x50 + round % 128 + 256 * (round % 3);
            let constants = round * 19 % 700;
            let second = if round % 4 < 2 { 0 } else { 0x50 + round };
            let mut region = vec![0x3c; cs + constants + second];
            put(&mut region, 0, &[0x61]);
            if second != 0 {
                put(&mut region, cs + constants, &[0x461]);
            }
            let version = 1 + round % 2;
            let mut meta = [0u8; 0x50];
            put(&mut meta, 0, &[version, cs, constants, 17]);
            let header = if version == 1 {
                HEADER
            } else {
                HEADER + round % 208
            };
            let flags = if version == 1 { 0x14 } else { 0x18 };
            meta[flags..flags + 4].copy_from_slice(&[1, 2, 3, 4]);
            put(&mut meta, flags + 4, &[41]);
            if version == 1 {
                put(&mut meta, 0x1c, &[second, 28, 49]);
            } else {
                put(&mut meta, 0x28, &[header, second, 28, 49]);
            }
            let mut data = vec![0; round];
            let parts = build(&region, &meta, &mut data).unwrap();
            parts.check(&data, "vs", "fixture").unwrap();
            let ctl = &data[round..parts.code];
            let code = &data[parts.code..];
            let c1 = cs.next_multiple_of(256);
            assert_eq!(&code[HEADER..HEADER + cs], &region[..cs]);
            assert_eq!(&code[c1..c1 + constants], &region[cs..cs + constants]);
            assert_eq!(parts.nk % 256, 0);
            assert_eq!(word(ctl, 0x718), 1 << 16);
            assert_eq!(word(ctl, 0x724), 41);
            assert_eq!(word(ctl, 0x794), 49);
            assert_eq!(ctl[0x828], if version == 1 { 0 } else { 4 });
            if second > 0 {
                let start = c1 + constants.next_multiple_of(256) + header;
                assert_eq!(word(ctl, 0x754), start);
                assert_eq!(&code[start..start + second], &region[cs + constants..]);
            } else {
                assert_eq!(word(ctl, 0x754), 0);
            }
        }
    }

    #[test]
    fn wide_lengths_and_short_reads_never_wrap() {
        let mut header = Vec::from(TAG.as_slice());
        header.extend_from_slice(&[0; 4]);
        for value in [1, 0, u64::MAX] {
            header.extend_from_slice(&value.to_le_bytes());
        }
        for n in 1..=header.len() {
            let mut rows = Vec::new();
            let error = chunks(&header[..n], 0, "test", &mut rows).unwrap_err();
            assert!(rows.is_empty());
            if n == header.len() {
                assert!(error.to_string().contains("0xffffffffffffffff0 bytes"));
            }
        }
    }

    #[test]
    fn dnbc_reflection_cannot_extend_the_block() {
        let mut record = Vec::from(DNBC.as_slice());
        record.resize(32, 0);
        put(&mut record, 8, &[4, 0, 0x880, 4, 16, 0x884]);
        record.resize(32 + 0x884 + 15, 0);
        record[32..36].copy_from_slice(COMPUTE);
        record[36..40].copy_from_slice(CTL);
        put(&mut record, 36 + 0x704, &[4]);
        let mut cache = Cache::default();
        assert!(cache.records(&record, "file", 33).is_err());
        assert!(cache.data.is_empty() && cache.rows.is_empty());
        record.push(0);
        cache.records(&record, "file", 33).unwrap();
        assert_eq!(
            cache.rows,
            vec![json!(["file#UE3@21+0", "cs", 4, 0x880, 0, 4])]
        );
    }
}
