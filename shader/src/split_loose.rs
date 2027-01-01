//! Loose graphics programs. Verify tables and non-overlap before publishing
//! any slices, retaining the declared order for diagnostics and pairing.
use crate::split_binary::{GFX, Sections, nvn2, pointer, span, sph, stage, word};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::fmt::Write;

fn quoted(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut output = String::from(quote);
    for ch in text.chars() {
        match ch {
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            c if c == quote || c == '\\' => {
                output.push('\\');
                output.push(c);
            }
            c if c.is_control() || (c.is_whitespace() && c != ' ') => {
                let n = c as u32;
                if n <= 255 {
                    write!(output, "\\x{n:02x}").unwrap();
                } else {
                    write!(output, "\\u{n:04x}").unwrap();
                }
            }
            c => output.push(c),
        }
    }
    output.push(quote);
    output
}

fn name<'a>(strings: &'a [u8], off: usize, what: &str) -> Result<&'a str> {
    ensure!(
        off < strings.len(),
        "{what}: string offset {off:#x} lies outside the {:#x}-byte string table",
        strings.len()
    );
    let end = memchr::memchr(0, &strings[off..])
        .with_context(|| format!("{what}: unterminated string at {off:#x}"))?;
    let text = std::str::from_utf8(&strings[off..off + end])
        .map_err(|_| anyhow::anyhow!("{what}: string at {off:#x} is not UTF-8"))?;
    ensure!(
        !text.contains(['\t', '\r', '\n']),
        "{what}: string {} contains a control character that would break the shader map",
        quoted(text)
    );
    Ok(text)
}

struct Entry<'a> {
    name: &'a str,
    function: &'a str,
    uniforms: usize,
    offset: usize,
    size: usize,
    kind: usize,
}

fn dbx(d: &[u8], label: &str) -> Result<Vec<Value>> {
    let source = format!("{label} SHADERS");
    ensure!(
        d.len() >= 13 && d.starts_with(b"SHADERS\0"),
        "{source}: truncated header"
    );
    ensure!(d[8] == 1, "{source}: unsupported endian flag {}", d[8]);
    let n = word(d, 9);
    span(d, 13, n, &format!("{source} string table"))?;
    let strings = &d[13..13 + n];
    let mut at = 13 + n;
    let field = |at: usize, field: &str| -> Result<usize> {
        span(d, at as u128, 4, &format!("{source} {field}"))?;
        Ok(word(d, at))
    };
    let uniforms = field(at, "uniform count")?;
    at += 4;
    let bytes = uniforms * 127;
    ensure!(
        bytes <= d.len() - at,
        "{source}: {uniforms} uniform records ({bytes:#x} bytes at {at:#x}) lie outside the {:#x} bytes there are",
        d.len()
    );
    at += bytes;
    let data_len = field(at, "data length")?;
    at += 4;
    ensure!(
        data_len <= d.len() - at,
        "{source}: {data_len:#x} bytes of shader data at {at:#x} lie outside the {:#x} bytes there are",
        d.len()
    );
    let data_start = at;
    at += data_len;
    let count = field(at, "entry count")?;
    at += 4;
    let bytes = count * 29;
    ensure!(
        at + bytes == d.len(),
        "{source}: {count} entries ({bytes:#x} bytes at {at:#x}) do not end at file size {:#x}",
        d.len()
    );
    let mut entries = Vec::with_capacity(count);
    for (i, rec) in d[at..].as_chunks::<29>().0.iter().enumerate() {
        let item = format!("{source} entry {i}");
        let [a, b, u, n, offset, size] = [0, 4, 8, 12, 16, 20].map(|p| word(rec, p));
        let name0 = name(strings, a, &format!("{item} name"))?;
        let function = name(strings, b, &format!("{item} entry"))?;
        let item = format!("{item} ({name0}:{function})");
        let kind = usize::from(rec[24]);
        ensure!(
            u + n <= uniforms,
            "{item}: uniform range [{u}, {}) lies outside {uniforms} uniforms",
            u + n
        );
        ensure!(kind < 2, "{item}: unsupported shader kind {kind}");
        ensure!(
            size >= 20 && offset + size <= data_len,
            "{item}: blob ({size:#x} bytes at {offset:#x}) lies outside the {data_len:#x}-byte data section"
        );
        entries.push(Entry {
            name: name0,
            function,
            uniforms: n,
            offset,
            size,
            kind,
        });
    }
    let mut ordered: Vec<_> = entries.iter().collect();
    ordered.sort_by_key(|e| (e.offset, e.size));
    let mut cursor = 0;
    for e in ordered {
        ensure!(
            e.offset >= cursor,
            "{source} ({}:{}): shader blob at {:#x} overlaps preceding blob ending at {cursor:#x}",
            e.name,
            e.function,
            e.offset
        );
        cursor = e.offset + e.size;
    }
    let mut rows = Vec::with_capacity(count);
    for (i, e) in entries.into_iter().enumerate() {
        let description = format!("{}:{}", e.name, e.function);
        let item = format!("{source} entry {i} ({description})");
        let base = data_start + e.offset;
        let [nk, nc, n] = [0, 4, 8].map(|p| word(d, base + p));
        ensure!(
            n == e.uniforms,
            "{item}: blob uniform count {n} does not match entry count {}",
            e.uniforms
        );
        let start = 20 + 127 * n;
        ensure!(
            start + nk + nc == e.size,
            "{item}: blob spans ({start:#x} + {nk:#x} + {nc:#x}) do not match entry size {:#x}",
            e.size
        );
        let code = base + start;
        let ctl = code + nk;
        ensure!(
            !nvn2(&d[ctl..ctl + nc]),
            "{item}: unsupported NVN2 control section"
        );
        ensure!(
            nk >= 0x80 && d[code..].starts_with(GFX),
            "{item}: graphics code area ({nk:#x} bytes) missing header or truncated SPH"
        );
        let st = sph(&d[code + 0x30..]);
        let expected = ["vs", "ps"][e.kind];
        ensure!(
            st == Some(expected),
            "{item}: code stage {} does not match entry stage '{expected}'",
            st.map(quoted).unwrap_or_else(|| "None".into())
        );
        let s = Sections { ctl, nc, code, nk };
        s.check(d, expected, &item)?;
        rows.push(s.row(format!("#SHDR#{description}"), expected));
    }
    Ok(rows)
}

