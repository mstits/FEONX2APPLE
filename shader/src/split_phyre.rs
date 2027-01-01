//! Loose NVN programs, Phyre instance arrays, Sumo containers, and YEBIS
//! streams. Adapted from nxnative shader_split.py (MIT).
use crate::split_aplib::{inflate, zlib_error};
use crate::split_binary::{
    COMPUTE, CTL, GFX, STAGES, Sections, check_rt, pointer, span, sph, stage, word,
};
use anyhow::{Context, Result, bail, ensure};
use memchr::{memchr, memchr_iter, memmem};
use serde_json::{Value, json};

const SUMO: &[u8] = b"Ninty_NX\0\0\0\0\0\0\0\0";
const NVNSH: &[u8] = b"NVNsh\0";
const TFXO: &[u8] = b".tfxo file\0";
type Scan = (Value, Vec<u8>);

fn code_stage(code: &[u8]) -> Option<&'static str> {
    if code.starts_with(COMPUTE) {
        Some("cs")
    } else if code.starts_with(GFX) {
        sph(code.get(0x30..)?)
    } else {
        None
    }
}

fn loose_spans(d: &[u8]) -> Option<Sections> {
    if d.len() < 0x14 {
        return None;
    }
    let s = Sections {
        nc: word(d, 0),
        ctl: word(d, 4),
        nk: word(d, 8),
        code: word(d, 12),
    };
    let (c, k) = (s.ctl + s.nc, s.code + s.nk);
    (s.nc >= 0x760
        && s.nk >= 4
        && s.ctl >= 16
        && s.code >= 16
        && c.max(k) <= d.len()
        && (c <= s.code || k <= s.ctl)
        && d[s.ctl..].starts_with(CTL)
        && (d[s.code..].starts_with(GFX) || d[s.code..].starts_with(COMPUTE)))
    .then_some(s)
}

pub(crate) fn loose(d: &[u8], label: &str) -> Option<Value> {
    let s = loose_spans(d)?;
    let st = code_stage(&d[s.code..s.code + s.nk])?;
    s.check(d, st, label).ok()?;
    Some(s.row(format!("{label}#NVN@0x0"), st))
}

fn prefix(d: &[u8]) -> bool {
    if d.len() < 12 || d.starts_with(b"VPAK") || d.starts_with(b"RFX ") {
        return false;
    }
    let Some(rel) = memmem::find(&d[8..d.len().min(0x24)], GFX) else {
        return false;
    };
    let (nk, nc) = (word(d, rel), word(d, rel + 4));
    let ctl = rel + 8 + nk;
    nk >= 0x80
        && nc >= 0x760
        && ctl + nc <= d.len()
        && d[ctl..].starts_with(CTL)
        && word(d, ctl + 0x704) == nk
}

fn consecutive(d: &[u8], label: &str, tag: &str, base: usize, rows: &mut Vec<Value>) -> Result<()> {
    for c in memmem::find_iter(d, CTL) {
        if c + 0x24 > d.len() {
            continue;
        }
        let nc = word(d, c + 0x20);
        if !(0x760..=0x880).contains(&nc) {
            continue;
        }
        let section = format!("{label}: the control section at {c:#x}");
        span(d, c as u128, nc, &section)?;
        let code = c + nc;
        let nk = word(d, c + 0x704).min(d.len() - code);
        let st = code_stage(&d[code..code + nk])
            .with_context(|| format!("{section} is not followed by a code area"))?;
        let mut s = Sections {
            ctl: c,
            nc,
            code,
            nk,
        };
        s.check(d, st, &format!("{label}: shader at {c:#x}"))?;
        s.ctl += base;
        s.code += base;
        rows.push(s.row(format!("{label}#{tag}@{c:#x}"), st));
    }
    Ok(())
}

fn tfxo_streams(d: &[u8], label: &str) -> Result<Scan> {
    let mut rows = Vec::new();
    let mut raw = Vec::new();
    let mut head = Vec::new();
    for at in memchr_iter(0x78, d) {
        if !matches!(d.get(at + 1), Some(0x01 | 0x5e | 0x9c | 0xda)) {
            continue;
        }
        head.clear();
        let preview = &d[at..d.len().min(at + 4096)];
        if inflate(preview, &mut head, TFXO.len()).is_err() || head != TFXO {
            continue;
        }
        // A stream may be followed by arbitrary unrelated data.
        let base = raw.len();
        inflate(&d[at..], &mut raw, usize::MAX)
            .map_err(|e| anyhow::anyhow!("zlib: {}", zlib_error(&e)))?;
        let before = rows.len();
        consecutive(
            &raw[base..],
            &format!("{label}@{at:#x}"),
            "TFXO",
            base,
            &mut rows,
        )?;
        if rows.len() == before {
            raw.truncate(base);
        }
    }
    Ok((Value::Array(rows), raw))
}

