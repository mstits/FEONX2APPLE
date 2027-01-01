// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Metal records, descriptor allocation and entry-point variants for Vulkan.
//! SPIRV-Cross runs between allocation and reflection of the emitted MSL.
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fmt::Write,
    ops::Range,
    sync::LazyLock,
};

macro_rules! re {
    ($pattern:literal) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).unwrap());
        &*RE
    }};
}

fn text<'a>(data: &'a Value, key: &str) -> Result<&'a str> {
    data[key]
        .as_str()
        .with_context(|| format!("missing Vulkan {key}"))
}

fn items(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

fn number(v: &Value) -> Result<u64> {
    v.as_u64().context("expected an unsigned Vulkan index")
}

fn record<'a>(src: &'a str, name: &str) -> Option<&'a str> {
    let prefix = format!("struct {name}");
    src.match_indices(&prefix).find_map(|(at, _)| {
        let start = &src[at + prefix.len()..];
        Some(re!(r"\A\s*\{([^}]*)\};").captures(start)?.get(1)?.as_str())
    })
}

// A float3 occupies four words, even as an array member. The tessellation
// fingerprint uses the Python list representation in the existing cache ABI.
fn layout(src: &str, name: &str, vars: &Value, geom: bool) -> Option<(u64, String)> {
    let Some(body) = record(src, name) else {
        return (!geom).then(|| (0, "0000000000000000".to_owned()));
    };
    let mut locations = HashMap::new();
    for var in items(vars) {
        if let Some(loc) = var.get("location") {
            let key = var["name"].as_str()?;
            let loc = loc.as_i64()?;
            locations.insert(key.to_owned(), loc);
            if key.starts_with('_') {
                locations.insert(format!("m{key}"), loc);
            }
        }
    }
    let mut offset = 0_u64;
    let mut alignment = 1;
    let mut desc = BTreeMap::new();
    let mut position = 0;
    let mut fingerprint = String::from("[");
    let member =
        re!(r"\A\s*(spvUnsafeArray<)?((?:float|int|uint)([234])?)(?:, ([0-9]+)>)?\s+(\w+);\z");
    let body = body.trim();
    if !body.is_empty() {
        for line in re!(r"\r\n|[\n\r\x0b\x0c\x1c-\x1e\x85\u{2028}\u{2029}]").split(body) {
            let m = member.captures(line)?;
            if m.get(1).is_some() != m.get(4).is_some() {
                return None;
            }
            let width = m.get(3).map_or("1", |x| x.as_str()).parse::<u64>().ok()?;
            let count = m.get(4).map_or("1", |x| x.as_str()).parse::<u64>().ok()?;
            let align = if width == 3 { 16 } else { width * 4 };
            alignment = alignment.max(align);
            offset = offset.checked_next_multiple_of(align)?;
            let field = &m[5];
            if !geom {
                if fingerprint.len() > 1 {
                    fingerprint.push_str(", ");
                }
                let loc = locations.get(field)?;
                write!(fingerprint, "({loc}, '{}', {count}, {offset})", &m[2]).ok()?;
            } else if field == "gl_Position" && width == 4 && count == 1 {
                position = offset.checked_mul(4)? | 4;
            } else if let Some(&base) = locations.get(field) {
                if count > 32 || base.checked_add(count as i64)? > 32 {
                    return None;
                }
                for i in 0..count {
                    let word = offset.checked_add(i * align)?.checked_mul(4)?;
                    desc.insert(base + i as i64, word | width);
                }
            } else if !matches!(
                field,
                "gl_PointSize" | "gl_ClipDistance" | "gl_CullDistance"
            ) {
                return None;
            }
            offset = offset.checked_add(align.checked_mul(count)?)?;
        }
    }
    let stride = offset.checked_next_multiple_of(alignment)?;
    if geom {
        if stride == 0 || (position == 0 && desc.is_empty()) {
            return None;
        }
        let mut encoded = format!("{stride},{position}");
        for (loc, packed) in desc {
            write!(encoded, ",{loc}={packed}").ok()?;
        }
        return Some((stride, encoded));
    }
    fingerprint.push(']');
    let hash = Sha256::digest(fingerprint);
    let first = u64::from_be_bytes(hash[..8].try_into().ok()?);
    Some((stride, format!("{first:016x}")))
}

