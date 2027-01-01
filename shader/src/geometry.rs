//! Geometry shader lowering for the host's fixed 144-word vertex record.
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fmt::Write as _,
    fs::OpenOptions,
    io::{Read, Seek, Write},
    os::unix::fs::OpenOptionsExt,
    sync::LazyLock,
};

const WORDS: usize = 144;
const MASK: &str = "dm_gs_viewport_mask";

macro_rules! pattern {
    ($expr:literal) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($expr).unwrap());
        &*RE
    }};
}

fn layout(header: &[u8], topo: Option<u64>) -> Result<Value> {
    let Some(topo @ 0..5) = topo.filter(|_| header.len() >= 20) else {
        bail!("invalid geometry header or input topology");
    };
    let (vertices, output) = if header[3] & 1 != 0 {
        // A passthrough shader emits the non-adjacent input vertices.
        [(1, 1), (2, 6), (2, 6), (3, 7), (3, 7)][topo as usize]
    } else {
        (
            u16::from_le_bytes([header[16], header[17]]) & 4095,
            header[15] & 15,
        )
    };
    let invocations = header[11];
    ensure!(
        matches!(output, 1 | 6 | 7) && vertices > 0 && invocations > 0,
        "invalid geometry output declaration"
    );
    Ok(
        json!({"vertices":vertices, "invocations":invocations, "output":output, "index_stride":vertices * 2}),
    )
}

pub(super) fn output_struct(src: &str) -> Option<&str> {
    pattern!(r"(?s)struct main0_out\s*\{(.*?)\};")
        .captures(src)?
        .get(1)
        .map(|m| m.as_str())
}

fn closing(text: &str, start: usize, open: u8, close: u8) -> Option<usize> {
    let mut depth = 1;
    for (i, &byte) in text.as_bytes().iter().enumerate().skip(start) {
        if byte == open {
            depth += 1;
        } else if byte == close {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
    }
    None
}

fn reader(src: &str) -> Result<String> {
    if !src.contains("gl_ViewportMask") {
        return Ok(src.into());
    }
    let store = pattern!(
        r"\bspvArrayCopyFromStackToStack\(\s*gl_ViewportMask\s*,\s*as_type<int>\((\w+)\)(?:\.elements)?\s*\);"
    );
    let mut count = 0;
    let lower = store.replace_all(src, |captures: &regex::Captures<'_>| {
        count += 1;
        format!("{MASK} = as_type<uint>({});", &captures[1])
    });
    // A well-typed SPIR-V reader stores the scalar at element zero of
    // ViewportMaskNV. SPIRV-Cross can forward the load from the reader's
    // storage buffer or materialize it as a temporary in debug mode.
    let element = pattern!(
        r"\bgl_ViewportMask\[0\] = (?:as_type<int>\((\w+|\(\*spvDescriptorSet0\.vb_input\)\._m0\[_[0-9]+(?: \+ [0-9]+)?\])\)|(_[0-9]+));"
    );
    let lower = element.replace_all(&lower, |captures: &regex::Captures<'_>| {
        count += 1;
        let value = captures.get(1).or_else(|| captures.get(2)).unwrap();
        format!("{MASK} = as_type<uint>({});", value.as_str())
    });
    ensure!(
        count != 0 && !lower.contains("gl_ViewportMask") && !src.contains(MASK),
        "geometry reader: unsupported viewport-mask expression"
    );
    let missing = "geometry reader: missing vertex position or entry";
    let pos = pattern!(r"\bfloat4 (\w+) \[\[position(?:, invariant)?\]\];")
        .captures(output_struct(&lower).context(missing)?)
        .context(missing)?;
    let begin = pattern!(r"\bvertex\s+main0_out\s+main0\s*\([^{}]*\)\s*\{")
        .find(&lower)
        .context(missing)?
        .end();
    let end =
        closing(&lower, begin, b'{', b'}').context("geometry reader: unterminated vertex entry")?;
    let body = &lower[begin..end];
    ensure!(
        body.matches(MASK).count() == count && body.contains("return out;"),
        "geometry reader: viewport mask outside the vertex entry"
    );
    let cull = format!(
        "{{ if (({MASK} & 1u) == 0u) out.{} = float4(2.0, 0.0, 0.0, 1.0); return out; }}",
        &pos[1]
    );
    Ok(format!(
        "{}\n    uint {MASK} = 1u;{}{}",
        &lower[..begin],
        body.replace("return out;", &cull),
        &lower[end..]
    ))
}