fn classify(d: &[u8], s: Sections, label: &str, expected: Option<&str>) -> Result<&'static str> {
    let ctl = &d[s.ctl..s.ctl + s.nc];
    let st = stage(ctl, &d[s.code..s.code + s.nk], true)
        .filter(|&st| expected.is_none_or(|want| want == st))
        .with_context(|| format!("{label}: invalid shader stage"))?;
    if st == "rt" {
        check_rt(ctl, s.nk, label)?;
    }
    Ok(st)
}

fn phyre(d: &[u8], label: &str) -> Value {
    let mut rows = Vec::new();
    for c in memmem::find_iter(d, CTL) {
        if c + 0x708 > d.len() {
            continue;
        }
        let (nc, nk) = (word(d, c + 0x20), word(d, c + 0x704));
        if nk > c || nk < 0x80 || nc < 0x760 || c + nc > d.len() {
            continue;
        }
        let code = c - nk;
        let s = Sections {
            ctl: c,
            nc,
            code,
            nk,
        };
        let Ok(st) = classify(d, s, label, None) else {
            continue;
        };
        if st == "cs"
            && !d[code..c].starts_with(COMPUTE)
            && (!d.starts_with(b"RYHP") || memmem::find(&d[code..c], CTL).is_some())
        {
            continue;
        }
        if s.check(d, st, label).is_ok() {
            rows.push(s.row(format!("{label}#PHYRE@{code:#x}"), st));
        }
    }
    Value::Array(rows)
}

fn class_stage(name: &[u8]) -> Option<&'static str> {
    match name {
        b"PShaderVertexProgram" => Some("vs"),
        b"PShaderFragmentProgram" => Some("ps"),
        b"PShaderGeometryProgram" => Some("gs"),
        b"PShaderHullProgram" => Some("hs"),
        b"PShaderDomainProgram" => Some("ds"),
        b"PShaderComputeProgram" => Some("cs"),
        _ => None,
    }
}

struct Cluster<'a> {
    classes: &'a [u8],
    names: &'a [u8],
    lists: &'a [u8],
    start: usize,
}

impl<'a> Cluster<'a> {
    fn read(d: &'a [u8], base: usize) -> Option<Self> {
        let head = d.get(base..base + 0x5c)?;
        let (header, size, count) = (word(head, 4), word(head, 8), word(head, 16));
        if word(head, 12) != 0x4e564e20 || header < 0x5c || size < 32 {
            return None;
        }
        let lists = base + header + size;
        let ns = d.get(base + header..lists)?;
        if word(ns, 0) != 0x01020304 {
            return None;
        }
        let classes = 32 + word(ns, 8) * 4;
        let end = classes + word(ns, 12) * 36;
        let names = end + word(ns, 16) * 24;
        let start = lists + count * 36;
        Some(Self {
            classes: ns.get(classes..end)?,
            names: ns.get(names..names + word(ns, 20))?,
            lists: d.get(lists..start)?,
            start,
        })
    }

    fn class(&self, id: usize) -> Option<(&str, &'static str, usize)> {
        let start = id.checked_sub(1)? * 36;
        let row = self.classes.get(start..start + 36)?;
        let tail = self.names.get(word(row, 8)..)?;
        let name = &tail[..memchr(0, tail)?];
        let st = class_stage(name)?;
        Some((
            std::str::from_utf8(name).ok()?,
            st,
            word(row, 4) & 0x0fff_ffff,
        ))
    }

