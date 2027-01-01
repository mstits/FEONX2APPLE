//! NVN shader containers. Return ranges into the input so that shared controls
//! and code never have to cross the worker bridge as serialized byte strings.
use anyhow::{Context, Result, bail, ensure};
use memchr::memmem;
use serde_json::{Value, json};
use std::collections::HashSet;

use crate::split_binary::{
    CTL, GFX, STAGES, Sections, ctl_len, nvn2, pointer, span, sph, stage, word,
};

// RT metadata has its own parser. Batch these rare descriptors for the shared
// validator, then replay with its results to preserve first-error ordering
// (and to exclude invalid BAHS candidates before computing the control spans).
struct RayChecks<'a> {
    answers: Option<std::slice::Iter<'a, Value>>,
    pending: Vec<Value>,
}

impl RayChecks<'_> {
    fn check(&mut self, d: &[u8], sections: Sections, st: &str, source: &str) -> Result<()> {
        if st != "rt" {
            return sections.check(d, st, source);
        }
        if let Some(answers) = &mut self.answers {
            if let Some(why) = answers.next().context("Missing RT validation")?.as_str() {
                bail!("{source}: {why}");
            }
        } else {
            self.pending.push(json!([
                sections.ctl,
                sections.nc,
                sections.code,
                sections.nk
            ]));
        }
        Ok(())
    }
}

fn bnsh(d: &[u8], base: usize, label: &str, rt: &mut RayChecks) -> Result<Vec<Value>> {
    let source = format!("{label} BNSH @{base:#x}");
    ensure!(
        d.get(base..).and_then(|b| b.get(0x60..0x64)) == Some(b"grsc"),
        "{source} has no grsc block"
    );
    let start = base as u128;
    let header = span(d, start + 0x7c, 12, &format!("{source} grsc"))?;
    let table = start + pointer(d, header + 4);
    let mut rows = Vec::new();
    for v in 0..word(d, header) {
        let variation = format!("{source} variation {v}");
        let at = span(d, table + 0x40 * v as u128 + 0x10, 8, &variation)?;
        let program = pointer(d, at);
        if program == 0 {
            continue;
        }
        let slots = format!("{variation} program");
        for (i, st) in STAGES.into_iter().enumerate() {
            let pos = start + program + 8 * (i as u128 + 1);
            // Older programs end before the RT, task and mesh pointers.
            if i >= 6 && pos + 8 > d.len() as u128 {
                continue;
            }
            let desc = pointer(d, span(d, pos, 8, &slots)?);
            if desc == 0 || (i >= 6 && start + desc + 0x20 > d.len() as u128) {
                continue;
            }
            let loc = format!("{variation} {st}");
            let p = span(d, start + desc + 8, 24, &loc)?;
            let c = start + pointer(d, p);
            let k = start + pointer(d, p + 8);
            let nk = word(d, p + 16);
            let nc = word(d, p + 20);
            if i >= 6 {
                // An identified RT control is authoritative even when its
                // declared ranges are malformed. Task/mesh require valid spans.
                if i > 6
                    && (!(0x57..0x10000).contains(&nc)
                        || c + nc as u128 > d.len() as u128
                        || k + nk as u128 > d.len() as u128)
                {
                    continue;
                }
                if c + 0x57 > d.len() as u128 {
                    continue;
                }
                let prefix = &d[c as usize..c as usize + 0x57];
                if !nvn2(prefix) || prefix[0x56] != [8, 6, 7][i - 6] {
                    continue;
                }
            }
            let parts = Sections {
                ctl: span(d, c, nc, &format!("{loc} control section"))?,
                nc,
                code: span(d, k, nk, &format!("{loc} code area"))?,
                nk,
            };
            rt.check(d, parts, st, &loc)?;
            rows.push(parts.row(format!("#BNSH@{base:#x}#var{v}"), st));
        }
    }
    Ok(rows)
}

fn shn_block(d: &[u8], label: &str, at: usize) -> Result<Value> {
    span(d, 0, 0x44, &format!("{label} SHN! header"))?;
    ensure!(matches!(at, 4 | 0x24), "Invalid SHN block");
    let loc = format!("{label} SHN! block at {at:#x}");
    let off = word(d, at);
    let stored = word(d, at + 4);
    ensure!(
        stored == 0 || off >= 0x44,
        "{loc}: data overlaps the header"
    );
    span(d, off as u128, stored, &loc)?;
    Ok(json!([off, stored, word(d, at + 8)]))
}