// Preserve first insertion order, but the last assignment wins (a clip
// distance can be both a built-in and a varying in SPIRV-Cross output).
pub(super) fn output_words(src: &str) -> Result<Vec<(usize, String)>> {
    let body = output_struct(src).context("geometry capture: missing output struct")?;
    let mut stores: Vec<(usize, String)> = Vec::new();
    let mut index = [usize::MAX; WORDS];
    let mut put = |word: usize, expr: String| {
        if index[word] == usize::MAX {
            index[word] = stores.len();
            stores.push((word, expr));
        } else {
            stores[index[word]].1 = expr;
        }
    };
    for line in body.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let vec4 = if let Some(c) =
            pattern!(r"^(?:float4|uint4|int4) (\w+) \[\[user\(locn([0-9]+)\)\]\];$").captures(line)
        {
            let n = c[2].parse::<usize>().unwrap_or(usize::MAX);
            ensure!(n < 32, "geometry capture: attribute outside Maxwell map");
            Some((16 + n * 4, c))
        } else {
            pattern!(r"^float4 (\w+) \[\[position(?:, invariant)?\]\];$")
                .captures(line)
                .map(|c| (0, c))
        };
        if let Some((first, c)) = vec4 {
            for (i, component) in "xyzw".chars().enumerate() {
                put(first + i, format!("out.{}.{component}", &c[1]));
            }
        } else if let Some(c) = pattern!(r"^(?:float|uint|int) (\w+) \[\[(point_size|render_target_array_index|viewport_array_index)\]\];$").captures(line) {
            let word = match &c[2] {
                "point_size" => 4,
                "render_target_array_index" => 13,
                _ => 14,
            };
            put(word, format!("out.{}", &c[1]));
        } else if let Some(c) = pattern!(r"^float (\w+)(?:\[([0-9]+)\])? \[\[clip_distance\]\](?: \[([0-9]+)\])?;$").captures(line)
            && let Some(n @ 0..=8) = c.get(2).or_else(|| c.get(3)).and_then(|s| s.as_str().parse::<usize>().ok()) {
            for i in 0..n { put(5 + i, format!("out.{}[{i}]", &c[1])); }
        } else if let Some(c) = pattern!(r"^float (\w+) \[\[user\(clip([0-9])\)\]\];$").captures(line) {
            put(5 + usize::from(c[2].as_bytes()[0] - b'0'), format!("out.{}", &c[1]));
        } else {
            bail!("geometry capture: unknown output {line}");
        }
    }
    Ok(stores)
}

fn capture(src: &str, header: &str, prologue: &str) -> Result<String> {
    let entry = pattern!(r"(?s)\bvertex main0_out main0\((.*?)\)\s*\{")
        .captures(src)
        .context("geometry capture: missing main0 vertex entry")?;
    let body = &src[entry.get(0).unwrap().end()..];
    ensure!(
        body.trim_end().ends_with('}'),
        "geometry capture: unexpected function ending"
    );
    let mut params = entry[1].to_owned();
    let mut aliases = String::new();
    for (semantic, name, re) in [
        (
            "vertex_id",
            "dm_vid",
            pattern!(r"uint (\w+) \[\[vertex_id\]\]"),
        ),
        (
            "instance_id",
            "dm_iid",
            pattern!(r"uint (\w+) \[\[instance_id\]\]"),
        ),
    ] {
        if let Some(c) = re.captures(&params) {
            if &c[1] != name {
                writeln!(aliases, "    uint {name} = {};", &c[1])?;
            }
        } else {
            if !params.is_empty() {
                params.push_str(", ");
            }
            write!(params, "uint {name} [[{semantic}]]")?;
        }
    }
    let mut words: [Option<String>; WORDS] = std::array::from_fn(|_| None);
    for (i, expr) in output_words(src)? {
        words[i] = Some(expr);
    }
    ensure!(
        body.contains("return out;"),
        "geometry capture: missing return"
    );
    let mut stores = String::with_capacity(WORDS * 37);
    stores.push_str("{ ");
    for (i, word) in words.iter().enumerate() {
        write!(stores, "dm_cw(dm_gs, dm_p, {i}, ")?;
        if let Some(expr) = word {
            write!(stores, "as_type<uint>({expr})")?;
        } else if matches!(i, 3 | 4) || (i >= 19 && i % 4 == 3) {
            stores.push_str("0x3f800000u");
        } else {
            stores.push_str("0u");
        }
        stores.push_str("); ");
    }
    stores.push_str("return; }");
    Ok(format!(
        "{header}vertex void main0_gs({params}, constant dm_geometry_capture& dm_gs [[buffer(13)]])\n{{\n{aliases}{prologue}{}",
        body.replace("return out;", &stores)
    ))
}