    fn shaders(&self, d: &[u8], label: &str, rows: &mut Vec<Value>) -> Result<usize> {
        let mut cur = self.start;
        for list in self.lists.as_chunks::<36>().0 {
            let (id, count, total, objects, array) = (
                word(list, 0),
                word(list, 4),
                word(list, 8),
                word(list, 12),
                word(list, 16),
            );
            let end = cur + total;
            if end > d.len() {
                break;
            }
            let object = cur;
            cur = end;
            if count == 0 || objects > total || array < 0x760 {
                continue;
            }
            let Some((name, st, stride)) = self.class(id) else {
                continue;
            };
            let mut c = object + objects;
            if !d[c..].starts_with(CTL) {
                continue;
            }
            ensure!(
                stride >= 9 && count * stride <= objects,
                "{label}: {name} stride {stride} does not fit {objects} bytes for {count} instances"
            );
            for j in 0..count {
                let at = object + j * stride;
                let (blob, nk) = (word(d, at), word(d, at + 5));
                let code = c + blob.next_multiple_of(16);
                let here = format!("{label} {name}[{j}]");
                ensure!(
                    blob >= 0x760 && nk >= 8 && code + nk <= end,
                    "{here}: shader spans ({blob:#x}, {nk:#x}) exceed instance array"
                );
                ensure!(
                    d[c..].starts_with(CTL),
                    "{here}: missing NVN control magic at {c:#x}"
                );
                let nc = word(d, c + 0x20);
                ensure!(
                    nc >= 0x760 && nc <= blob,
                    "{here}: control length {nc:#x} exceeds blob {blob:#x}"
                );
                let s = Sections {
                    ctl: c,
                    nc,
                    code,
                    nk,
                };
                s.check(d, st, &here)?;
                rows.push(s.row(format!("{label}#PHYRE@{c:#x}"), st));
                c = code + nk.next_multiple_of(16);
            }
        }
        Ok(cur)
    }
}

fn clusters(d: &[u8], label: &str) -> Result<Value> {
    let mut rows = Vec::new();
    let mut pos = 0;
    while let Some(rel) = memmem::find(&d[pos..], b"RYHP") {
        let base = pos + rel;
        pos = match Cluster::read(d, base) {
            Some(cluster) => cluster.shaders(d, label, &mut rows)?,
            None => base + 4,
        };
    }
    Ok(Value::Array(rows))
}

fn mux(d: &[u8], label: &str) -> Result<Scan> {
    ensure!(d.len() >= 44, "{label}: truncated MuxFDMR header");
    let (mut at, n) = (word(d, 8), d[18] as usize);
    ensure!(
        d[17] == 2 && matches!(n, 1 | 2) && at == 44 + 4 * n && at <= d.len(),
        "{label}: unsupported MuxFDMR layout"
    );
    let sizes = (0..n).map(|i| word(d, 40 + 4 * i));
    ensure!(
        at + sizes.clone().sum::<usize>() == d.len(),
        "{label}: MuxFDMR streams do not fit the file"
    );
    let mut rows = Vec::new();
    let mut raw = Vec::new();
    for (i, size) in sizes.enumerate() {
        let expected = word(d, 24 + 8 * i);
        let start = raw.len();
        let result = inflate(&d[at..at + size], &mut raw, start + expected + 1);
        let error = match result {
            Ok(Some(used)) if used == size && raw.len() == start + expected => None,
            Ok(_) => Some(format!(
                "{label}: MuxFDMR stream {i} length does not match its header"
            )),
            Err(e) => Some(format!("zlib: {}", zlib_error(&e))),
        };
        if let Some(error) = error {
            rows.push(Value::String(error));
            raw.truncate(start);
            break;
        }
        rows.push(json!([format!("#MUX{i}"), start, expected]));
        at += size;
    }
    Ok((Value::Array(rows), raw))
}

fn sumo_program(
    d: &[u8],
    fields: [usize; 6],
    name: String,
    expected: Option<&str>,
) -> Result<Value> {
    let [base, size, co, ko, nc, nk] = fields;
    ensure!(
        size >= 0x34
            && base <= d.len()
            && size <= d.len() - base
            && nc >= 0x760
            && nk >= 0x40
            && co.min(ko) >= 0x34
            && co.max(ko) <= size
            && nc <= size - co
            && nk <= size - ko
            && (co + nc <= ko || ko + nk <= co),
        "{name}: shader ranges do not fit the container"
    );
    let s = Sections {
        ctl: base + co,
        nc,
        code: base + ko,
        nk,
    };
    let st = classify(d, s, &name, expected)?;
    s.check(d, st, &name)?;
    Ok(s.row(name, st))
}

fn offsets(d: &[u8], magic: &[u8], given: &Value) -> Result<Vec<usize>> {
    if given.is_null() {
        Ok(memmem::find_iter(d, magic).collect())
    } else {
        Ok(serde_json::from_value(given.clone())?)
    }
}

