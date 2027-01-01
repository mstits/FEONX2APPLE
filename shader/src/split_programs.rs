//! Discover GLSLC programs directly in mapped shader buffers. A section
//! records offsets into the original input, even when metadata separates the
//! control section from the GPU code or one program supplies many stages.
use crate::split_binary::{CTL, Sections, stage, word};
use anyhow::{Context, Result, bail};
use memchr::memmem;
use serde_json::{Value, json};

const MAGIC: &[u8; 4] = b"\x91\x68\x86\x19";

/// Total length, section count, header offset, section stride.
pub(crate) fn layout(d: &[u8], h: usize) -> [usize; 4] {
    let header = d.get(h..).unwrap_or_default();
    if header.len() >= 0x68 && word(header, 0x30) == 0xc9 && word(header, 0x44) == 0 {
        [word(header, 0x5c), word(header, 0x64), 0xa8, 0x98]
    } else if header.len() >= 0x50 {
        [word(header, 0x44), word(header, 0x4c), 0x90, 0x90]
    } else {
        [0, 0, 0x90, 0x90]
    }
}

fn sections(d: &[u8], h: usize, size: usize) -> Option<Vec<Sections>> {
    let [_, count, first, stride] = layout(d, h);
    if !(1..=1024).contains(&count) {
        return None;
    }
    let mut result = Vec::new();
    let headers = d.get(h + first..h + first + stride * count)?;
    for sec in headers.chunks_exact(stride) {
        if word(sec, 8) != 0 {
            continue;
        }
        let bytes = word(sec, 0);
        let rel = word(sec, 4);
        let [co, ko, nk, nc] = [0x30, 0x34, 0x38, 0x3c].map(|p| word(sec, p));
        if rel + bytes > size || co + nc > bytes || ko + nk > bytes {
            return None;
        }
        // The public section helper also accepts a caller-provided size.
        // Retain its slicing semantics for files truncated within a section.
        let ctl = (h + rel + co).min(d.len());
        let code = (h + rel + ko).min(d.len());
        result.push(Sections {
            ctl,
            code,
            nc: nc.min(d.len() - ctl),
            nk: nk.min(d.len() - code),
        });
    }
    Some(result)
}

fn valid(d: &[u8], s: Sections) -> Option<&'static str> {
    let st = stage(&d[s.ctl..s.ctl + s.nc], &d[s.code..s.code + s.nk], true)?;
    s.check(d, st, "").ok()?;
    Some(st)
}

/// Return every stage of a program or discard it as a unit. Ray-tracing
/// modules are independent and may repeat. Their metadata is validated by
/// the existing RT reader before the adapter publishes any stage.
fn program(d: &[u8], h: usize, items: &[Sections]) -> Option<Vec<Value>> {
    if items.len() < 2 {
        return None;
    }
    let stages = items
        .iter()
        .map(|s| valid(d, *s))
        .collect::<Option<Vec<_>>>()?;
    let rt = stages.iter().all(|&st| st == "rt");
    if !rt {
        let mut seen = std::collections::HashSet::new();
        if stages.iter().any(|st| !seen.insert(st)) {
            return None;
        }
    }
    Some(
        items
            .iter()
            .zip(stages)
            .enumerate()
            .map(|(i, (s, st))| {
                let suffix = if rt {
                    format!("#GLSLC@{h:#x}#rt{i}")
                } else {
                    format!("#GLSLC@{h:#x}#var")
                };
                s.row(suffix, st)
            })
            .collect(),
    )
}

fn output(d: &[u8], h: usize) -> Option<Value> {
    let [size, _, first, _] = layout(d, h);
    if size == 0 || size > d.get(h..)?.len() {
        return None;
    }
    let end = h + size;
    let ampere = first == 0xa8;
    let control = if ampere {
        0
    } else {
        if size <= 0x760 {
            return None;
        }
        h + memmem::find(&d[h..end], CTL)?
    };
    let sections = sections(d, h, size).unwrap_or_default();
    if sections.len() > 1 {
        return Some(json!([h, end, program(d, h, &sections)?]));
    }
    let row = |s: Sections| -> Option<Value> {
        let st = valid(d, s)?;
        Some(json!([h, end, [s.row(format!("#GLSLC@{h:#x}"), st)]]))
    };
    if let [s] = sections.as_slice()
        && let Some(item) = row(*s)
    {
        return Some(item);
    }
    // NVN1 also allows a single section without a usable directory. Read
    // the control's own size only after trying the directory, since an
    // assembly listing or padding can precede the actual GPU code.
    if ampere || control + 0x708 > end || memmem::find(&d[control + 4..end], CTL).is_some() {
        return None;
    }
    let nc = word(d, control + 0x20);
    let nk = word(d, control + 0x704);
    if nc < 0x760 || nc & 3 != 0 || control + nc + nk > end {
        return None;
    }
    row(Sections {
        ctl: control,
        nc,
        code: control + nc,
        nk,
    })
}

pub(crate) fn run(d: &[u8], fields: &Value) -> Result<(Value, Vec<u8>)> {
    let number = |field: &str| {
        fields[field]
            .as_u64()
            .map(|n| n as usize)
            .context("Missing GLSLC offset or size")
    };
    let value = match fields["op"].as_str() {
        Some("layout") => json!(layout(d, number("h")?)),
        Some("section") => match sections(d, number("h")?, number("size")?) {
            None => Value::Null,
            Some(items) => Value::Array(
                items
                    .into_iter()
                    .map(|s| json!([s.ctl, s.nc, s.code, s.nk]))
                    .collect(),
            ),
        },
        Some("program") => {
            let h = number("h")?;
            let items = sections(d, h, number("size")?).unwrap_or_default();
            Value::Array(program(d, h, &items).unwrap_or_default())
        }
        Some("scan") => {
            let skip: Vec<(i64, i64)> = serde_json::from_value(fields["skip"].clone())?;
            let keep = |h| !skip.iter().any(|&(a, b)| a <= h as i64 && (h as i64) < b);
            let mut groups = Vec::new();
            let mut inspect = |h: usize| {
                if keep(h)
                    && let Some(group) = output(d, h)
                {
                    groups.push(group);
                }
            };
            if let Some(offsets) = fields["offsets"].as_array() {
                for h in offsets {
                    inspect(h.as_u64().context("Bad shader offset")? as usize);
                }
            } else {
                for h in memmem::find_iter(d, MAGIC) {
                    inspect(h);
                }
            }
            Value::Array(groups)
        }
        _ => bail!("Unknown GLSLC reader"),
    };
    Ok((value, Vec::new()))
}