fn shn(d: &[u8], fields: &Value, label: &str, rt: &mut RayChecks) -> Result<Vec<Value>> {
    // Raw metadata and GPU blocks can be disjoint inside the archive. Only
    // pre-decoded blocks arrive adjacent in the worker's scratch buffer.
    let block = |name: &str| -> Result<(usize, &[u8])> {
        let start = number(&fields[name][0])?;
        let len = number(&fields[name][1])?;
        let data = d
            .get(start..)
            .and_then(|s| s.get(..len))
            .context("Invalid SHN block")?;
        Ok((start, data))
    };
    let (meta_start, meta) = block("meta")?;
    let (gpu_start, gpu) = block("gpu")?;
    let source = format!("{label} SHDROUNC");
    let header = format!("{source} header");
    let mut rows = Vec::new();
    for h in memmem::find_iter(meta, b"SHDROUNC") {
        let count = word(meta, span(meta, (h + 12) as u128, 4, &header)?);
        let p = pointer(meta, span(meta, (h + 0x30) as u128, 8, &header)?);
        let table = span(meta, p, count * 9 * 0x50, &format!("{source} stage table"))?;
        for idx in 0..count * 9 {
            let at = table + idx * 0x50;
            let control = pointer(meta, at + 8);
            if control == 0 {
                continue;
            }
            let nk = word(meta, at + 0x40);
            let nc = word(meta, at + 0x44);
            let c = span(meta, control, nc, &format!("{source} control section"))?;
            let k = span(gpu, pointer(meta, at), nk, &format!("{source} code area"))?;
            let ctl = &meta[c..c + nc];
            ensure!(
                nvn2(ctl),
                "{source}: invalid NVN2 control section at {c:#x}"
            );
            let v = idx / 9;
            let loc = format!("{source} variant {v} slot {}", idx % 9);
            let st = stage(ctl, &gpu[k..k + nk], false)
                .with_context(|| format!("{loc}: unknown shader stage"))?;
            let parts = Sections {
                ctl: meta_start + c,
                nc,
                code: gpu_start + k,
                nk,
            };
            rt.check(d, parts, st, &loc)?;
            rows.push(parts.row(format!("#SHN@{h:#x}#var{v}"), st));
        }
    }
    Ok(rows)
}

fn nxsd(d: &[u8], label: &str) -> Result<Vec<Value>> {
    let source = format!("{label} NXSD");
    ensure!(d.len() >= 0x40, "{source}: truncated header");
    let version = word(d, 4);
    ensure!(
        version == 0x100,
        "{source}: unsupported version {version:#x}"
    );
    let code_start = word(d, 12);
    ensure!(
        word(d, 8) == d.len() && code_start as u128 == pointer(d, 0x38),
        "{source}: inconsistent file size or code offsets"
    );
    let count = word(d, 20);
    let nc = word(d, 24);
    let nk = word(d, 28);
    ensure!(
        count != 0 && nc == count * 0x880,
        "{source}: invalid control count or stride"
    );
    let table = pointer(d, 0x28);
    let ctl_start = pointer(d, 0x30);
    ensure!(
        table >= 0x40 && table + (count * 0x18) as u128 == ctl_start,
        "{source}: invalid descriptor table"
    );
    ensure!(
        ctl_start + nc as u128 == code_start as u128 && code_start + nk == d.len(),
        "{source}: invalid control or code region"
    );
    let mut used = vec![false; count];
    let mut ranges = Vec::with_capacity(count);
    for i in 0..count {
        let entry = table as usize + i * 0x18;
        let rel = word(d, entry);
        ensure!(
            rel.is_multiple_of(0x880) && rel < nc && !used[rel / 0x880],
            "{source} entry {i}: invalid or duplicate control offset"
        );
        used[rel / 0x880] = true;
        let c = ctl_start as usize + rel;
        let start = word(d, entry + 8);
        let end = start + word(d, c + 0x704);
        ensure!(
            end <= nk,
            "{source} entry {i}: code section lies outside the code region"
        );
        ranges.push((start, end, c));
    }
    // Validate complete coverage before slicing. Preserve table order even
    // when its descriptors reference the code areas out of order.
    let mut sorted = ranges.clone();
    sorted.sort_unstable();
    let mut cursor = 0;
    for (start, end, _) in sorted {
        ensure!(
            start == cursor,
            "{source}: code sections overlap or have gaps"
        );
        cursor = end;
    }
    ensure!(
        cursor == nk,
        "{source}: code sections do not cover the code region"
    );
    let mut rows = Vec::with_capacity(count);
    for (i, (start, end, ctl)) in ranges.into_iter().enumerate() {
        let loc = format!("{source} entry {i}");
        let code = code_start + start;
        let st = stage(&[], &d[code..code_start + end], false)
            .with_context(|| format!("{loc}: unknown shader stage"))?;
        ensure!(
            end - start >= minimum(st),
            "{loc}: truncated code header or SPH"
        );
        let parts = Sections {
            ctl,
            nc: 0x880,
            code,
            nk: end - start,
        };
        parts.check(d, st, &loc)?;
        rows.push(parts.row(format!("#NXSD@{i}"), st));
    }
    Ok(rows)
}