fn topology(src: &str) -> Result<String> {
    let decl = "texture_buffer<float> trb_data";
    ensure!(
        src.contains(decl) && src.contains("trb_data [[id("),
        "missing geometry topology buffer"
    );
    let mut src = src.replace(decl, "device const uint* trb_data");
    let mut at = 0;
    while let Some(m) = pattern!(r"(?:spvDescriptorSet0\.)?trb_data\.read\(").find_at(&src, at) {
        let end = closing(&src, m.end(), b'(', b')').context("unexpected topology read")?;
        ensure!(src[end + 1..].starts_with(".x"), "unexpected topology read");
        let table = &src[m.start()..m.end() - ".read(".len()];
        let replacement = format!("as_type<float>({table}[");
        at = m.start() + replacement.len();
        let range = m.range();
        src.replace_range(end..end + 3, "])");
        src.replace_range(range, &replacement);
    }
    Ok(src)
}

fn capture_input(src: &str) -> Result<String> {
    if !src.contains("vertex_output") {
        return Ok(src.into());
    }
    let declaration = pattern!(r"\bdevice (\w+)\* vertex_output\b");
    ensure!(
        declaration.find_iter(src).take(2).count() == 1,
        "unknown geometry capture-input declaration"
    );
    Ok(declaration
        .replace(src, "device volatile $1* vertex_output")
        .into_owned())
}

// SPIR-V OpDecorate records can occur in either order. Record byte offsets and
// validate the complete module before issuing any write to its open handle.
fn flatten(path: &str) -> Result<()> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    ensure!(file.metadata()?.is_file(), "Expected a regular SPIR-V file");
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    ensure!(bytes.len().is_multiple_of(4), "invalid SPIR-V instruction");
    let word = |i| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
    let mut sets = HashMap::new();
    let mut bindings = HashMap::new();
    let mut i = 20;
    while i < bytes.len() {
        let inst = word(i);
        let n = (inst >> 16) as usize;
        ensure!(
            n != 0 && n * 4 <= bytes.len() - i,
            "invalid SPIR-V instruction"
        );
        if n == 4 && inst as u16 == 71 {
            match word(i + 8) {
                34 => {
                    sets.insert(word(i + 4), (word(i + 12), i + 12));
                }
                33 => {
                    bindings.insert(word(i + 4), i + 12);
                }
                _ => (),
            }
        }
        i += n * 4;
    }
    for (id, (set, loc)) in sets {
        if set == 0 {
            continue;
        }
        let error = "unknown geometry auxiliary descriptor set";
        let shift = match set {
            1 => 10000,
            2 => 11000,
            _ => bail!("{error}"),
        };
        let &binding = bindings.get(&id).context(error)?;
        let value = u32::from_le_bytes(bytes[binding..binding + 4].try_into().unwrap());
        let next = value
            .checked_add(shift)
            .context("geometry binding overflow")?;
        bytes[binding..binding + 4].copy_from_slice(&next.to_le_bytes());
        bytes[loc..loc + 4].fill(0);
    }
    file.rewind()?;
    file.write_all(&bytes)?;
    Ok(())
}

fn definition(line: &str) -> Option<(&str, &str)> {
    let m = pattern!(r"^\s*(?:int|uint|float|bool) (_[0-9]+) = (.+);$").captures(line)?;
    Some((m.get(1)?.as_str(), m.get(2)?.as_str()))
}

type Definitions<'a> = HashMap<&'a str, (usize, &'a str)>;

// Recognize only unambiguous record addressing, never computed indexing.
// Return the record variable, the original vertex index and the word number.
fn offset<'a>(
    defs: &Definitions<'a>,
    name: &'a str,
    stride: usize,
) -> Option<(&'a str, &'a str, usize)> {
    let expr = defs.get(name)?.1;
    let (record, word) = match expr.split_once(" + ") {
        // Rust's integer parser also accepts an explicit plus. Only accept
        // offsets the substitution below will actually renumber.
        Some((base, k)) if !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()) => {
            (base, k.parse::<usize>().ok()?)
        }
        Some(_) => return None,
        None => (name, 0),
    };
    let (index, factor) = defs.get(record)?.1.split_once(" * ")?;
    (pattern!(r"^_[0-9]+$").is_match(index) && factor == stride.to_string())
        .then_some((record, index, word))
}