#[derive(Default, Clone, Copy)]
struct Slots {
    buffer: u64,
    texture: u64,
    sampler: u64,
}

impl Slots {
    fn add(&mut self, kind: &str, count: u64) {
        match kind {
            "u" | "b" => self.buffer += count,
            "t" => self.texture += count,
            "s" => self.sampler += count,
            "c" => {
                self.texture += count;
                self.sampler += count;
            }
            _ => unreachable!(),
        }
    }

    fn fits(self, limit: Self) -> bool {
        self.buffer <= limit.buffer
            && self.texture <= limit.texture
            && self.sampler <= limit.sampler
    }

    fn excess(self) -> String {
        format!(
            "resource slots exceeded {{'buffer': {}, 'texture': {}, 'sampler': {}}}",
            self.buffer, self.texture, self.sampler
        )
    }
}

// Each moved set costs a buffer. Moving the first UBO/SSBO set costs a
// second one for dynamic offsets. Equal gains prefer the lowest set index.
fn argument_sets(sets: &BTreeMap<u64, Slots>, pc: bool, limits: Slots) -> Result<BTreeSet<u64>> {
    let mut total = Slots {
        buffer: u64::from(pc),
        ..Default::default()
    };
    for s in sets.values() {
        total.buffer += s.buffer;
        total.texture += s.texture;
        total.sampler += s.sampler;
    }
    let mut dynamic = false;
    let mut moved = BTreeSet::new();
    while !total.fits(limits) {
        let mut best = 0;
        let mut choice = None;
        for (&index, s) in sets {
            if moved.contains(&index) {
                continue;
            }
            let cost = 1 + u64::from(s.buffer > 0 && !dynamic);
            let mut score = 0;
            if total.buffer > limits.buffer {
                score += s.buffer.saturating_sub(cost);
            }
            if total.texture > limits.texture {
                score += s.texture;
            }
            if total.sampler > limits.sampler {
                score += s.sampler;
            }
            if score > best {
                best = score;
                choice = Some((index, s, cost));
            }
        }
        let (index, s, cost) = choice.with_context(|| total.excess())?;
        total.buffer = total.buffer - s.buffer + cost;
        total.texture -= s.texture;
        total.sampler -= s.sampler;
        dynamic |= s.buffer > 0;
        moved.insert(index);
    }
    Ok(moved)
}

