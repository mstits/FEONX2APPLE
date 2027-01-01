//! Unity's serialized-file tables and NVN program layouts. The caller owns
//! shared type-tree objects, decompressed segments and program bytes.
//! Adapted from nxnative unityfs.py and shader_split.py (MIT).
use crate::split_binary::{CTL, Sections, check_rt, nvn2, span, stage, word};
use anyhow::{Context, Result, bail, ensure};
use memchr::{memchr, memmem};
use serde_json::{Value, json};
use std::collections::HashSet;

const COMMON: &[u8] = b"AABB\0AnimationClip\0AnimationCurve\0";
const LEGACY_STAGES: [&str; 6] = ["vs", "ps", "gs", "hs", "ds", "cs"];

fn common_strings(data: &[u8]) -> Result<Value> {
    let start = memmem::find(data, COMMON)
        .context("no Unity common string table in main (AABB\\0AnimationClip...)")?;
    let mut strings = Vec::new();
    let mut at = start;
    loop {
        let len = memchr(0, &data[at..]).context("subsection not found")?;
        let bytes = &data[at..at + len];
        if len == 0 || !bytes.iter().all(|b| (32..127).contains(b)) {
            break;
        }
        strings.push(json!([at - start, std::str::from_utf8(bytes)?]));
        at += len + 1;
    }
    Ok(Value::Array(strings))
}

// Keep struct.error distinct from the unsupported-version ValueError. Read
// fields only after a checked range, never reserve based on a file count.
struct Cursor<'a> {
    d: &'a [u8],
    p: usize,
    little: bool,
}
impl<'a> Cursor<'a> {
    fn take(&mut self, size: usize) -> Result<&'a [u8]> {
        let end = self.p.saturating_add(size);
        ensure!(
            end <= self.d.len(),
            "struct.error: unpack_from requires a buffer of at least {end} bytes for unpacking {size} bytes at offset {} (actual buffer size is {})",
            self.p,
            self.d.len()
        );
        let bytes = &self.d[self.p..end];
        self.p = end;
        Ok(bytes)
    }

    fn align(&mut self) {
        self.p = self.p.saturating_add(3) & !3;
    }
    fn number(&self, b: &[u8]) -> i32 {
        let bytes = b[..4].try_into().unwrap();
        if self.little {
            i32::from_le_bytes(bytes)
        } else {
            i32::from_be_bytes(bytes)
        }
    }
    fn int(&mut self) -> Result<i32> {
        let b = self.take(4)?;
        Ok(self.number(b))
    }
    fn long(&mut self) -> Result<i64> {
        let b = self.take(8)?.try_into().unwrap();
        Ok(if self.little {
            i64::from_le_bytes(b)
        } else {
            i64::from_be_bytes(b)
        })
    }
    fn string_range(&mut self) -> Result<[usize; 2]> {
        let length = self.int()?;
        let start = self.p;
        self.p = self.p.saturating_add_signed(length as isize);
        let range = [start.min(self.d.len()), self.p.min(self.d.len())];
        self.align();
        Ok(range)
    }
    fn strings(&mut self) -> Result<Vec<String>> {
        let mut result = Vec::new();
        for _ in 0..self.int()? {
            let [a, b] = self.string_range()?;
            result.push(String::from_utf8_lossy(&self.d[a..b.max(a)]).into_owned());
        }
        Ok(result)
    }
}

fn subprogram(d: &[u8]) -> Result<Value> {
    let mut cursor = Cursor {
        d,
        p: 0,
        little: true,
    };
    let (ver, kind) = (cursor.int()?, cursor.int()?);
    cursor.p = if ver >= 201608170 { 24 } else { 20 };
    let keywords = cursor.strings()?;
    let local = if (201806140..202012090).contains(&ver) {
        cursor.strings()?
    } else {
        vec![]
    };
    let [a, b] = cursor.string_range()?;
    Ok(json!([ver, kind, keywords, local, a, b, cursor.p]))
}

fn serialized(d: &[u8]) -> bool {
    if d.len() < 48 || d[16] > 1 {
        return false;
    }
    let be = |i| u32::from_be_bytes(d[i..i + 4].try_into().unwrap()) as i64;
    let wide = |i| i64::from_be_bytes(d[i..i + 8].try_into().unwrap());
    let (metadata, size, start) = match be(8) {
        17..=21 => (be(0), be(4), be(12)),
        22 => (be(20), wide(24), wide(32)),
        _ => return false,
    };
    size == d.len() as i64 && (1..size).contains(&metadata) && start <= size
}

