//! Plan, verify and assemble the Metal ray tracing library. The compiler job,
//! reflection and visible-function table must agree on one runtime layout.
use crate::ryu_resources;
use anyhow::{Context, Result, bail, ensure};
use regex::{Captures, Regex};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fmt::Write,
    sync::LazyLock,
};

macro_rules! re {
    ($pattern:expr) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).unwrap());
        &*RE
    }};
}

fn text(value: &Value) -> Result<&str> {
    value.as_str().context("Expected RT string")
}

fn items(value: &Value) -> Result<&[Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .context("Expected RT list")
}

fn number(value: &Value) -> Result<u64> {
    value.as_u64().context("Expected unsigned RT value")
}

fn bytes(value: &Value) -> Result<Vec<u8>> {
    let hex = text(value)?;
    ensure!(
        hex.is_ascii() && hex.len().is_multiple_of(2),
        "Invalid hex in RT identity"
    );
    (0..hex.len())
        .step_by(2)
        .map(|i| Ok(u8::from_str_radix(&hex[i..i + 2], 16)?))
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(&mut out, "{b:02x}").unwrap();
    }
    out
}

fn index_document(req: &Value) -> Result<Value> {
    // Last writer wins in the key-sorted plan list. Taking the largest
    // name directly keeps duplicate ownership independent of worker order.
    let mut libraries = BTreeMap::new();
    for plan in items(&req["plans"])? {
        let key = text(&plan[0])?;
        for module in items(&plan[1])? {
            let owner = libraries
                .entry(format!("{:016x}", number(module)?))
                .or_insert(key);
            *owner = key.max(*owner);
        }
    }
    let libraries: BTreeMap<_, _> = libraries
        .into_iter()
        .map(|(k, v)| (k, format!("{v}_b")))
        .collect();
    Ok(json!([
        ["version", 1],
        ["chain", req["chain"]],
        ["libraries", libraries]
    ]))
}

fn cache_digest(req: &Value) -> Result<String> {
    let key = text(&req["key"])?;
    let mut digest = Sha256::new();
    if key != "rt_library" {
        digest.update(b"rt-library-key\0");
        digest.update(key);
        digest.update([0]);
    }
    digest.update(b"rt-library-v1\0");
    digest.update(text(&req["manifest"])?);
    digest.update(b"\0tools\0");
    digest.update(bytes(&req["tools"])?);
    digest.update(b"\0code\0");
    digest.update(text(&req["code"])?);
    digest.update(b"\0profile\0");
    digest.update(bytes(&req["profile"])?);
    Ok(hex(&digest.finalize()))
}

fn image_slot(req: &Value, name: &str, offset: u64) -> Result<u64> {
    let key = text(&req["key"])?;
    let abi = &req["abi"];
    let parts = re!(r"^cp_i\w*?_cb(\d+)_([0-9A-F]+)(?:_|$)")
        .captures(name)
        .filter(|m| m[1].parse::<u32>() == Ok(3))
        .with_context(|| format!("{key}: unsupported RT image handle resource {name}"))?;
    let handle = u32::from_str_radix(&parts[2], 16)
        .ok()
        .filter(|h| h >> 28 <= 3)
        .with_context(|| format!("{key}: unsupported RT image handle encoding {name}"))?;
    // Packed handles of kinds 1 and 2 have a second bank-relative word.
    // Both words may refer to the same slot, but may never disagree.
    let base = offset
        .checked_add(number(&abi["RT_DESCRIPTOR_HANDLES"])?)
        .and_then(|b| b.checked_add(abi["C2_IMG"].as_u64()?))
        .context("Invalid RT descriptor base")?;
    let row = number(&abi["C2_ROW"])?;
    let slots = number(&abi["RT_IMAGE_SLOTS"])?;
    ensure!(row > 0, "Invalid RT image stride");
    let words = [handle, handle >> 14];
    let count = if matches!(handle >> 28, 1 | 2) { 2 } else { 1 };
    let mut found = words[..count].iter().filter_map(|word| {
        let byte = (u64::from(word & 0x3fff) * 4).checked_sub(base)?;
        (byte.is_multiple_of(row) && byte / row < slots).then_some(byte / row)
    });
    found
        .next()
        .filter(|&slot| found.all(|other| slot == other))
        .with_context(|| format!("{key}: RT image handle {name} does not name one image slot"))
}