fn allocate(req: &Value) -> Result<Value> {
    let mut resource = HashMap::new();
    for pair in items(&req["groups"]) {
        let kind = pair[0].as_str().context("resource kind")?;
        ensure!(
            matches!(kind, "b" | "u" | "t" | "s" | "c"),
            "unknown resource kind"
        );
        for r in items(&pair[1]) {
            let dims = items(&r["array"]);
            if dims.len() > 1 || dims.first().is_some_and(|d| d.as_u64().unwrap_or(0) == 0) {
                let shape = Value::Array(dims.to_vec()).to_string().replace(',', ", ");
                bail!(
                    "array dimensions {shape} of resource {} are not implemented",
                    r["name"].as_str().unwrap_or("None")
                );
            }
            let count = dims.first().map_or(Ok(1), number)?;
            ensure!(
                u32::try_from(count).is_ok(),
                "Vulkan descriptor array too large"
            );
            let key = (r["set"].as_u64().unwrap_or(0), number(&r["binding"])?);
            resource.insert(key, (kind, count));
        }
    }
    let pcs = number(&req["pcs"])?;
    ensure!(pcs <= 1, "{pcs} push constant blocks");
    let mut vars = Vec::new();
    let mut sets = BTreeMap::<u64, Slots>::new();
    for (vid, d) in req["dec"].as_object().context("missing decorations")? {
        let Some(at) = d["binding_at"].as_u64() else {
            continue;
        };
        let pair = (d["set"].as_u64().unwrap_or(0), number(&d["binding"])?);
        if let Some(&(kind, count)) = resource.get(&pair) {
            sets.entry(pair.0).or_default().add(kind, count);
            vars.push((pair, vid.parse::<u64>()?, kind, count, at));
        }
    }
    vars.sort_unstable();
    let limit = &req["limits"];
    let limits = Slots {
        buffer: number(&limit["buffer"])?,
        texture: number(&limit["texture"])?,
        sampler: number(&limit["sampler"])?,
    };
    let moved = argument_sets(&sets, pcs != 0, limits)?;
    let mut next = Slots::default();
    let mut ids = HashMap::<u64, u64>::new();
    let mut rows = Vec::new();
    let mut patches = Vec::new();
    let mut dynamic = Vec::new();
    // A resource's assigned index is either a discrete Metal slot or a
    // member ID. Aliased Vulkan bindings still need distinct Metal indices.
    for ((set, binding), _, kind, n, at) in vars {
        let index = if moved.contains(&set) {
            let id = ids.entry(set).or_default();
            let start = *id;
            *id += n;
            if matches!(kind, "u" | "b") {
                dynamic.push((set, start));
            }
            start
        } else {
            let start = match kind {
                "b" | "u" => next.buffer,
                "t" => next.texture,
                "s" => next.sampler,
                "c" => {
                    let slot = next.texture.max(next.sampler);
                    next.texture = slot;
                    next.sampler = slot;
                    slot
                }
                _ => unreachable!(),
            };
            next.add(kind, n);
            start
        };
        rows.push((kind, set, binding, n, index));
        patches.push((at, index));
    }
    let pc = (pcs != 0).then_some(next.buffer);
    next.buffer += pcs;
    let mut buffers = BTreeMap::new();
    for &set in &moved {
        buffers.insert(set, next.buffer);
        next.buffer += 1;
    }
    let dyn_slot = (!dynamic.is_empty()).then_some(next.buffer);
    next.buffer += u64::from(dyn_slot.is_some());
    let geom_set = (0..8)
        .rev()
        .find(|s| !moved.contains(s) && next.buffer <= 28);
    let stage = text(req, "mode")?;
    let mut flags = Vec::<String>::new();
    if !moved.is_empty() {
        flags.extend(
            ["--msl-argument-buffers", "--msl-argument-buffer-tier", "1"].map(str::to_owned),
        );
        for set in 0..8 {
            if !moved.contains(&set) {
                flags.extend(["--msl-discrete-descriptor-set".into(), set.to_string()]);
            }
        }
        for (set, id) in dynamic {
            flags.extend([
                "--msl-dynamic-buffer".into(),
                set.to_string(),
                id.to_string(),
            ]);
        }
    }
    match stage {
        "vert" | "tese" | "geom" => flags.push("--flip-vert-y".into()),
        "tesc" => flags.push("--msl-multi-patch-workgroup".into()),
        _ => {}
    }
    if stage == "tese" {
        flags.push("--msl-raw-buffer-tese-input".into());
    }
    // Preserve in-place decoration patches even if aligning a combined
    // texture/sampler pair subsequently exhausts the remaining slots.
    Ok(json!({
        "patches": patches,
        "flags": flags,
        "geom_set": geom_set,
        "error": (!next.fits(limits)).then(|| next.excess()),
        "plan": {"rows": rows, "buffers": buffers, "pc": pc, "dyn": dyn_slot}
    }))
}

// A slot is canonicalized for the translated entry, but captures compare
// their emitted spelling to the canonical set plus scratch buffer 28.
type Params = BTreeSet<(String, String)>;

fn entry(src: &str, key: &str) -> Result<Range<usize>> {
    let marker = format!("vk_{key}(");
    for (i, _) in src.match_indices(&marker) {
        if src[..i]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            continue;
        }
        let start = i + marker.len();
        if let Some(tail) = re!(r"\)\s*\{").find(&src[start..]) {
            return Ok(start..start + tail.start());
        }
    }
    bail!("entry point vk_{key} not found in the translated MSL")
}

fn precise(src: Cow<'_, str>) -> Cow<'_, str> {
    match re!(r"\bfast::(min|max|clamp|normalize)\(").replace_all(&src, "precise::$1(") {
        Cow::Borrowed(_) => src,
        Cow::Owned(value) => Cow::Owned(value),
    }
}

struct Entry<'a> {
    msl: Cow<'a, str>,
    used: Params,
    pc: Option<u64>,
    buffers: BTreeMap<u64, u64>,
    dynamic: Option<u64>,
}