// Local strings live in the adjacent buffer. High-bit offsets point to
// strings in the shared table already held by the worker.
fn type_string(buf: &[u8], offset: i32) -> Result<Value> {
    if offset < 0 {
        return Ok(json!(offset & i32::MAX));
    }
    let rest = buf.get(offset as usize..).context("subsection not found")?;
    let len = memchr(0, rest).context("subsection not found")?;
    Ok(json!(String::from_utf8_lossy(&rest[..len])))
}

fn nodes(r: &mut Cursor<'_>, version: i32) -> Result<Value> {
    let (count, bytes) = (r.int()?, r.int()?);
    let width = if version >= 19 { 32 } else { 24 };
    let offset = r.p;
    for _ in 0..count {
        r.take(width)?;
    }
    let raw = &r.d[offset..r.p];
    let start = r.p;
    r.p = r.p.saturating_add_signed(bytes as isize);
    let buf = r.d.get(start..r.p.min(r.d.len())).unwrap_or_default();
    let mut result = Vec::new();
    for row in raw.chunks_exact(width) {
        let ty = type_string(buf, r.number(&row[4..]))?;
        let name = type_string(buf, r.number(&row[8..]))?;
        result.push(json!([
            row[2],
            ty,
            name,
            r.number(&row[12..]),
            r.number(&row[20..])
        ]));
    }
    if version >= 21 {
        let deps = r.int()?;
        r.p = r.p.saturating_add_signed(4 * deps as isize);
    }
    Ok(Value::Array(result))
}

fn text_asset(data: &[u8], little: bool, base: i128, size: usize, pid: i64) -> Option<Value> {
    let base = usize::try_from(base).ok()?;
    let mut d = data.get(base..)?;
    d = &d[..d.len().min(size)];
    let mut r = Cursor { d, p: 0, little };
    let name = usize::try_from(r.int().ok()?).ok()?;
    let name = String::from_utf8_lossy(r.take(name).ok()?);
    r.align();
    let script = usize::try_from(r.int().ok()?).ok()?;
    let a = base + r.p;
    r.take(script).ok()?;
    Some(json!([pid, name, a, a + script]))
}

fn tables(d: &[u8], text: bool) -> Result<Value> {
    let mut r = Cursor {
        d,
        p: 0,
        little: false,
    };
    let header = r.take(16)?;
    let version = u32::from_be_bytes(header[8..12].try_into()?);
    ensure!(
        (17..=22).contains(&version),
        "serialized file format {version} is not supported"
    );
    let little = *d.get(16).context("IndexError: index out of range")? == 0;
    r.p = 20;
    let start = if version == 22 {
        let extended = r.take(28)?;
        i64::from_be_bytes(extended[12..20].try_into()?)
    } else {
        u32::from_be_bytes(header[12..16].try_into()?) as i64
    };
    r.little = little;
    r.p += d
        .get(r.p..)
        .and_then(|tail| memchr(0, tail))
        .context("subsection not found")?
        + 1;
    r.take(4)?;
    let has_tree = r.take(1)?[0] != 0;
    let mut classes = Vec::new();
    let mut types = Vec::new();
    for _ in 0..r.int()? {
        let class = r.int()?;
        r.take(1)?;
        r.take(2)?;
        if class == 114 {
            r.p += 16;
        }
        let hash = r.p;
        r.p += 16;
        let tree = if has_tree {
            nodes(&mut r, version as i32)?
        } else {
            Value::Null
        };
        classes.push(class);
        if !text {
            types.push(json!([class, hash, tree]));
        }
    }
    let mut objects = Vec::new();
    for _ in 0..r.int()? {
        r.align();
        let pid = r.long()?;
        let pos = if version >= 22 {
            r.long()?
        } else {
            i64::from(r.int()? as u32)
        };
        let size = r.int()? as u32;
        let index = r.int()?;
        if text {
            let slot = if index < 0 {
                classes.len() as i64 + i64::from(index)
            } else {
                i64::from(index)
            };
            let class = classes
                .get(slot as usize)
                .context("IndexError: list index out of range")?;
            if *class == 49
                && let Some(row) = text_asset(
                    d,
                    little,
                    i128::from(start) + i128::from(pos),
                    size as usize,
                    pid,
                )
            {
                objects.push(row);
            }
        } else {
            objects.push(json!([pid, pos, size, index]));
        }
    }
    Ok(if text {
        Value::Array(objects)
    } else {
        Value::Array(vec![
            json!(little),
            json!(start),
            Value::Array(types),
            Value::Array(objects),
        ])
    })
}