fn minimum(st: &str) -> usize {
    if st == "cs" { 0x30 } else { 0x80 }
}

fn nxsh_magic(bytes: &[u8]) -> Option<&'static str> {
    Some(match bytes {
        b"NXVS" => "vs",
        b"NXFS" => "ps",
        b"NXCS" => "cs",
        b"NXGS" => "gs",
        b"NXHS" => "hs",
        b"NXDS" => "ds",
        _ => return None,
    })
}

fn nxsh(d: &[u8], base: usize, label: &str, strict: bool) -> Result<(Value, usize)> {
    let input = d.get(base..).unwrap_or_default();
    let magic = &input[..input.len().min(4)];
    let name: String = magic.iter().copied().map(char::from).collect();
    let source = format!("{label} {name}@{base:#x}");
    ensure!(input.len() >= 0x1c, "{source}: truncated header");
    let expected = nxsh_magic(magic).with_context(|| format!("{source}: unknown shader magic"))?;
    let total = word(input, 4);
    if strict {
        ensure!(
            total == input.len(),
            "{source}: size {total:#x} does not match {:#x} bytes",
            input.len()
        );
    } else {
        ensure!(
            word(input, 8) == 0 && (0x1c..=input.len()).contains(&total),
            "Invalid embedded NXSH size or reserved word"
        );
    }
    let c = word(input, 12);
    let nc = word(input, 16);
    let k = word(input, 20);
    let nk = word(input, 24);
    ensure!(
        c >= 0x1c && nc >= 0x24 && c + nc <= total,
        "{source}: control section lies outside container"
    );
    ensure!(
        k >= 0x1c && nk != 0 && k + nk <= total,
        "{source}: code area lies outside container"
    );
    ensure!(
        c + nc <= k || k + nk <= c,
        "{source}: control section and code area overlap"
    );
    let ctl = &input[c..c + nc];
    let st = stage(ctl, &input[k..k + nk], true);
    if st != Some(expected) {
        let got = st.map_or_else(|| "None".to_string(), |s| format!("'{s}'"));
        bail!("{source}: stage {got} does not match {name}");
    }
    ensure!(
        nk >= minimum(expected),
        "{source}: truncated code header or SPH"
    );
    let parts = Sections {
        ctl: base + c,
        nc,
        code: base + k,
        nk,
    };
    parts.check(d, expected, &source)?;
    Ok((
        parts.row(format!("#NXSH@{base:#x}"), expected),
        base + total,
    ))
}

fn nxsh_embedded(d: &[u8], label: &str, offsets: &Value) -> Vec<Value> {
    let mut rows = Vec::new();
    let mut end = 0;
    let mut visit = |base| {
        if base >= end
            && let Ok((row, next)) = nxsh(d, base, label, false)
        {
            rows.push(row);
            end = next;
        }
    };
    if let Some(offsets) = offsets.as_array() {
        for off in offsets.iter().filter_map(Value::as_u64) {
            visit(off as usize);
        }
    } else {
        for base in memmem::find_iter(d, b"NX") {
            if d.get(base..base + 4).and_then(nxsh_magic).is_some() {
                visit(base);
            }
        }
    }
    rows
}