fn sumo(d: &[u8], label: &str, fields: &Value) -> Result<Value> {
    let mut rows = Vec::new();
    for at in offsets(d, SUMO, &fields["sumo"])? {
        if at < 0x30 {
            continue;
        }
        let r = at - 0x30;
        let ptr = crate::split_mt::unpack(d, (at - 8) as u128, 8)?;
        let Some(base) = r.checked_sub(pointer(d, ptr) as usize) else {
            continue;
        };
        if r < base + 0x38 {
            continue;
        }
        let size = pointer(d, base + 8) as usize;
        if size < r - base + 0x40 || size > d.len() - base {
            continue;
        }
        ensure!(
            word(d, base + 4) == 1,
            "{label}: unsupported Ninty_NX container version"
        );
        let fields = [
            base,
            size,
            pointer(d, r) as usize,
            pointer(d, r + 8) as usize,
            word(d, r + 16),
            word(d, r + 20),
        ];
        rows.push(sumo_program(
            d,
            fields,
            format!("{label}#SUMO@{r:#x}"),
            None,
        )?);
    }
    for h in offsets(d, NVNSH, &fields["nvnsh"])? {
        if d.len().saturating_sub(h) < 0x34 {
            continue;
        }
        let size = word(d, h + 8);
        if !(0x34..=d.len() - h).contains(&size) {
            continue;
        }
        ensure!(
            d[h + 6..h + 8] == [1, 0],
            "{label}: unsupported NVNsh version"
        );
        let id = word(d, h + 28);
        ensure!(id < 6, "{label}: invalid NVNsh stage {id}");
        let fields = [
            h,
            size,
            word(d, h + 32),
            word(d, h + 36),
            word(d, h + 44),
            word(d, h + 40),
        ];
        rows.push(sumo_program(
            d,
            fields,
            format!("{label}#NVNSH@{h:#x}"),
            Some(STAGES[id]),
        )?);
    }
    Ok(Value::Array(rows))
}

pub(crate) fn run(d: &[u8], fields: &Value) -> Result<Scan> {
    let label = fields["label"].as_str().context("Missing NVN label")?;
    let mode = fields["mode"].as_str().context("Missing NVN reader mode")?;
    let result = match mode {
        "spans" => loose_spans(d).map_or(Value::Null, |s| json!([s.nc, s.ctl, s.nk, s.code])),
        "loose" => Value::Array(loose(d, label).into_iter().collect()),
        "prefix" => Value::Bool(prefix(d)),
        "phyre" => phyre(d, label),
        "cluster" => clusters(d, label)?,
        "contiguous" => {
            let tag = fields["tag"]
                .as_str()
                .context("Missing contiguous shader tag")?;
            let mut rows = Vec::new();
            consecutive(d, label, tag, 0, &mut rows)?;
            Value::Array(rows)
        }
        "tfxo" => return tfxo_streams(d, label),
        "mux" => return mux(d, label),
        "sumo" => sumo(d, label, fields)?,
        "program" => {
            let limits = serde_json::from_value(fields["ranges"].clone())
                .map_err(|_| anyhow::anyhow!("{label}: shader ranges do not fit the container"))?;
            let row = sumo_program(d, limits, label.to_owned(), fields["stage"].as_str())?;
            Value::Array(vec![row])
        }
        _ => bail!("Unknown NVN reader {mode}"),
    };
    Ok((result, Vec::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_checks_precede_64_bit_pointer_arithmetic() -> Result<()> {
        for n in 0..256 {
            let data = vec![0; 0x900 + n];
            let mut fields = [0, data.len(), 0x38, 0x800, 0x760, 0x80];
            for i in 0..fields.len() {
                let saved = fields[i];
                fields[i] = usize::MAX;
                let err = sumo_program(&data, fields, "pack".to_owned(), None).unwrap_err();
                assert_eq!(
                    err.to_string(),
                    "pack: shader ranges do not fit the container"
                );
                fields[i] = saved;
            }
            assert!(clusters(&data, "pack")?.as_array().unwrap().is_empty());
            assert!(!prefix(&data));
        }
        Ok(())
    }

    #[test]
    fn loose_sections_must_not_overlap() {
        let mut data = vec![0; 0x900];
        for (at, val) in [(0, 0x760_u32), (4, 16), (8, 128), (12, 0x770)] {
            data[at..at + 4].copy_from_slice(&val.to_le_bytes());
        }
        data[16..20].copy_from_slice(CTL);
        data[0x770..0x774].copy_from_slice(GFX);
        assert!(loose_spans(&data).is_some());
        data[12] -= 1;
        assert!(loose_spans(&data).is_none());
    }
}