// Keep the reflector's ordered pairs here. Python writes these records
// directly into the published JSON product, including their field order.
fn get<'a>(row: &'a [Value], name: &str) -> Option<&'a Value> {
    row.iter().find(|pair| pair[0] == name).map(|pair| &pair[1])
}

fn set(row: &mut Vec<Value>, name: &str, value: Value) {
    if let Some(pair) = row.iter_mut().find(|pair| pair[0] == name) {
        pair[1] = value;
    } else {
        row.push(json!([name, value]));
    }
}

fn bindings(req: &Value, offset: u64) -> Result<Value> {
    let key = text(&req["key"])?;
    let abi = &req["abi"];
    let mut rows = ryu_resources::run("reflect", req)?;
    for row in rows.as_array_mut().context("Invalid reflection rows")? {
        let fields = row.as_array_mut().context("Invalid reflection row")?;
        let name = text(get(fields, "msl_name").context("Missing resource name")?)?.to_owned();
        let manual = match name.as_str() {
            "rt_scene" => Some("KIND_RT_SCENE"),
            "rt_dispatch" => Some("KIND_RT_PARAMETERS"),
            "rt_errors" => Some("KIND_RT_ERRORS"),
            "rt_instance_sbt" => Some("KIND_RT_INSTANCE_SBT"),
            "cp_c0" => Some("KIND_RT_BANK0"),
            "cp_c3" => Some("KIND_RT_BANK3"),
            "rt_vft" => Some("KIND_RT_VFT"),
            _ => None,
        };
        if let Some(kind) = manual {
            fields.retain(|pair| {
                matches!(pair[0].as_str(), Some("msl_name" | "msl_type" | "arg_id"))
            });
            set(fields, "kind", abi[kind].clone());
        } else if name.starts_with("cp_i") && get(fields, "kind") != Some(&abi["KIND_IMG_POOL"]) {
            set(fields, "kind", abi["KIND_IMG"].clone());
            set(fields, "reg", image_slot(req, &name, offset)?.into());
            fields.retain(|pair| pair[0] != "off" && pair[0] != "tbx");
        }
        let kind = get(fields, "kind").context("Missing resource kind")?;
        ensure!(
            kind != &abi["KIND_UNKNOWN"],
            "{key}: unrecognized RT resource {name}"
        );
        let ordinary = [
            "KIND_CBUF",
            "KIND_IMG_UBO",
            "KIND_IMG_PUSH",
            "KIND_DRVCB",
            "KIND_TEX_UBO",
            "KIND_SAMP_UBO",
            "KIND_TBUF_UBO",
            "KIND_SBUF_UBO",
            "KIND_SBUF_PUSH",
            "KIND_UBO_PTR",
        ];
        ensure!(
            !ordinary.iter().any(|&field| *kind == abi[field]),
            "{key}: unsupported ordinary bank resource in RT library: {name}"
        );
        ensure!(
            !get(fields, "reg").is_some_and(Value::is_null),
            "{key}: RT resource has no decoded slot: {name}"
        );
    }
    Ok(rows)
}