// Drop the pure definitions that become unused after removing full-record
// stores. Arrays can be treated per element only if every access is literal.
fn dead(lines: &[String]) -> Result<Vec<bool>> {
    let decl = pattern!(r"^\s*spvUnsafeArray<\w+, [0-9]+> (_[0-9]+);$");
    let mut literal: HashSet<_> = lines
        .iter()
        .filter_map(|ln| Some(decl.captures(ln)?.get(1)?.as_str()))
        .collect();
    for line in lines.iter().filter(|ln| !decl.is_match(ln)) {
        for name in pattern!(r"\b_[0-9]+\b(?:\[[0-9]+\])?").find_iter(line) {
            literal.remove(name.as_str());
        }
    }
    let body = lines
        .iter()
        .position(|l| l.starts_with("kernel void main0("))
        .context("lean geometry: no kernel entry")?;
    let effects = pattern!(r"atomic|Subgroup|simd_|\+\+|--|[^=!<>]=[^=]");
    let mut writers: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut uses: HashMap<&str, usize> = HashMap::new();
    let mut inputs = vec![Vec::new(); lines.len()];
    for (i, line) in lines.iter().enumerate().skip(body + 1) {
        let mut rhs = line.as_str();
        if let Some((target, expr)) = definition(line).filter(|(_, v)| !effects.is_match(v)) {
            writers.entry(target).or_default().push(i);
            rhs = expr;
        } else if let Some(m) = pattern!(r"^\s*((_[0-9]+)\[[0-9]+\]) = (.+);$").captures(line)
            && literal.contains(&m[2])
            && !effects.is_match(&m[3])
        {
            writers
                .entry(m.get(1).unwrap().as_str())
                .or_default()
                .push(i);
            rhs = m.get(3).unwrap().as_str();
        }
        for m in pattern!(r"_[0-9]+(?:\[[0-9]+\])?").find_iter(rhs) {
            let token = m.as_str();
            if !literal.contains(token) {
                *uses.entry(token).or_default() += 1;
                inputs[i].push(token);
            }
        }
    }
    let mut queue: Vec<usize> = writers
        .iter()
        .filter(|(name, _)| !uses.contains_key(*name))
        .flat_map(|(_, list)| list.iter().copied())
        .collect();
    let mut removed = vec![false; lines.len()];
    while let Some(i) = queue.pop() {
        if std::mem::replace(&mut removed[i], true) {
            continue;
        }
        for &name in &inputs[i] {
            let count = uses.get_mut(name).unwrap();
            *count -= 1;
            if *count == 0
                && let Some(list) = writers.get(name)
            {
                queue.extend(list);
            }
        }
    }
    Ok(removed)
}

fn lean(src: &str, stride: usize) -> Result<Value> {
    let mut lines = Vec::new();
    let mut defs = Definitions::new();
    for (i, line) in src.split('\n').enumerate() {
        if let Some((name, expr)) = definition(line) {
            defs.entry(name).or_insert((i, expr));
        }
        lines.push(line.to_owned());
    }

    let stores =
        pattern!(r"^\s*\(\*spvDescriptorSet0\.geometry_vb_output\)\._m0\[(_[0-9]+)\] = _[0-9]+;$");
    let mut kept = false;
    for i in 0..lines.len() {
        let ln = &lines[i];
        if !ln.contains("geometry_vb_output") || ln.trim_start().starts_with("device ") {
            continue;
        }
        let error = "lean geometry: unknown output store";
        let store = stores.captures(ln).context(error)?;
        let name = &store[1];
        let (_, vertex, word) = offset(&defs, name, stride).context(error)?;
        if word != 5 {
            lines[i].clear();
        } else {
            let j = defs[name].0;
            let (left, _) = lines[j].split_once("= ").context(error)?;
            lines[j] = format!("{left}= {vertex};");
            kept = true;
        }
    }
    ensure!(kept, "lean geometry: no viewport mask store");
    let dead = dead(&lines)?;
    for (line, drop) in lines.iter_mut().zip(dead) {
        if drop {
            line.clear();
        }
    }

    let text = lines.join("\n");
    let read = pattern!(r"= \(\*spvDescriptorSet0\.vertex_output\)\._m0\[(_[0-9]+)\];");
    let mut found = Vec::new();
    let mut reads = BTreeSet::new();
    let mut bases: HashMap<&str, usize> = HashMap::new();
    for m in read.captures_iter(&text) {
        let name = m.get(1).unwrap().as_str();
        let (record, _, word) =
            offset(&defs, name, WORDS).context("lean geometry: computed capture read")?;
        reads.insert(word);
        found.push((name, record, word));
        *bases.entry(record).or_insert(1) += 1;
    }
    ensure!(
        text.matches("vertex_output").count() == found.len() + 1,
        "lean geometry: unknown capture read"
    );
    // The base may be used by its own definition and these reads only. Scan
    // the source once for all bases, even on very large translated shaders.
    for var in pattern!(r"\b_[0-9]+\b").find_iter(&text) {
        if let Some(allowed) = bases.get_mut(var.as_str()) {
            *allowed = allowed
                .checked_sub(1)
                .context("lean geometry: record base used elsewhere")?;
        }
    }
    let reads: Vec<_> = reads.into_iter().collect();
    for (name, base, word) in found {
        if name != base {
            let line = &mut lines[defs[name].0];
            let slot = reads.binary_search(&word).unwrap();
            *line = pattern!(r"\+ [0-9]+;$")
                .replace(line, format!("+ {slot};"))
                .into_owned();
        }
    }
    for name in bases.keys() {
        let line = &mut lines[defs[name].0];
        if let Some(lhs) = line.strip_suffix("* 144;") {
            *line = format!("{lhs}* {};", reads.len().max(1));
        }
    }
    Ok(json!([lines.join("\n"), reads]))
}