fn ycd(d: &[u8], label: &str) -> Result<Value> {
    span(d, 0x28, 24, label)?;
    let index = span(d, pointer(d, 0x28), 16, label)?;
    let payload = pointer(d, 0x30);
    let end = pointer(d, 0x38);
    let [size, words, stride, start] = [0, 4, 8, 12].map(|at| word(d, index + at));
    let table = index + 8 + start;
    let names = table + 2 * size;
    ensure!(
        index >= 0xc0
            && stride == 16
            && start == 8
            && size == words * 4
            && size % 16 == 0
            && names as u128 <= payload
            && payload <= end
            && end == d.len() as u128,
        "{label}: invalid YCD directory"
    );
    let payload = payload as usize;
    let mut rows = Vec::new();
    for pos in (table..names).step_by(32) {
        let [length, rel, bytes, offset] = [4, 12, 16, 28].map(|at| word(d, pos + at));
        let name_at = pos + 8 + rel;
        let at = pos + 24 + offset;
        ensure!(
            names <= name_at
                && length > 0
                && name_at + length < payload
                && d[name_at + length] == 0,
            "{label}: invalid YCD name at entry {pos:#x}"
        );
        let name = &d[name_at..name_at + length];
        let expected = if name.ends_with(b".vert.bin") {
            "vs"
        } else if name.ends_with(b".frag.bin") {
            "ps"
        } else {
            continue;
        };
        let Ok(name) = std::str::from_utf8(name) else {
            return Ok(json!({"utf8":[name_at,length]}));
        };
        let suffix = format!("#{name}#NVN@{at:#x}");
        let source = format!("{label}{suffix}");
        ensure!(
            at >= payload && bytes >= 8 && at + bytes <= d.len(),
            "{source}: invalid YCD shader range"
        );
        let (nc, nk) = (word(d, at), word(d, at + 4));
        ensure!(
            8 + nc + nk == bytes,
            "{source}: inconsistent YCD shader lengths"
        );
        let ctl = at + 8;
        let code = ctl + nc;
        ensure!(
            stage(&d[ctl..code], &d[code..code + nk], true) == Some(expected),
            "{source}: YCD shader stage disagrees with its name"
        );
        let s = Sections { ctl, nc, code, nk };
        s.check(d, expected, &source)?;
        rows.push(s.row(suffix, expected));
    }
    Ok(Value::Array(rows))
}

fn object(d: &[u8], label: &str) -> Result<Vec<Value>> {
    ensure!(d.len() >= 24, "{label}: truncated GLSLCOBJ header");
    let [count, chars] = [0, 4].map(|at| word(d, at));
    let [first, second] = [8, 16].map(|at| pointer(d, at));
    ensure!(
        count == 2
            && chars > 0
            && (24 + chars) as u128 <= first
            && first < second
            && second < d.len() as u128,
        "{label}: invalid GLSLCOBJ stage table"
    );
    ensure!(
        d[23 + chars] == 0,
        "{label}: unterminated GLSLCOBJ program name"
    );
    let (first, second) = (first as usize, second as usize);
    let mut rows = Vec::with_capacity(2);
    let mut last = None;
    for (start, end) in [(first, second), (second, d.len())] {
        let code = start + 16;
        ensure!(
            code <= end,
            "{label}: truncated GLSLCOBJ stage header at {start:#x}"
        );
        let [id, nk, nc, ctl] = [0, 4, 8, 12].map(|at| word(d, start + at));
        ensure!(
            code + nk <= ctl && ctl + nc <= end,
            "{label}: invalid GLSLCOBJ stage bounds at {start:#x}"
        );
        let st = stage(&d[ctl..ctl + nc], &d[code..code + nk], true);
        ensure!(
            st.is_some() && st != last && ["vs", "ps"].get(id).copied() == st,
            "{label}: invalid GLSLCOBJ stage at {start:#x}"
        );
        last = st;
        let st = st.context("Missing GLSLCOBJ stage")?;
        let s = Sections { ctl, nc, code, nk };
        s.check(d, st, &format!("{label}: GLSLCOBJ {st}"))?;
        rows.push(s.row("#var".into(), st));
    }
    Ok(rows)
}

pub(crate) fn run(d: &[u8], fields: &Value) -> Result<(Value, Vec<u8>)> {
    let label = fields["label"].as_str().context("Missing shader label")?;
    let value = match fields["op"].as_str() {
        Some("dbx") => Value::Array(dbx(d, label)?),
        Some("ycd") => ycd(d, label)?,
        Some("object") => Value::Array(object(d, label)?),
        _ => bail!("Unknown loose shader format"),
    };
    Ok((value, Vec::new()))
}