fn reflection(req: &Value) -> Result<Value> {
    let key = text(&req["key"])?;
    let abi = &req["abi"];
    let catalog = &req["catalog"];
    let plan = &catalog["rt"];
    let modules = items(&catalog["modules"])?;
    let runtime = &req["res"]["rt"];
    ensure!(
        runtime.is_object(),
        "{key}: translator did not emit RT runtime metadata"
    );
    let check = |field: &str, expected: &Value| {
        ensure!(
            runtime.get(field) == Some(expected),
            "{key}: translator RT {field} disagrees with the link plan/ABI"
        );
        Ok(())
    };
    for (name, value) in [
        ("version", 1),
        ("scene_binding", 1),
        ("parameters_binding", 2),
        ("errors_binding", 3),
        ("instance_sbt_binding", 4),
    ] {
        check(name, &Value::from(value))?;
    }
    for (name, value) in [
        ("core_offset", &plan["core_offset"]),
        ("descriptor_offset", &plan["descriptor_offset"]),
        ("image_class_base", &abi["RT_IMAGE_CLASSES"]),
        ("membership_base", &abi["RT_MEMBERSHIP"]),
        ("local_bytes", &catalog["local_memory_bytes"]),
        ("local_bias", &abi["RT_LOCAL_BIAS"]),
        ("entries", &plan["entries"]),
    ] {
        check(name, value)?;
    }

    // One bit per entry precedes pairs of words for read-only-data targets.
    // The argument block ends on a four-word boundary.
    let max_id = items(&plan["entries"])?
        .iter()
        .filter_map(|e| e["id"].as_u64())
        .max()
        .context("Empty RT entry plan")?;
    let base = number(&abi["RT_MEMBERSHIP"])?
        .checked_add(max_id / 32 + 1)
        .context("RT membership table too large")?;
    let count = catalog["rodata_targets"].as_array().map_or(0, Vec::len) as u64;
    let words = base
        .checked_add(count * 2)
        .and_then(|n| n.checked_next_multiple_of(4))
        .context("RT parameter table too large")?;
    ensure!(
        runtime["parameter_words"] == words,
        "{key}: translator RT parameter extent disagrees with entry IDs"
    );
    let stack = catalog["native_stack_bytes"].as_u64().unwrap_or_default();
    for (name, value, required) in [
        ("rodata_base", base, count != 0),
        ("rodata_targets", count, count != 0),
        ("native_stack_bytes", stack, stack != 0),
    ] {
        if required || runtime.get(name).is_some() {
            check(name, &Value::from(value))?;
        }
    }
    let addresses: BTreeSet<_> = modules.iter().map(|m| m["address"].to_string()).collect();
    let dependencies = runtime["as_slots_by_module"]
        .as_object()
        .filter(|deps| deps.len() == addresses.len() && deps.keys().all(|k| addresses.contains(k)))
        .with_context(|| {
            format!("{key}: translator RT module AS dependencies are missing/inconsistent")
        })?;
    let mut module_slots = Vec::with_capacity(modules.len());
    for module in modules {
        let slots = &dependencies[&module["address"].to_string()];
        ensure!(
            slots.as_array().is_some_and(|s| {
                s.iter().all(|v| v.as_u64().is_some_and(|n| n < 32))
                    && s.windows(2).all(|w| w[0].as_u64() < w[1].as_u64())
            }),
            "{key}: translator RT module AS slot list is invalid"
        );
        module_slots.push((text(&module["key"])?, slots));
    }
    let entry = re!(r"\bkernel\s+\S+\s+(\w+)\s*\(")
        .captures(text(&req["msl"])?)
        .with_context(|| format!("{key}: translated MSL has no kernel entry"))?;
    let notes = &req["res"]["notes"];
    let notes = notes.as_array().map_or(&[][..], Vec::as_slice);
    ensure!(
        !notes.iter().any(|v| v
            .as_str()
            .is_some_and(|s| s.starts_with("translator: Failed to find handle source"))),
        "{key}: translator removed a native resource access"
    );
    let mut extras = vec![("module_as_slots", json!(module_slots))];
    if req["visible"].as_array().is_some_and(|v| !v.is_empty()) {
        extras.push(("visible_functions", req["visible"].clone()));
    }
    // The original catalog and translator metadata stay on the caller's
    // side. Return just the derived fields instead of cloning both payloads.
    Ok(json!([
        ["key", format!("{key}_b")],
        ["route", "B"],
        ["chain", req["chain"]],
        ["dm_ctl", key],
        ["source", "all stage8 modules"],
        ["stage", "rt"],
        ["entry", entry[1]],
        ["msl_entry_kind", "kernel"],
        ["threadgroup_size", req["local"]],
        [
            "bindings",
            bindings(req, number(&plan["descriptor_offset"])?)?
        ],
        ["rt", extras],
        ["notes", notes],
        ["drv_reads", {}],
        ["drv_unfillable", []],
        ["c1", ""],
        ["vertex_inputs", []],
        ["raster", {}]
    ]))
}