fn index(d: &[u8], fields: &Value) -> Result<Value> {
    let only = fields["only"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_u64).collect::<HashSet<_>>());
    let width = if fields["legacy"] == true { 8 } else { 12 };
    let mut r = Cursor {
        d,
        p: 0,
        little: true,
    };
    let mut rows = Vec::new();
    for k in 0..u64::from(r.int()? as u32) {
        let row = r.take(width)?;
        if only.as_ref().is_none_or(|mask| mask.contains(&k)) {
            let (start, len) = (word(row, 0), word(row, 4));
            let segment = if width == 12 { word(row, 8) } else { 0 };
            rows.push(json!([k, segment, start, start + len]));
        }
    }
    Ok(Value::Array(rows))
}

fn program(d: &[u8], fields: &Value) -> Result<Value> {
    let label = fields["label"].as_str().context("Missing program label")?;
    let ampere = fields["nvn2"] == true;
    let legacy = !ampere && d.get(16..20) == Some(CTL);
    let (count, header) = if legacy {
        (1, 16)
    } else if ampere {
        (9, 148)
    } else {
        (6, 96)
    };
    span(d, 0, header, label)?;
    let mut end = header;
    let mut rows = Vec::new();
    for i in 0..count {
        let (offset, nc, nk) = if legacy {
            (0, word(d, 8) as i32, word(d, 12) as i32)
        } else {
            [1, 2, 3]
                .map(|slot| word(d, 4 * (count * slot + i)) as i32)
                .into()
        };
        if offset == -1 {
            continue;
        }
        let range_end = header as i64 + i64::from(offset) + i64::from(nc) + i64::from(nk);
        let valid = offset >= 0 && nc >= 0 && nk >= 0 && range_end <= d.len() as i64;
        let stage_name = if legacy {
            let st = fields["stage"].as_str().with_context(|| {
                format!("{label}: pre-2019.3 subprogram whose stage is not in m_ParsedForm")
            })?;
            ensure!(
                range_end <= d.len() as i64,
                "{label} {st}: block out of bounds"
            );
            ensure!(nc >= 0, "{label} {st}: bad control section");
            st
        } else {
            ensure!(valid, "{label}: stage {i} block out of bounds");
            LEGACY_STAGES.get(i).copied().unwrap_or_default()
        };
        let c = header + offset as usize;
        let code = (c + nc as usize).min(d.len());
        let parts = Sections {
            ctl: c,
            nc: code - c,
            code,
            nk: (range_end.max(0) as usize).saturating_sub(code),
        };
        let ctl = &d[c..code];
        let st = if ampere {
            nvn2(ctl)
                .then(|| stage(ctl, &d[code..code + parts.nk], false))
                .flatten()
                .with_context(|| format!("{label}: stage {i} has no valid NVN2 stage header"))?
        } else {
            stage_name
        };
        let source = format!("{label} {st}");
        if st == "rt" {
            check_rt(ctl, parts.nk, &source)?;
        }
        parts.check(d, st, &source)?;
        rows.push(json!([st, c, code, code + parts.nk]));
        end = end.max(code + parts.nk);
    }
    if end != d.len() {
        let what = if legacy {
            "control section + code area end"
        } else {
            "the stage blocks end"
        };
        bail!(
            "{label}: program code is {:#x} bytes, but {what} at {end:#x}",
            d.len()
        );
    }
    Ok(Value::Array(rows))
}

pub(crate) fn run(d: &[u8], fields: &Value) -> Result<(Value, Vec<u8>)> {
    let value = match fields["op"].as_str() {
        Some("common") => common_strings(d)?,
        Some("serialized") => json!(serialized(d)),
        Some("tables") => tables(d, false)?,
        Some("text") => tables(d, true)?,
        Some("index") => index(d, fields)?,
        Some("subprogram") => subprogram(d)?,
        Some("program") => program(d, fields)?,
        _ => bail!("Unknown Unity reader"),
    };
    Ok((value, Vec::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_metadata_and_truncated_tables() {
        for n in 0..300 {
            let mut d = vec![0xff; n];
            if n >= 12 {
                d[8..12].copy_from_slice(&(17u32 + n as u32 % 6).to_be_bytes());
            }
            assert!(tables(&d, false).is_err());
            assert!(tables(&d, true).is_err());
            assert!(index(&d, &json!({})).is_err());
            assert!(!serialized(&d));
        }
    }

    #[test]
    fn handles_missing_and_empty_stages() -> Result<()> {
        for (count, size) in [(6, 96), (9, 148)] {
            let mut d = vec![0; size];
            d[4 * count..8 * count].fill(0xff);
            let fields = json!({"label":"demo", "nvn2":count==9});
            assert_eq!(program(&d, &fields)?, json!([]));
            d[4 * count] = 0xfe;
            assert!(program(&d, &fields).is_err());
        }
        Ok(())
    }
}