impl<'a> Entry<'a> {
    // Collect offsets first so changing the length of a slot never shifts
    // another match. Copy the source at most once for all the replacements.
    fn bind(req: &'a Value, key: &str, capture: bool) -> Result<Self> {
        let src = text(req, "src")?;
        let plan = &req["plan"];
        let range = entry(src, key)?;
        let args = &src[range.clone()];
        let mut patches = BTreeMap::new();
        let mut pc = None;
        if let Some(slot) = plan["pc"].as_u64() {
            let ty = re!(r"[^A-Za-z0-9_]").replace_all(text(req, "push")?, "_");
            if let Some(m) = re!(r"constant\s+(\w+)&\s+\w+\s+\[\[buffer\(([0-9]+)\)\]\]")
                .captures_iter(args)
                .find(|m| m[1] == *ty)
            {
                let span = m.get(2).unwrap();
                patches.insert(span.start(), (span.end(), slot));
                pc = Some(slot);
            }
        }
        let mut buffers = BTreeMap::new();
        let mut dynamic = None;
        if plan["buffers"].as_object().is_some_and(|m| !m.is_empty()) {
            for cap in
                re!(r"spvDescriptorSet([0-9]+)\s+\[\[buffer\(([0-9]+)\)\]\]").captures_iter(args)
            {
                let Some(slot) = plan["buffers"][&cap[1]].as_u64() else {
                    continue;
                };
                if buffers.insert(cap[1].parse::<u64>()?, slot).is_none() {
                    let span = cap.get(2).unwrap();
                    patches.insert(span.start(), (span.end(), slot));
                }
            }
            if let Some(slot) = plan["dyn"].as_u64()
                && let Some(cap) =
                    re!(r"spvDynamicOffsets\s+\[\[buffer\(([0-9]+)\)\]\]").captures(args)
            {
                let span = cap.get(1).unwrap();
                patches.insert(span.start(), (span.end(), slot));
                dynamic = Some(slot);
            }
        }
        let msl = if patches.is_empty() {
            Cow::Borrowed(src)
        } else {
            let mut out = String::with_capacity(src.len() + patches.len() * 2);
            let mut previous = 0;
            for (start, (end, slot)) in patches {
                out.push_str(&src[previous..range.start + start]);
                write!(out, "{slot}")?;
                previous = range.start + end;
            }
            out.push_str(&src[previous..]);
            Cow::Owned(out)
        };
        let args = &msl[range.start..msl.len() - (src.len() - range.end)];
        let mut used = Params::new();
        for m in re!(r"\[\[(buffer|texture|sampler)\(([0-9]+)\)\]\]").captures_iter(args) {
            let index = if capture {
                m[2].to_owned()
            } else {
                m[2].parse::<u64>()?.to_string()
            };
            used.insert((m[1].to_owned(), index));
        }
        Ok(Self {
            msl,
            used,
            pc,
            buffers,
            dynamic,
        })
    }