// Each SPIRV-Cross shard has its own descriptor numbering and a synthetic
// kernel. Build the shared descriptor buffer and RtState in first-use order.
// Only struct *definitions* are sorted by name when injected.
type Fields<'a> = Vec<(&'a str, &'a str)>;

fn remember<'a>(fields: &mut Fields<'a>, name: &'a str, value: &'a str) {
    if !fields.iter().any(|&(n, _)| n == name) {
        fields.push((name, value));
    }
}

#[derive(Default)]
struct Shards<'a> {
    array: Option<&'a str>,
    descriptors: Fields<'a>,
    structures: BTreeMap<&'a str, &'a str>,
    pools: BTreeMap<&'a str, &'a str>,
    params: Fields<'a>,
    locals: Fields<'a>,
    calls: HashMap<&'a str, &'a str>,
}

fn descriptor() -> &'static Regex {
    re!(r"struct spvDescriptorSetBuffer0\s*\{([^}]*)\};")
}

impl<'a> Shards<'a> {
    fn extract(&mut self, src: &'a str) {
        if self.array.is_none() {
            self.array =
                re!(r"(?s)template<typename T, size_t Num>\s*struct spvUnsafeArray\s*\{.*?\n\};")
                    .find(src)
                    .map(|m| m.as_str());
        }
        if let Some(body) = descriptor().captures(src) {
            let mut types = HashSet::new();
            let block = body.get(1).unwrap().as_str();
            for member in re!(r"(?m)^\s*(.+?)\s+(\w+)\s*\[\[id\(\d+\)\]\];").captures_iter(block) {
                let (_, [ty, name]) = member.extract();
                remember(&mut self.descriptors, name, ty.trim());
                types.extend(re!(r"\b_\d+\b").find_iter(ty).map(|m| m.as_str()));
            }
            if !types.is_empty() {
                for def in re!(r"struct (_\d+)\s*\{[^}]*\};").captures_iter(src) {
                    let (definition, [name]) = def.extract();
                    if types.contains(name) {
                        self.structures.entry(name).or_insert(definition);
                    }
                }
            }
        }
        for pool in re!(r"struct (spvPool_\w+)\s*\{[^}]*\};").captures_iter(src) {
            let (definition, [name]) = pool.extract();
            self.pools.entry(name).or_insert(definition);
        }
    }

    fn extract_kernel(&mut self, key: &str, name: &str, src: &'a str) -> Result<&'a str> {
        let kernel = re!(r"(?s)\n(?:\[\[max_total_threads_per_threadgroup\([^\n]*\)\]\]\s*)?kernel\s+void\s+main0\(([^\n]*)\)\s*\{(.*)\}\s*$")
            .captures(src).with_context(|| format!("{key}: RT shard {name} has no synthetic main0"))?;
        let (_, [params, body]) = kernel.extract();
        for param in params.split(',').map(str::trim) {
            if !param.contains("spvDescriptorSet0")
                && let Some(m) = re!(r"(\w+)\s*\[\[").captures(param)
            {
                remember(&mut self.params, m.get(1).unwrap().as_str(), param);
            }
        }
        for line in body.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if let Some(entry) = re!(r"^(dmsh_rt_entry_\d+)\((.*)\);$").captures(line) {
                let (_, [entry, args]) = entry.extract();
                self.calls.insert(entry, args.trim());
            } else if let Some(local) = re!(r"\b(_\d+|gl_\w+)\s*(?:=|;)").captures(line) {
                remember(&mut self.locals, local.get(1).unwrap().as_str(), line);
            }
        }
        // Include the newline before the now-removed kernel.
        Ok(&src[..kernel.get(0).unwrap().start() + 1])
    }