pub(crate) fn run(action: &str, req: &Value) -> Result<Value> {
    let string = |k: &str| {
        req[k]
            .as_str()
            .with_context(|| format!("Missing geometry {k}"))
    };
    let src = || string("src");
    match action {
        "layout" => layout(
            &serde_json::from_value::<Vec<u8>>(req["header"].clone())?,
            req["topology"].as_u64(),
        ),
        "passthrough" => Ok(json!(req["header"][3].as_u64().is_some_and(|b| b & 1 != 0))),
        "reader" => Ok(Value::String(reader(src()?)?)),
        "capture" => Ok(Value::String(capture(
            src()?,
            string("header")?,
            string("prologue")?,
        )?)),
        "words" => Ok(json!(output_words(src()?)?)),
        "topology" => Ok(Value::String(topology(src()?)?)),
        "input" => Ok(Value::String(capture_input(src()?)?)),
        "flatten" => {
            flatten(string("path")?)?;
            Ok(Value::Null)
        }
        "lean" => lean(
            src()?,
            req["stride"].as_u64().context("Missing geometry stride")? as usize,
        ),
        _ => bail!("Unknown geometry operation {action}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_viewport_mask_elements_are_lowered_in_the_vertex_entry() -> Result<()> {
        for i in 0..256 {
            let value = match i % 3 {
                0 => format!("(*spvDescriptorSet0.vb_input)._m0[_{i} + {}]", 5 + i % 11),
                _ => format!("_{i}"),
            };
            let rhs = if i % 3 == 2 {
                value.clone()
            } else {
                format!("as_type<int>({value})")
            };
            let src = format!(
                "struct main0_out {{ float4 p{i} [[position]]; }};\nvertex main0_out main0() {{\n    main0_out out = {{}};\n    gl_ViewportMask[0] = {rhs};\n    return out;\n}}"
            );
            let result = reader(&src)?;
            assert!(result.contains(&format!("{MASK} = as_type<uint>({value});")));
            assert!(result.contains(&format!("out.p{i} = float4(2.0, 0.0, 0.0, 1.0)")));
            assert!(!result.contains("gl_ViewportMask"));
            assert!(reader(&src.replace("Mask[0]", "Mask[1]")).is_err());
            assert!(reader(&src.replace("Mask[0]", "Mask[i]")).is_err());
        }
        Ok(())
    }

    #[test]
    fn duplicate_clip_outputs_keep_last_value_and_insertion_order() -> Result<()> {
        let src =
            "struct main0_out {\nfloat cd[2] [[clip_distance]];\nfloat x [[user(clip0)]];\n};";
        assert_eq!(
            output_words(src)?,
            [(5, "out.x".to_string()), (6, "out.cd[1]".to_string())]
        );
        Ok(())
    }

    #[test]
    fn retain_atomic_side_effects_during_elimination() -> Result<()> {
        let lines = [
            "kernel void main0() {",
            "int _4 = 0;",
            "int _8 = _4;",
            "uint _7 = atomic_load(_1);",
            "}",
        ]
        .map(str::to_owned);
        assert_eq!(dead(&lines)?, [false, true, true, false, false]);
        Ok(())
    }
}