    fn resources(&self, plan: &Value) -> Result<(Vec<String>, bool)> {
        let mut direct = Vec::new();
        let mut indirect = Vec::new();
        let mut scratch = true;
        let mut names = HashMap::new();
        if !self.buffers.is_empty() || self.dynamic.is_some() {
            for group in re!(r"(?s)struct spvDescriptorSetBuffer([0-9]+)\s*\{(.*?)\};")
                .captures_iter(&self.msl)
            {
                let set = group[1].parse::<u64>()?;
                for member in re!(r"(\w+)\s+\[\[id\(([0-9]+)\)\]\]")
                    .captures_iter(group.get(2).unwrap().as_str())
                {
                    names.insert(
                        (set, member.get(1).unwrap().as_str()),
                        member[2].parse::<u64>()?,
                    );
                }
            }
        }
        let active: HashSet<_> = names.iter().map(|(&(s, _), &id)| (s, id)).collect();
        let mut by_id = HashMap::new();
        for r in items(&plan["rows"]) {
            let kind = r[0].as_str().context("resource kind")?;
            let (set, binding, n, id) = (
                number(&r[1])?,
                number(&r[2])?,
                number(&r[3])?,
                number(&r[4])?,
            );
            let array = if n > 1 {
                format!("*{n}")
            } else {
                String::new()
            };
            if let Some(slot) = plan["buffers"][set.to_string()].as_u64() {
                by_id.insert((set, id), binding);
                if !self.buffers.contains_key(&set) || !active.contains(&(set, id)) {
                    continue;
                }
                ensure!(
                    kind != "c",
                    "combined image sampler ({set}, {binding}) in an argument buffer not implemented"
                );
                indirect.push(format!(
                    "{}:{set}.{binding}={slot}{array}@{id}",
                    kind.to_ascii_uppercase()
                ));
                scratch &= scratch_available(slot, 1);
            } else {
                let class = match kind {
                    "u" | "b" => "buffer",
                    "t" | "c" => "texture",
                    "s" => "sampler",
                    _ => bail!("unsupported Metal slot class"),
                };
                if !self.used.contains(&(class.to_owned(), id.to_string())) {
                    continue;
                }
                direct.push(format!("{kind}:{set}.{binding}={id}{array}"));
                if class == "buffer" {
                    scratch &= scratch_available(id, n);
                }
            }
        }
        if let Some(slot) = self.pc {
            direct.push(format!("p:0.0={slot}"));
            scratch &= scratch_available(slot, 1);
        }
        direct.extend(indirect);
        if let Some(slot) = self.dynamic {
            scratch &= scratch_available(slot, 1);
            direct.push(format!("q:0.0={slot}"));
            // The host expects lexical order of the three captured strings.
            let offsets: BTreeSet<_> =
                re!(r"spvDescriptorSet([0-9]+)\.(\w+)\s*\+\s*spvDynamicOffsets\[([0-9]+)\]")
                    .captures_iter(&self.msl)
                    .map(|m| m.extract::<3>().1)
                    .collect();
            for [s, name, index] in offsets {
                let set = s.parse::<u64>()?;
                let id = names
                    .get(&(set, name))
                    .context("unknown dynamic buffer member")?;
                let binding = by_id
                    .get(&(set, *id))
                    .context("unknown dynamic buffer ID")?;
                direct.push(format!("o:{s}.{binding}={index}"));
            }
        }
        Ok((direct, scratch))
    }
}

// Keep every element of a discrete array clear of SPIRV-Cross scratch slots.
fn scratch_available(slot: u64, width: u64) -> bool {
    [20, 22, 26, 27, 28, 29, 30]
        .iter()
        .all(|&i| i < slot || i - slot >= width)
}

fn capture(req: &Value) -> Result<Value> {
    let key = format!("{}_tv", text(req, "key")?);
    let entry = Entry::bind(req, &key, true)?;
    let mut used: Params = serde_json::from_value(req["used"].clone())?;
    used.insert(("buffer".to_owned(), "28".to_owned()));
    if entry.used != used {
        return Ok(Value::Null);
    }
    let record = format!("vk_{key}_out");
    let mut fields = Vec::new();
    if req["tess"] == true
        && let Some((stride, hash)) = layout(&entry.msl, &record, &req["outputs"], false)
        && stride != 0
    {
        fields.push(format!("{stride},{hash}"));
    }
    if req["geom"] == true
        && let Some((_, desc)) = layout(&entry.msl, &record, &req["outputs"], true)
    {
        fields.push(format!("g:{desc}"));
    }
    if fields.is_empty() {
        return Ok(Value::Null);
    }
    Ok(Value::Array(vec![
        format!("vert:{}", fields.join(";")).into(),
        precise(entry.msl).into_owned().into(),
    ]))
}