    fn inject(&self, src: &str, layout: &Layout) -> String {
        let definitions: HashSet<_> = re!(r"struct\s+(\w+)\s*\{")
            .captures_iter(src)
            .map(|c| c.get(1).unwrap().as_str())
            .collect();
        let mut inject = String::new();
        if let Some(array) = self.array
            && !definitions.contains("spvUnsafeArray")
            && (layout.param.contains("spvUnsafeArray<")
                || layout.descriptor.contains("spvUnsafeArray<"))
        {
            writeln!(inject, "{array}").unwrap();
        }
        for (name, def) in self.structures.iter().chain(&self.pools) {
            if !definitions.contains(name) {
                writeln!(inject, "{def}").unwrap();
            }
        }
        inject.push_str(&layout.descriptor);
        let mut out = if let Some(found) = descriptor().find(src) {
            let mut out = String::with_capacity(src.len() + inject.len());
            out.push_str(&src[..found.start()]);
            out.push_str(&inject);
            out.push_str(&src[found.end()..]);
            out
        } else {
            format!("{src}\n{inject}\n")
        };
        if layout.descriptor.contains("raytracing::")
            && !src.contains("#include <metal_raytracing>")
            && let Some(at) = out.find("#include <metal_stdlib>")
        {
            out.insert_str(
                at + "#include <metal_stdlib>".len(),
                "\n#include <metal_raytracing>",
            );
        }
        out
    }
}

struct Layout<'a> {
    state: Fields<'a>,
    names: HashSet<&'a str>,
    shared: Option<(&'a str, &'a str)>,
    param: String,
    argument: String,
    descriptor: String,
}

impl<'a> Layout<'a> {
    fn build(shards: &Shards<'a>) -> Self {
        let mut state = Vec::new();
        let mut shared = None;
        for &(name, line) in &shards.locals {
            if let Some(rest) = line.strip_prefix("threadgroup ") {
                let ty = rest
                    .trim_end_matches(';')
                    .trim()
                    .rsplit_once(name)
                    .unwrap()
                    .0
                    .trim();
                shared = Some((name, ty));
            } else {
                state.push((name, line.split_once(name).unwrap().0.trim()));
            }
        }
        for &(name, decl) in &shards.params {
            state.push((name, decl.split_once(name).unwrap().0.trim()));
        }
        let (param, signature, argument) = match shared {
            Some((name, ty)) => (
                format!(", threadgroup {ty}& smem"),
                format!(", threadgroup {ty}&"),
                format!(", {name}"),
            ),
            None => Default::default(),
        };
        let mut descriptor = String::from("struct spvDescriptorSetBuffer0;\nstruct RtState\n{\n");
        for (name, ty) in &state {
            writeln!(descriptor, "    {ty} {name};").unwrap();
        }
        descriptor.push_str("};\n\nstruct spvDescriptorSetBuffer0\n{\n");
        let table = format!(
            "visible_function_table<void(thread RtState&{signature}, constant spvDescriptorSetBuffer0&)>"
        );
        let mut fields = shards.descriptors.clone();
        if let Some(field) = fields.iter_mut().find(|(n, _)| *n == "rt_vft") {
            field.1 = &table;
        } else {
            fields.push(("rt_vft", &table));
        }
        for (id, (name, ty)) in fields.iter().enumerate() {
            writeln!(descriptor, "    {ty} {name} [[id({id})]];").unwrap();
        }
        descriptor.push_str("};\n");
        let names = state.iter().map(|&(name, _)| name).collect();
        Self {
            state,
            names,
            shared,
            param,
            argument,
            descriptor,
        }
    }

    fn wrap(&self, name: &str, args: &str) -> String {
        let mut wrapper = format!(
            "[[visible]] void {name}(thread RtState& st{}, constant spvDescriptorSetBuffer0& spvDescriptorSet0)\n{{\n    {name}_impl(",
            self.param
        );
        if !args.is_empty() {
            for (index, arg) in args.split(',').map(str::trim).enumerate() {
                if index != 0 {
                    wrapper.push_str(", ");
                }
                if self.names.contains(arg) {
                    write!(wrapper, "st.{arg}").unwrap();
                } else if self.shared.is_some_and(|(var, _)| arg == var) {
                    wrapper.push_str("smem");
                } else {
                    wrapper.push_str(arg);
                }
            }
        }
        wrapper.push_str(");\n}\n");
        wrapper
    }
}

macro_rules! fn_pattern {
    ($start:literal, $end:literal) => {
        re!(concat!(
            $start,
            r"(?:(?:static|inline|__attribute__\(\([^)]*\)\))\s+)*",
            $end
        ))
    };
}

