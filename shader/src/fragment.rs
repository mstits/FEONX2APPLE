// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Exact MSL rewrites for filtered border colours and fragment depth comparisons.
//! The worker supplies the current ABI constants and pinned Metal helper bodies.
use crate::side;
use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write,
    sync::LazyLock,
};

fn text<'a>(args: &'a Value, name: &str) -> Result<&'a str> {
    args[name]
        .as_str()
        .with_context(|| format!("Missing fragment input {name}"))
}

static DESCRIPTORS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)struct spvDescriptorSetBuffer0\s*\{(.*?)\};").unwrap());
static MEMBER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^\s*(.+?)\s+(\w+)\s*\[\[id\((\d+)\)(?:\s*,\s*\w+\(\d+\))*\]\];").unwrap()
});
static TEXTURE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:texture|depth)\w*<float(?:,.*)?>$").unwrap());
static ARRAY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^array<.*,\s*(\d+)>$").unwrap());
static SAMPLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"spvDescriptorSet0\.(\w+)\.sample\(spvDescriptorSet0\.(\w+), ").unwrap()
});

fn border(msl: &str, args: &Value) -> Result<Value> {
    let Some(descriptors) = DESCRIPTORS.captures(msl) else {
        return Ok(Value::Null);
    };
    let body = descriptors.get(1).unwrap();
    let mut samplers = Vec::new();
    let mut floats = HashSet::new();
    let mut first_free = 0u64;
    for member in MEMBER.captures_iter(body.as_str()) {
        let (_, [ty, name, id]) = member.extract();
        let ty = ty.trim();
        if ty == "sampler" {
            samplers.push(name);
        } else if TEXTURE.is_match(ty) {
            floats.insert(name);
        }
        // A descriptor array occupies an entire interval of Metal IDs.
        let width = ARRAY.captures(ty).map_or(Ok(1), |m| m[1].parse::<u64>())?;
        let next = id
            .parse::<u64>()?
            .checked_add(width)
            .context("Descriptor ID overflow")?;
        first_free = first_free.max(next);
    }
    if samplers.is_empty() || floats.is_empty() {
        return Ok(Value::Null);
    }
    let mut used = HashSet::new();
    let mut calls = Vec::new();
    for call in SAMPLE.captures_iter(msl) {
        let range = call.get(0).unwrap().range();
        let (_, [texture, sampler]) = call.extract();
        if floats.contains(texture) {
            used.insert(sampler);
            calls.push((range, texture, sampler));
        }
    }
    let cap = args["samplers"]
        .as_u64()
        .context("Missing border sampler count")? as usize;
    let mut bits = HashMap::new();
    let mut ordered = Vec::new();
    for (index, sampler) in samplers
        .into_iter()
        .filter(|s| used.contains(s))
        .take(cap)
        .enumerate()
    {
        if bits.insert(sampler, index).is_none() {
            ordered.push(sampler);
        }
    }
    if ordered.is_empty() {
        return Ok(Value::Null);
    }
    let twin = text(args, "twin")?;
    let block = text(args, "member")?;
    let mut extra = String::new();
    if !msl[..body.end()].ends_with('\n') {
        extra.push('\n')
    }
    for name in ordered {
        let id = first_free
            .checked_add(bits[name] as u64)
            .context("Sampler ID overflow")?;
        writeln!(extra, "    sampler {name}{twin} [[id({id})]];")?;
    }
    let id = first_free
        .checked_add(bits.len() as u64)
        .context("Border ID overflow")?;
    writeln!(extra, "    constant dm_border_t* {block} [[id({id})]];")?;
    let mut result = msl.to_owned();
    result.insert_str(body.end(), &extra);

    // Process inner samples first. When an outer call copies its arguments
    // to the twin sampler, it must copy the already corrected nested sample.
    for (at, texture, sampler) in calls.into_iter().rev() {
        let Some(index) = bits.get(sampler) else {
            continue;
        };
        let shift = usize::from(at.start >= body.end()) * extra.len();
        let start = at.start + shift;
        let args_at = at.end + shift;
        let Some(end) = side::close(&result, args_at, '(', ')') else {
            return Ok(json!(false)); // Python reported a truncated call as IndexError.
        };
        let sample = &result[start..end];
        let arguments = &result[args_at..end - 1];
        let replacement = format!(
            "dm_bs({sample}, spvDescriptorSet0.{block}, {index}u, spvDescriptorSet0.{texture}, spvDescriptorSet0.{sampler}{twin}, {arguments})"
        );
        result.replace_range(start..end, &replacement);
    }
    insert_helpers(&mut result, text(args, "helpers")?);
    Ok(Value::String(result))
}

fn insert_helpers(source: &mut String, helpers: &str) {
    const NAMESPACE: &str = "using namespace metal;\n";
    if let Some(at) = source.find(NAMESPACE) {
        source.insert_str(at + NAMESPACE.len(), helpers);
    }
}

