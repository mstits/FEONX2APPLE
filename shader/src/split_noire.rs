//! WAD/VFP shader arrays, RenderDragon graphics pairs and GSFX program
//! directories. Adapted from nxnative's shader_split.py (MIT). Every row
//! points into the input, including records nested in WAD members.
use crate::split_binary::{CTL, Sections, check_rt, pointer, span, sph, stage, word};
use crate::split_rdhs::magic_repr;
use anyhow::{Context, Result, bail, ensure};
use memchr::{memchr2_iter, memmem};
use serde_json::{Value, json};

const GLSLC: &[u8; 4] = b"\x91\x68\x86\x19";

fn vfp(d: &[u8], base: usize, label: &str, rows: &mut Vec<Value>) -> Result<()> {
    span(d, 0, 32, label)?;
    let [h, c, k] = [8, 16, 24].map(|at| pointer(d, at));
    ensure!(
        h != 0 && h.is_multiple_of(0x120) && 32 + h + c + k <= d.len() as u128,
        "{label}: invalid VFP array lengths"
    );
    let code = d.len() - k as usize;
    let controls = code - c as usize;
    let headers = controls - h as usize;
    let (mut cend, mut kend) = (0, 0);
    for at in (headers..controls).step_by(0x120) {
        let name = format!("{label}#VFP@{at:#x}");
        ensure!(d[at..].starts_with(GLSLC), "{name}: missing GLSLC header");
        let [co, ko, nk, nc] = [0xc0, 0xc4, 0xc8, 0xcc].map(|p| word(d, at + p));
        ensure!(
            co == cend && ko == kend && co + nc <= c as usize && nk > 0 && ko + nk <= k as usize,
            "{name}: invalid VFP record spans"
        );
        cend = co + nc;
        kend = ko + nk;
        let ctl = &d[controls + co..controls + cend];
        let instructions = &d[code + ko..code + kend];
        let st = stage(ctl, instructions, true)
            .filter(|_| nc >= 0x708)
            .with_context(|| format!("{name}: invalid VFP shader header"))?;
        let mut parts = Sections {
            ctl: controls + co,
            nc,
            code: code + ko,
            nk,
        };
        if st == "rt" {
            check_rt(ctl, nk, &name)?;
        }
        parts.check(d, st, &name)?;
        parts.ctl += base;
        parts.code += base;
        rows.push(parts.row(name, st));
    }
    ensure!(
        cend == c as usize && kend == k as usize,
        "{label}: unclaimed bytes in VFP arrays"
    );
    Ok(())
}

fn wad(d: &[u8], label: &str, rows: &mut Vec<Value>) -> Result<()> {
    span(d, 4, 4, label)?;
    let count = word(d, 4);
    ensure!(count != 0, "{label}: empty WAD table");
    span(d, 8, 12 * count, &format!("{label} directory"))?;
    let start = 8 + 12 * count;
    let last = word(d, start - 8);
    let end = last + word(d, start - 4);
    ensure!(
        start <= last && end <= d.len(),
        "{label}: WAD last member or names outside archive data"
    );
    let (mut pos, mut used) = (end, start);
    for row in d[8..start].as_chunks::<12>().0 {
        span(d, pos as u128, 2, &format!("{label} member name length"))?;
        let n = u16::from_le_bytes([d[pos], d[pos + 1]]) as usize;
        pos += 2;
        span(d, pos as u128, n, &format!("{label} member name"))?;
        let name = &d[pos..pos + n];
        pos += n;
        if !name.ends_with(b".vfp.nx") {
            continue;
        }
        let member = std::str::from_utf8(name).map_err(|_| {
            anyhow::anyhow!(
                "{label}: WAD shader member name is not UTF-8: {}",
                magic_repr(name)
            )
        })?;
        ensure!(
            !member.contains(['\t', '\r', '\n']),
            "{label}: WAD shader member name would break the shader map: {}",
            magic_repr(name)
        );
        let source = format!("{label}/{member}");
        let (offset, size) = (word(row, 4), word(row, 8));
        ensure!(
            offset >= start && offset + size <= end,
            "{source}: WAD member outside data region"
        );
        ensure!(
            offset >= used,
            "{source}: overlapping or unordered WAD shader members"
        );
        used = offset + size;
        vfp(&d[offset..used], offset, &source, rows)?;
    }
    ensure!(!rows.is_empty(), "{label}: no VFP shader records");
    Ok(())
}