type Record = (usize, usize);

fn binary_records(d: &[u8], region: usize, taken: &HashSet<usize>) -> Option<(Vec<Record>, usize)> {
    let arr = taken.iter().min()?.checked_sub(0x18)?;
    if arr < 0x20 || region > d.len() || arr > region.saturating_sub(8) {
        return None;
    }
    let end = arr + word(d, arr);
    let count = word(d, arr + 4);
    let strays = (taken.len() / 100).max(1);
    if count == 0 || end > region || count < taken.len() - strays {
        return None;
    }
    let mut at = arr + 8;
    let mut records = Vec::new();
    let mut missing = taken.len();
    for _ in 0..count {
        if at + 0x20 > end {
            return None;
        }
        let size = word(d, at);
        if size < 0x20 {
            return None;
        }
        let entry = at + 0x10;
        records.push((entry, word(d, at + 4)));
        missing -= usize::from(taken.contains(&entry));
        at += size;
    }
    (at == end && missing <= strays).then_some((records, end))
}

// Program ranges end at the next program's first binary index. Number the
// vertex and fragment variants independently, including missing entries.
fn variations(d: &[u8], taken: &HashSet<usize>, records: &[Record], start: usize) -> Vec<Value> {
    if start > d.len() || start + 8 > d.len() {
        return Vec::new();
    }
    let end = start + word(d, start);
    let count = word(d, start + 4);
    if end > d.len() || count == 0 {
        return Vec::new();
    }
    let mut at = start + 8;
    let mut bases = Vec::new();
    for _ in 0..count {
        if at + 16 > end {
            return Vec::new();
        }
        let size = word(d, at);
        let base = word(d, at + 12);
        if size < 16 || base > records.len() || bases.last().is_some_and(|&prev| prev > base) {
            return Vec::new();
        }
        bases.push(base);
        at += size;
    }
    if at != end {
        return Vec::new();
    }
    bases.push(records.len());
    let mut pairs = Vec::new();
    for (program, range) in bases.windows(2).enumerate() {
        let mut seen = [0_usize; 2];
        for &(entry, kind) in &records[range[0]..range[1]] {
            if kind > 1 {
                continue;
            }
            if taken.contains(&entry) {
                pairs.push(json!([
                    format!("#BAHS@{entry:#x}"),
                    format!("#BAHS#prog{program}#var{}", seen[kind])
                ]));
            }
            seen[kind] += 1;
        }
    }
    pairs
}

fn bahs(d: &[u8], label: &str, rt: &mut RayChecks) -> Result<(Vec<Value>, Vec<Value>)> {
    if label.ends_with(".sharcfb")
        && d.len() >= 0x20
        && word(d, 8) == d.len()
        && memmem::find(d, CTL).is_none()
    {
        return Ok((Vec::new(), Vec::new()));
    }
    span(d, 0x18, 8, &format!("{label} BAHS header"))?;
    let size = word(d, 0x18);
    let region = word(d, 0x1c);
    ensure!(
        region + size <= d.len(),
        "{label} BAHS code region out of bounds"
    );
    let mut candidates = Vec::new();
    let mut spans = Vec::new();
    for at in (0..region.saturating_sub(16)).step_by(4) {
        let off = word(d, at);
        if off & 255 != 0 || word(d, at + 4) != 0 {
            continue;
        }
        let nc = word(d, at + 8);
        if !(0x48..0x10000).contains(&nc) {
            continue;
        }
        let delta = word(d, at + 12) as i32;
        let Some(c) = at.checked_add_signed(delta as isize) else {
            continue;
        };
        if c + nc > region {
            continue;
        }
        let ctl = &d[c..c + nc];
        if !ctl.starts_with(CTL) {
            continue;
        }
        let modern = nvn2(ctl);
        if !modern && !matches!(nc, 0x760..=0x880 | 0x88c) {
            continue;
        }
        let nk = word(ctl, if modern { 0x44 } else { 0x704 });
        if off + nk > size {
            continue;
        }
        let code = region + off;
        let Some(st) = stage(ctl, &d[code..code + nk], false) else {
            continue;
        };
        let parts = Sections {
            ctl: c,
            nc,
            code,
            nk,
        };
        if rt.check(d, parts, st, label).is_err() {
            continue;
        }
        candidates.push((at, parts, st));
        spans.push((c, c + ctl_len(ctl)));
    }
    // Control words can look exactly like descriptors. Traverse both sorted
    // sets once, using each control's own length rather than the entry size.
    spans.sort_unstable();
    let mut spans = spans.into_iter().peekable();
    let mut bound = 0;
    let mut taken = HashSet::new();
    for &(entry, _, _) in &candidates {
        while let Some((_, end)) = spans.next_if(|&(start, _)| start <= entry) {
            bound = bound.max(end);
        }
        if entry >= bound {
            taken.insert(entry);
        }
    }
    // Restrict the scan to entry slots only if the entire array validates.
    let pairs = if let Some((records, end)) = binary_records(d, region, &taken) {
        taken.retain(|a| records.binary_search_by_key(a, |r| r.0).is_ok());
        variations(d, &taken, &records, end)
    } else {
        Vec::new()
    };
    let rows = candidates
        .into_iter()
        .filter(|(at, _, _)| taken.contains(at))
        .map(|(at, parts, st)| parts.row(format!("#BAHS@{at:#x}"), st))
        .collect();
    Ok((rows, pairs))
}