// A shard may contain several entries. Rewrite them together, preserving the
// translator's order for wrappers independently of definition order. Keeping
// each implementation always_inline avoids an AGX Metal compiler failure on
// large out-of-line functions with thread/device references.
fn entry_unit(
    key: &str,
    shard: &Value,
    src: &str,
    layout: &Layout,
    shards: &Shards,
) -> Result<Value> {
    let funcs = items(&shard[1])?
        .iter()
        .map(text)
        .collect::<Result<Vec<_>>>()?;
    let mut missing: HashSet<_> = funcs.iter().copied().collect();
    let definition = fn_pattern!(r"(?m)^", r"(void\s+)(dmsh_rt_entry_\d+)(\([^\n]*\))\s*\{");
    let body = definition.replace_all(src, |m: &Captures| {
        if missing.remove(&m[2]) {
            format!(
                "static inline __attribute__((always_inline))\n{}{}_impl{}\n{{",
                &m[1], &m[2], &m[3]
            )
        } else {
            m[0].to_owned()
        }
    });
    let mut wrappers = Vec::new();
    // An additional request for the same definition also counts as missing.
    for name in funcs {
        ensure!(
            missing.insert(name),
            "{key}: missing {name} in RT shard {}",
            text(&shard[0])?
        );
        let Some(args) = shards.calls.get(name) else {
            // A declaration without a call raises KeyError in the worker,
            // unlike ordinary compiler diagnostics that allow an RT skip.
            return Ok(json!({"missing_call":name}));
        };
        wrappers.push(layout.wrap(name, args));
    }
    let body =
        fn_pattern!(r"\n", r"void\s+dmsh_rt_entry_\d+\(\)\s*\{\s*\}\s*").replace_all(&body, "\n");
    let mut result = re!(r"(?m)^[A-Za-z_][\w:<>,\s*&]*?\s+\w+\s*\([^\n;]*\)\s*\n\{")
        .replace_all(&body, |m: &Captures| {
            if [
                "__attribute__",
                "template",
                "struct",
                "using",
                "static",
                "inline",
            ]
            .iter()
            .any(|prefix| m[0].starts_with(prefix))
            {
                m[0].to_owned()
            } else {
                format!("static {}", &m[0])
            }
        })
        .into_owned();
    result.push('\n');
    result.push_str(&wrappers.join("\n"));
    Ok(Value::String(result))
}