fn translate(req: &Value) -> Result<Value> {
    let key = text(req, "key")?;
    let entry = Entry::bind(req, key, false)?;
    let (resources, scratch) = entry.resources(&req["plan"])?;
    let mut src = precise(entry.msl);
    let mut field = text(req, "field")?.to_owned();
    let mut files = Vec::new();
    let mut used = None;
    match field.as_str() {
        "geom" => {
            let info = &req["geom"];
            if !scratch || info.is_null() {
                return Ok(json!({"skip":"geom"}));
            }
            // SPIRV-Cross's helper needs internal linkage when combining meshes.
            const HELPER: &str = "\nvoid spvSetMeshOutputsEXT(";
            if let Some(at) = src.find(HELPER) {
                src.to_mut().insert_str(at + 1, "static inline ");
            }
            field = format!(
                "geom:{},{},{},{},{}",
                info[0], info[1], info[2], info[3], info[4]
            );
        }
        "tesc" => {
            let mode = &req["mode"];
            let inputs = layout(&src, &format!("vk_{key}_in"), &req["inputs"], false);
            let control = layout(&src, &format!("vk_{key}_out"), &req["outputs"], false);
            let patch = layout(&src, &format!("vk_{key}_patchOut"), &req["outputs"], false);
            let valid = (1..=32).contains(&number(&mode[0])?)
                && mode[1] != 0
                && mode[2] != 0
                && mode[3] != 0;
            let (Some((i, ih)), Some((c, ch)), Some((p, ph))) = (
                inputs.filter(|t| t.0 != 0 && scratch && valid),
                control,
                patch,
            ) else {
                return Ok(json!({"skip":"tesc with unsupported modes or buffer layouts"}));
            };
            field = format!(
                "tesc:{},{},{},{},{i},{ih},{c},{ch},{p},{ph}",
                mode[0], mode[1], mode[2], mode[3]
            );
        }
        "tese" => {
            let mode = re!(r"\[\[ patch\((triangle|quad), 0\) \]\]").captures(&src);
            let control = layout(&src, &format!("vk_{key}_in"), &req["inputs"], false);
            let patch = layout(&src, &format!("vk_{key}_patchIn"), &req["inputs"], false);
            let points = items(&req["points"]);
            let valid = scratch && !points.is_empty() && src.contains("gl_PrimitiveID * 0");
            let (Some(m), Some((c, ch)), Some((p, ph))) = (mode.filter(|_| valid), control, patch)
            else {
                return Ok(json!({"skip":"tese with unsupported modes or buffer layouts"}));
            };
            let domain = if &m[1] == "triangle" { 3 } else { 4 };
            field = format!("tese:{domain},{c},{ch},{p},{ph}");
            for n in points {
                let variant = src
                    .replacen(&format!("vk_{key}("), &format!("vk_{key}_te{n}("), 1)
                    .replacen(&m[0], &format!("[[ patch({}, {n}) ]]", &m[1]), 1)
                    .replacen("gl_PrimitiveID * 0", &format!("gl_PrimitiveID * {n}"), 1);
                files.push(Value::Array(vec![format!("_te{n}").into(), variant.into()]));
            }
        }
        "frag" => {
            let mut colors = BTreeMap::new();
            for m in re!(r"(\w+)\s+\w+\s+\[\[color\(([0-9]+)\)\]\]").captures_iter(&src) {
                colors.insert(m[2].parse::<u64>()?, m.get(1).unwrap().as_str());
            }
            if colors.len() == 2 && colors.get(&0) == colors.get(&1) && colors.contains_key(&0) {
                let dual = src
                    .replace(&format!("vk_{key}"), &format!("vk_{key}_d"))
                    .replace("[[color(1)]]", "[[color(0), index(1)]]");
                files.push(Value::Array(vec!["_d".into(), dual.into()]));
            }
        }
        "vert" if scratch => used = Some(entry.used),
        _ => {}
    }
    // Avoid serializing a second copy of an unchanged shader across the ABI.
    let mut result = json!({"field":field,"resources":resources,"used":used});
    if !field.starts_with("tese:")
        && let Cow::Owned(src) = src
    {
        result["src"] = Value::String(src);
    }
    result["files"] = Value::Array(files);
    Ok(result)
}

pub(crate) fn run(action: &str, fields: &Value) -> Result<Value> {
    match action {
        "tess" | "geom" => {
            let geom = action == "geom";
            let result = layout(
                text(fields, "src")?,
                text(fields, "name")?,
                &fields["vars"],
                geom,
            );
            Ok(match result {
                Some((_, desc)) if geom => Value::String(desc),
                _ => json!(result),
            })
        }
        "allocate" => allocate(fields),
        "translate" => translate(fields),
        "capture" => capture(fields),
        _ => bail!("unknown Vulkan layout operation {action}"),
    }
}