// Both Level-5 formats store the code range before the control range in
// their descriptor. NXGL addresses are relative to the block, not the file.
fn level5(d: &[u8], label: &str, nxgl: bool, rt: &mut RayChecks) -> Result<Value> {
    let kind = if nxgl { "HBH1" } else { "NNDXDHSC" };
    let source = format!("{label} {kind}");
    let (start, size, at) = if nxgl {
        span(d, 0x24, 8, &source)?;
        let start = word(d, 0x24);
        let size = word(d, 0x28);
        ensure!(
            start >= 0x40 && size >= 0x20 && start + size <= d.len(),
            "{source}: invalid NXGL block range"
        );
        ensure!(
            &d[start..start + 4] == b"NXGL" && word(d, start + 4) == 1,
            "{source}: expected NXGL version 1"
        );
        (start, size, start + 8)
    } else {
        ensure!(d.len() >= 0x80, "{source}: truncated header");
        let version = word(d, 8);
        ensure!(version == 1, "{source}: expected version 1, got {version}");
        (0, d.len(), 0x48)
    };
    let k = word(d, at);
    let nk = word(d, at + 4);
    let c = word(d, at + 8);
    let nc = word(d, at + 12);
    if nxgl {
        ensure!(
            nk != 0 && nc >= 0x760 && k >= 0x20 && k + nk <= c && c + nc <= size,
            "{source}: invalid NXGL code or control range"
        );
    } else {
        ensure!(
            nk != 0
                && nc != 0
                && k >= 0x80
                && c >= 0x80
                && k + nk <= size
                && c + nc <= size
                && (k + nk <= c || c + nc <= k),
            "{source}: invalid code or control range"
        );
    }
    let parts = Sections {
        ctl: start + c,
        nc,
        code: start + k,
        nk,
    };
    let ctl = &d[parts.ctl..parts.ctl + nc];
    let code = &d[parts.code..parts.code + nk];
    let st = stage(ctl, code, true).with_context(|| format!("{source}: unknown shader stage"))?;
    let suffix = if nxgl {
        format!("#HBH1@{start:#x}")
    } else {
        let id = word(d, 12);
        let expected = match id {
            1 => "vs",
            2 => "ps",
            3 => "gs",
            6 => "cs",
            _ => st,
        };
        ensure!(
            st == expected,
            "{source}: header stage {id} ({expected}) disagrees with {st}"
        );
        "#NNDXDHSC".to_string()
    };
    ensure!(
        st == "cs" || nk >= 0x80,
        "{source}: truncated graphics code header"
    );
    rt.check(d, parts, st, &source)?;
    Ok(parts.row(suffix, st))
}