fn driver(
    key: &str,
    src: &str,
    layout: &Layout,
    shards: &Shards,
    dispatch: bool,
) -> Result<String> {
    let source =
        fn_pattern!(r"(?m)^", r"void\s+dmsh_rt_entry_\d+\(\)\s*\{\s*\}\s*").replace_all(src, "");
    let kernel = re!(r"kernel\s+void\s+main0\(([^\n]*)\)\s*\{\n")
        .captures(&source)
        .with_context(|| format!("{key}: RT driver shard has no main0"))?;
    let params = kernel.get(1).unwrap();
    let mut joined = params.as_str().to_owned();
    for &(name, decl) in &shards.params {
        if !joined.contains(name) {
            joined.push_str(", ");
            joined.push_str(decl);
        }
    }
    let end = kernel.get(0).unwrap().end();
    let mut out = String::with_capacity(source.len());
    out.push_str(&source[..params.start()]);
    out.push_str(&joined);
    out.push_str(&source[params.end()..end]);

    let body = re!(r"(?m)^[ \t]+(?:spvUnsafeArray<[^>]+>|uint\d*|int\d*)\s+(\w+)\s*(?:=[^;]*)?;\n")
        .replace_all(&source[end..], |m: &Captures| {
            if layout.names.contains(&m[1]) {
                String::new()
            } else {
                m[0].to_owned()
            }
        });
    // Non-builtin state variables all have the form _NNN. Copy unchanged
    // ranges in bulk instead of allocating a string for every identifier.
    let mut rewritten = String::with_capacity(body.len());
    let mut last = 0;
    for var in re!(r"\b_\d+\b").find_iter(&body) {
        if layout.names.contains(var.as_str()) && !body[..var.start()].ends_with('.') {
            rewritten.push_str(&body[last..var.start()]);
            rewritten.push_str("st.");
            last = var.start();
        }
    }
    rewritten.push_str(&body[last..]);
    let body = rewritten;
    if let Some((name, ty)) = layout.shared {
        let prefix = body
            .char_indices()
            .nth(2000)
            .map_or(&body[..], |(i, _)| &body[..i]);
        if !re!(r"\b\w+\b")
            .find_iter(prefix)
            .any(|m| m.as_str() == name)
        {
            writeln!(out, "    threadgroup {ty} {name};").unwrap();
        }
    }
    out.push_str("    RtState st;\n");
    for builtin in ["gl_SubgroupInvocationID", "gl_LocalInvocationID"] {
        if layout.names.contains(builtin) {
            writeln!(out, "    st.{builtin} = {builtin};").unwrap();
        }
    }
    if layout.names.contains("gl_SubgroupLtMask") {
        out.push_str("    st.gl_SubgroupLtMask = uint4(extract_bits(0xFFFFFFFF, 0, min(gl_SubgroupInvocationID, 32u)), extract_bits(0xFFFFFFFF, 0, (uint)max((int)gl_SubgroupInvocationID - 32, 0)), uint2(0));\n");
    }
    let arg = &layout.argument;
    if dispatch {
        let &(fault, _) = layout
            .state
            .iter()
            .find(|&&(_, ty)| ty == "spvUnsafeArray<uint, 1>")
            .with_context(|| {
                format!("{key}: vft_dispatch enabled but RtState has no 1-word fault array")
            })?;
        let call = format!(
            "{{ uint _dmsh_tid = st.{fault}[0]; st.{fault}[0] = 0u; spvDescriptorSet0.rt_vft[_dmsh_tid - 1u](st{arg}, spvDescriptorSet0); }}"
        );
        out.push_str(&re!(r"\bdmsh_rt_entry_1\(\);").replace_all(&body, regex::NoExpand(&call)));
    } else {
        let mut next = 0;
        for m in re!(r"\bdmsh_rt_entry_(\d+)\(\);").captures_iter(&body) {
            let call = m.get(0).unwrap();
            out.push_str(&body[next..call.start()]);
            let index = i128::from(m[1].parse::<u64>()?) - 1;
            write!(
                out,
                "spvDescriptorSet0.rt_vft[{index}](st{arg}, spvDescriptorSet0);"
            )
            .unwrap();
            next = call.end();
        }
        out.push_str(&body[next..]);
    }
    Ok(out)
}

fn vft(req: &Value) -> Result<Value> {
    let key = text(&req["key"])?;
    let driver_src = text(&req["driver"])?;
    let mut shards = Shards::default();
    shards.extract(driver_src);
    let mut inputs = Vec::new();
    for shard in items(&req["shards"])? {
        let src = text(&shard[2])?;
        shards.extract(src);
        let body = shards.extract_kernel(key, text(&shard[0])?, src)?;
        inputs.push((shard, body));
    }
    let layout = Layout::build(&shards);
    let mut units = Vec::with_capacity(inputs.len());
    let mut visible = Vec::new();
    for (shard, body) in inputs {
        let src = shards.inject(body, &layout);
        let result = entry_unit(key, shard, &src, &layout, &shards)?;
        if result.is_object() {
            return Ok(result);
        }
        units.push(result);
        for function in items(&shard[1])? {
            let name = text(function)?;
            let number = name.rsplit('_').next().unwrap().parse::<u64>()?;
            visible.push((number, name));
        }
    }
    visible.sort_by_key(|&(number, _)| number);
    let names: Vec<_> = visible.into_iter().map(|(_, name)| name).collect();
    let src = shards.inject(driver_src, &layout);
    let driver = driver(key, &src, &layout, &shards, req["dispatch"] == true)?;
    Ok(Value::Array(vec![
        driver.into(),
        json!(names),
        Value::Array(units),
    ]))
}