static POSITION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bfloat4 gl_FragCoord( \[\[position\]\])?\)?$").unwrap());
static DECL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?:const )?(float|bool|int|uint)\s+(_\d+) = (.+);$").unwrap()
});
static LOCAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b_\d+\b").unwrap());
static COMPARE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(_\d+) (?:<=|>=|<|>|==|!=) (_\d+)$").unwrap());

fn fragment_body(source: &str) -> Option<(usize, usize)> {
    let accepts_position = |param: &str| POSITION.is_match(param.trim());
    let (head, end, position) = if let Some([begin, head, end]) = side::body_bytes(source) {
        (
            head,
            end,
            source[begin..head].split(',').any(accepts_position),
        )
    } else {
        let entry = side::entry(source, "main0").ok()??;
        (
            entry.head,
            entry.end,
            entry.params.into_iter().any(accepts_position),
        )
    };
    if !position {
        return None;
    }
    let first = source[head..].find('{')? + head + 1;
    (first < end).then_some((first, end - 1))
}

struct Local<'a> {
    depth: HashSet<&'a str>,
    texture: HashSet<&'a str>,
    blocks: Vec<usize>,
    line: usize,
}

fn snap(msl: &str, args: &Value) -> Result<Value> {
    let Some((first, end)) = fragment_body(msl) else {
        return Ok(Value::Null);
    };
    let mut lines: Vec<_> = msl[first..end].split('\n').collect();
    let mut locals = HashMap::<&str, Local<'_>>::new();
    let mut stack = vec![0];
    let mut block = 0;
    let mut pairs = HashMap::<&str, HashSet<&str>>::new();
    for (line, src) in lines.iter().enumerate() {
        if let Some(c) = DECL.captures(src) {
            let (_, [ty, name, expr]) = c.extract();
            let mut depth = HashSet::new();
            let mut texture = HashSet::new();
            for hit in LOCAL.find_iter(expr) {
                if let Some(p) = locals.get(hit.as_str()) {
                    depth.extend(p.depth.iter().copied());
                    texture.extend(p.texture.iter().copied());
                }
            }
            if expr == "gl_FragCoord.z" {
                depth = HashSet::from([name]);
            } else if ty == "float"
                && depth.is_empty()
                && (expr.contains(".sample(") || expr.contains(".read("))
            {
                texture = HashSet::from([name]);
            }
            locals.insert(
                name,
                Local {
                    depth,
                    texture,
                    blocks: stack.clone(),
                    line,
                },
            );
            if ty == "bool"
                && let Some(comparison) = COMPARE.captures(expr)
            {
                let (_, [a, b]) = comparison.extract();
                for (z, x) in [(a, b), (b, a)] {
                    let (Some(z), Some(x)) = (locals.get(z), locals.get(x)) else {
                        continue;
                    };
                    if z.texture.is_empty() && x.depth.is_empty() && !x.texture.is_empty() {
                        for &read in &z.depth {
                            pairs
                                .entry(read)
                                .or_default()
                                .extend(x.texture.iter().copied());
                        }
                    }
                }
            }
        }
        for ch in src.bytes() {
            match ch {
                b'{' => {
                    block += 1;
                    stack.push(block);
                }
                b'}' if stack.len() > 1 => {
                    stack.pop();
                }
                _ => (),
            }
        }
    }
    if pairs.is_empty() {
        return Ok(Value::Null);
    }
    let width = text(args, "width")?;
    let mut changes = Vec::new();
    for (read, textures) in pairs {
        let z = &locals[read];
        // A candidate must already exist at the depth read in a visible scope.
        // Preserve declaration order independently of hash iteration order.
        let mut visible: Vec<_> = textures
            .into_iter()
            .filter(|x| {
                let v = &locals[x];
                v.line < z.line && z.blocks.starts_with(&v.blocks)
            })
            .collect();
        if visible.is_empty() {
            continue;
        }
        visible.sort_unstable_by_key(|x| locals[x].line);
        let mut expr = "dm_zsnap(".repeat(visible.len());
        expr.push_str("gl_FragCoord.z");
        for x in visible {
            write!(expr, ", {x}, {width})")?;
        }
        let replacement = lines[z.line].replace(
            &format!("{read} = gl_FragCoord.z;"),
            &format!("{read} = {expr};"),
        );
        changes.push((z.line, replacement));
    }
    if changes.is_empty() {
        return Ok(Value::Null);
    }
    for (line, change) in &changes {
        lines[*line] = change;
    }
    let mut out = String::with_capacity(msl.len() + 128);
    out.push_str(&msl[..first]);
    write!(out, "\n    float {width} = fwidth(gl_FragCoord.z);")?;
    out.push_str(&lines.join("\n"));
    out.push_str(&msl[end..]);
    insert_helpers(&mut out, text(args, "helpers")?);
    Ok(json!([out, changes.len()]))
}

pub(crate) fn run(action: &str, args: &Value) -> Result<Value> {
    let msl = text(args, "msl")?;
    match action {
        "border_emu" => border(msl, args),
        "frag_z_snap" => snap(msl, args),
        _ => bail!("Unknown fragment rewrite {action}"),
    }
}