fn mshd(d: &[u8], label: &str) -> Result<Vec<Value>> {
    let source = format!("{label} MSHD");
    let mut rows = Vec::new();
    let mut cursor = 0;
    while let Some(rel) = memmem::find(&d[cursor..], CTL) {
        let c = cursor + rel;
        let loc = format!("{source} control section @{c:#x}");
        let nc = word(d, span(d, (c + 0x20) as u128, 4, &loc)?);
        // The control and code can be separated by compiler options. Bound
        // the search to that maximum gap and the four-byte graphics magic.
        let start = c + nc;
        let end = d.len().min(start + 0x404);
        let gap = d
            .get(start..end)
            .and_then(|s| memmem::find(s, GFX))
            .filter(|_| nc >= 0x880)
            .with_context(|| format!("{loc}: length {nc:#x}, no code area header after it"))?;
        let loc = format!("{source} @{c:#x}");
        let nk = word(d, c + 0x704);
        let code = span(d, (start + gap) as u128, nk, &format!("{loc} code area"))?;
        ensure!(
            nk >= 0x34,
            "{loc}: a code area of {nk:#x} bytes, shorter than its header"
        );
        let i = rows.len();
        let st = sph(&d[code + 0x30..code + nk]).unwrap_or("None");
        ensure!(
            st == ["vs", "ps"][i % 2],
            "{loc}: stage {i} is {st}, not alternating vertex / pixel"
        );
        let parts = Sections {
            ctl: c,
            nc,
            code,
            nk,
        };
        parts.check(d, st, &format!("{loc} {st}"))?;
        rows.push(parts.row(format!("#MSHD#var{}", i / 2), st));
        cursor = code + nk;
    }
    ensure!(
        rows.len().is_multiple_of(2),
        "{source}: {} stages, not in pairs",
        rows.len()
    );
    Ok(rows)
}

fn number(field: &Value) -> Result<usize> {
    field
        .as_u64()
        .map(|n| n as usize)
        .context("Invalid NVN offset")
}

fn scan(d: &[u8], fields: &Value, rt: &mut RayChecks) -> Result<Value> {
    let label = fields["label"].as_str().context("Missing NVN source")?;
    let op = fields["op"].as_str().context("Missing NVN reader")?;
    let rows = match op {
        "bnsh" => bnsh(d, number(&fields["base"])?, label, rt)?,
        "block" => return shn_block(d, label, number(&fields["at"])?),
        "shn" => shn(d, fields, label, rt)?,
        "hbh1" | "nndxdhsc" => vec![level5(d, label, op == "hbh1", rt)?],
        "mshd" => mshd(d, label)?,
        "nxsd" => nxsd(d, label)?,
        "nxsh" => {
            let strict = fields["strict"]
                .as_bool()
                .context("Missing NXSH strict flag")?;
            match nxsh(d, number(&fields["base"])?, label, strict) {
                Ok((row, _)) => vec![row],
                Err(e) if strict => return Err(e),
                Err(_) => Vec::new(),
            }
        }
        "embedded" => nxsh_embedded(d, label, &fields["offsets"]),
        "bahs" => {
            let (rows, pairs) = bahs(d, label, rt)?;
            return Ok(Value::Array(vec![Value::Array(rows), Value::Array(pairs)]));
        }
        "records" | "variations" => {
            let taken = fields["taken"]
                .as_array()
                .context("Missing BAHS offsets")?
                .iter()
                .map(number)
                .collect::<Result<HashSet<_>>>()?;
            if op == "records" {
                return Ok(json!(binary_records(d, number(&fields["region"])?, &taken)));
            }
            let records = fields["records"]
                .as_array()
                .context("Missing BAHS records")?
                .iter()
                .map(|r| Ok((number(&r[0])?, number(&r[1])?)))
                .collect::<Result<Vec<_>>>()?;
            variations(d, &taken, &records, number(&fields["start"])?)
        }
        _ => bail!("Unknown NVN reader {op}"),
    };
    Ok(Value::Array(rows))
}

pub(crate) fn run(data: &[u8], fields: &Value) -> Result<(Value, Vec<u8>)> {
    let mut rt = RayChecks {
        answers: fields["rt"].as_array().map(|v| v.iter()),
        pending: Vec::new(),
    };
    let output = scan(data, fields, &mut rt);
    let result = if rt.pending.is_empty() {
        output?
    } else {
        json!({"rt":rt.pending})
    };
    Ok((result, Vec::new()))
}