pub(crate) fn run(action: &str, req: &Value) -> Result<Value> {
    match action {
        "index" => index_document(req),
        "library" => {
            let hash = hex(&Sha256::digest(bytes(&req["fingerprint"])?)[..5]);
            Ok(format!("rt_library_{hash}").into())
        }
        "cache" => Ok(cache_digest(req)?.into()),
        "job" => Ok(json!([
            ["key", req["key"]],
            ["stage", "cs"],
            ["arch", "sm86"],
            ["code", req["code"]],
            ["local", req["local"]],
            ["tex", {}],
            ["img", {}],
            ["attr", {}],
            ["fout", {}],
            ["c1", ""],
            ["debug", req["debug"]],
            ["reduced", req["reduced"]]
        ])),
        "image" => Ok(image_slot(req, text(&req["name"])?, number(&req["offset"])?)?.into()),
        "bindings" => bindings(req, number(&req["offset"])?),
        "reflection" => reflection(req),
        "vft" => vft(req),
        _ => bail!("Unknown RT compiler action {action}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_modules_use_last_sorted_library() -> Result<()> {
        let request = json!({"chain":"test", "plans":[["z", [u64::MAX]], ["a", [0, u64::MAX]]]});
        let result = run("index", &request)?;
        assert_eq!(
            result[2][1],
            json!({"0000000000000000":"a_b","ffffffffffffffff":"z_b"})
        );
        Ok(())
    }

    #[test]
    fn image_words_must_resolve_to_a_single_slot() -> Result<()> {
        let request = json!({"key":"rt", "abi":{"RT_DESCRIPTOR_HANDLES":0x430,
            "C2_IMG":0x120, "C2_ROW":8, "RT_IMAGE_SLOTS":8}});
        let slot = |word| image_slot(&request, &format!("cp_i2d_cb3_{word:X}_R32Uint"), 320);
        for i in 0_u32..8 {
            let word = 0x1a4 + 2 * i;
            let other = 0x1a4 + 2 * ((i + 1) % 8);
            assert_eq!(slot(word)?, u64::from(i));
            assert_eq!(slot(1 << 28 | (word << 14))?, u64::from(i));
            assert_eq!(slot(2 << 28 | (word << 14) | word)?, u64::from(i));
            assert_eq!(slot(3 << 28 | (other << 14) | word)?, u64::from(i));
            assert!(slot(1 << 28 | (other << 14) | word).is_err());
            assert!(slot(word + 1).is_err());
        }
        Ok(())
    }

    #[test]
    fn entry_and_driver_share_state_and_table_indices() -> Result<()> {
        let common = "#include <metal_stdlib>\nusing namespace metal;\nstruct spvDescriptorSetBuffer0\n{\n    device uint* output [[id(0)]];\n};\n";
        let kernel = "kernel void main0(constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])\n{\n    uint _12;\n";
        let driver = format!(
            "{common}static inline void dmsh_rt_entry_1(){{}}\n{kernel}    _12 = 7u;\n    dmsh_rt_entry_1();\n    spvDescriptorSet0.output[0] = _12;\n}}\n"
        );
        let shard = format!(
            "{common}static inline void dmsh_rt_entry_1(thread uint& value)\n{{\n    value += 1u;\n}}\n{kernel}    dmsh_rt_entry_1(_12);\n}}\n"
        );
        let mut request =
            json!({"key":"rt","driver":driver,"shards":[["part", ["dmsh_rt_entry_1"],shard]]});
        let output = run("vft", &request)?;
        let driver = text(&output[0])?;
        let unit = text(&output[2][0])?;
        assert_eq!(output[1], json!(["dmsh_rt_entry_1"]));
        assert!(driver.contains("spvDescriptorSet0.rt_vft[0](st, spvDescriptorSet0);"));
        assert!(driver.contains("output[0] = st._12;"));
        assert!(unit.contains("dmsh_rt_entry_1_impl(st._12);"));
        assert!(!unit.contains("kernel void main0"));
        for src in [driver, unit] {
            assert!(src.contains("rt_vft [[id(1)]];"));
            assert_eq!(src.matches("uint _12;").count(), 1);
        }
        request["dispatch"] = true.into();
        assert!(
            run("vft", &request)
                .unwrap_err()
                .to_string()
                .contains("fault array")
        );
        Ok(())
    }
}