// Check all entries before enforcing pair order: a malformed payload should
// be diagnosed before any missing sibling. The four bytes after the tag
// identify a common vertex/fragment interface.
fn bgfx(d: &[u8], label: &str, rows: &mut Vec<Value>) -> Result<()> {
    let mut found = Vec::new();
    let mut end = 8;
    for start in memchr2_iter(b'V', b'F', d) {
        if start < end + 4 || !d[start + 1..].starts_with(b"SH\x05") {
            continue;
        }
        let stop = start + word(d, start - 4);
        let base = start + 18;
        let Some(rel) = d
            .get(base..stop.min(d.len()))
            .and_then(|s| memmem::find(s, CTL))
        else {
            continue;
        };
        let ctl = base + rel;
        let source = format!("{label} bgfx entry at {start:#x}");
        ensure!(
            ctl + 0x708 <= stop && stop <= d.len(),
            "{source}: NVN sections exceed the bgfx entry"
        );
        let (nc, nk) = (word(d, ctl - 8), word(d, ctl - 4));
        let code = ctl + nc;
        ensure!(
            nc >= 0x708 && nk >= 0x80 && code + nk == stop,
            "{source}: bgfx entry size does not match the NVN sections"
        );
        let st = if d[start] == b'V' { "vs" } else { "ps" };
        let p = Sections { ctl, nc, code, nk };
        p.check(d, st, &source)?;
        ensure!(
            sph(&d[code + 0x30..stop]) == Some(st),
            "{source}: SPH stage does not match the bgfx tag"
        );
        found.push((start, st, p, word(d, start + 4)));
        end = stop;
    }
    ensure!(
        found.len().is_multiple_of(2),
        "{label}: incomplete RenderDragon shader pair"
    );
    for (i, [vs, ps]) in found.as_chunks::<2>().0.iter().enumerate() {
        ensure!(
            vs.1 == "vs" && ps.1 == "ps" && vs.3 == ps.3,
            "{label} bgfx entry at {:#x}: inconsistent RenderDragon shader pair",
            vs.0
        );
        let name = format!("{label}#var{i}");
        rows.push(vs.2.row(name.clone(), vs.1));
        rows.push(ps.2.row(name, ps.1));
    }
    Ok(())
}

fn parc(d: &[u8], label: &str) -> Value {
    let magic = match d.get(..5) {
        Some(b"GSFX4") => "GSFX4",
        Some(b"GSFX5") => "GSFX5",
        _ => return json!([null, [], null]),
    };
    let mut ranges = Vec::new();
    let mut end = 0x50;
    if d.len() < end || word(d, 12) != d.len() {
        return json!([magic, ranges, format!("{label}: invalid {magic} size")]);
    }
    for row in d[0x30..0x50].as_chunks::<8>().0 {
        let (start, size) = (word(row, 0), word(row, 4));
        if size == 0 {
            continue;
        }
        if start < end || start + size > d.len() {
            return json!([
                magic,
                ranges,
                format!("{label}: invalid {magic} stage bounds")
            ]);
        }
        end = start + size;
        ranges.push([start, end]);
    }
    let error = ranges
        .is_empty()
        .then(|| format!("{label}: empty {magic} program"));
    json!([magic, ranges, error])
}

pub(crate) fn run(d: &[u8], fields: &Value) -> Result<(Value, Vec<u8>)> {
    let label = fields["label"]
        .as_str()
        .context("Missing shader member label")?;
    let mut rows = Vec::new();
    match fields["op"].as_str() {
        Some("wad") => wad(d, label, &mut rows)?,
        Some("vfp") => vfp(d, 0, label, &mut rows)?,
        Some("bgfx") => bgfx(d, label, &mut rows)?,
        Some("parc") => return Ok((parc(d, label), Vec::new())),
        _ => bail!("Unknown shader member format"),
    }
    Ok((Value::Array(rows), Vec::new()))
}
