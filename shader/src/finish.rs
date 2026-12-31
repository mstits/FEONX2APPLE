//! Final SPIRV-Cross to Metal steps. Keep the worker's large source, constants,
//! and reflected bindings out of JSON. The worker invokes the selected tools
//! and supplies their opaque results when writing the ordered reflection.
use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;

type Pass = (&'static str, &'static str);
const MATH: &[Pass] = &[
    ("precise", ""),
    ("bit0_mask", ""),
    ("const_subgroup_shuffle", ""),
];

fn stage(f: &Value) -> Result<&str> {
    f["shader"].as_str().context("Expected shader stage")
}

fn targets(f: &Value) -> Result<Vec<&'static str>> {
    let enabled = f["targets"].as_array().context("Expected Metal targets")?;
    Ok(["mac", "ios"]
        .into_iter()
        .filter(|&t| enabled.iter().any(|v| v == t) && (t != "ios" || f["ios"] == true))
        .collect())
}

// A nonempty error name marks a recoverable rewrite failure. Other errors
// still reach the worker. LDSM has to run before HMMA inserts more barriers.
fn pipeline(f: &Value) -> Result<Value> {
    let stage = stage(f)?;
    let mut before: Vec<Pass> = vec![("check_msl", "image atomic MSL failed")];
    if stage == "ps" {
        before.push(("per_vertex", "per-vertex input rewrite failed"));
    }
    before.extend_from_slice(MATH);
    before.extend([
        ("storage_subword_msl", ""),
        ("select_guards", "uniform bounds rewrite failed"),
        ("mul_extended", ""),
        ("float_add_msl", "float atomic add rewrite failed"),
        ("gather_offsets", "gather offsets rewrite failed"),
        ("ldsm_barriers", ""),
        ("hmma_msl", "HMMA rewrite failed"),
        ("shared_store_msl", "shared store rewrite failed"),
        ("pool_arrays", "pool rewrite failed"),
        ("wide_loads", ""),
    ]);
    let tess = match (stage, f["mesh"].is_string()) {
        ("hs", false) => Some("hull"),
        ("ds", false) => Some("domain"),
        _ => None,
    };
    let vertex = matches!(stage, "vs" | "ds");
    Ok(json!({
        "stage": f["mesh"].as_str().unwrap_or(stage),
        "single_lane": vertex,
        "before": before,
        "tess": tess,
        "workarounds": !vertex,
        "compute": stage == "cs" && !f["mesh"].is_string(),
        "targets": targets(f)?,
        "libraries": match stage {
            "vs" => "vertex",
            "ps" => "pixel",
            _ => "plain",
        },
    }))
}

fn number(v: &Value, field: &str) -> Result<i64> {
    v[field]
        .as_i64()
        .with_context(|| format!("Expected integer {field}"))
}

// A shader's s<n> numbers are binding-order indices, not resource slots.
// Preserve the translator's order for ties. The raw pool table is host data.
fn resources(f: &Value) -> Result<Value> {
    let mut updates = Vec::new();
    for (i, b) in f["cbufs"]
        .as_array()
        .context("Expected cbufs")?
        .iter()
        .enumerate()
    {
        let slot = number(b, "slot")?;
        if let Some(size) = f["fixed"][slot.to_string()].as_i64() {
            updates.push((i, size.max(number(b, "fixed")?)));
        }
    }
    let mut bounded = false;
    let mut storage = Vec::new();
    for b in f["sbufs"].as_array().context("Expected sbufs")? {
        let flags = number(b, "flags")?;
        bounded |= flags & 2 != 0;
        storage.push((
            number(b, "binding")?,
            flags & 1 == 0 && b["cb_slot"] != f["pool"],
        ));
    }
    storage.sort_by_key(|&(binding, _)| binding);
    let read_only: Vec<_> = storage
        .iter()
        .enumerate()
        .filter_map(|(i, &(_, constant))| constant.then_some(i))
        .collect();
    let pixel = stage(f)? == "ps";
    let mut after: Vec<Pass> = vec![("tg_fence", ""), ("border_emu", "")];
    if pixel {
        after.push(("frag_z_snap", ""));
    }
    after.push(("uniform_tests", "uniform tests rewrite failed"));
    if bounded {
        after.push(("sb_fits", "storage bounds specialization failed"));
    }
    if pixel {
        // The blend guard belongs to the original return. Remove discarded
        // paths after adding it and before sharing the fragment body.
        after.extend([
            ("blend_zero", ""),
            ("discard_outputs", ""),
            ("discard_unify", ""),
            ("discard_late", ""),
        ]);
    }
    Ok(json!([updates, read_only, after]))
}

// The first topology also supplies the base library and its vertex reader.
// Adjacent inputs cannot be paired with a vertex shader's lean capture.
fn geometry(f: &Value) -> Result<Value> {
    let mut variants = Vec::with_capacity(5);
    let key = f["key"].as_str().context("Expected geometry key")?;
    let passthrough = crate::geometry::run("passthrough", f)? == true;
    for topology in 0..5 {
        let layout =
            crate::geometry::run("layout", &json!({"header":f["header"],"topology":topology}))?;
        let ordered: Vec<_> = ["vertices", "invocations", "output", "index_stride"]
            .map(|field| (field, &layout[field]))
            .into();
        variants.push(json!({
            "key": format!("{key}_g{topology}"),
            "geometry_topology": topology,
            "suffix": format!("_bg{topology}"),
            "lean": (passthrough && matches!(topology, 0 | 1 | 3)).then(|| format!("_bl{topology}")),
            "base": topology == 0,
            "layout": ordered,
        }));
    }
    let mut reader: Vec<Pass> = vec![("check_msl", "")];
    reader.extend_from_slice(MATH);
    reader.extend([("select_guards", ""), ("uniform_tests", "")]);
    let mut kernel = reader.clone();
    kernel.insert(1, ("storage_subword_msl", ""));
    let mut bounded = kernel.clone();
    bounded.push(("sb_fits", ""));
    // Always publish the macOS source and metadata, even for iOS-only jobs.
    let compiled = targets(f)?;
    let mut outputs = vec![("mac", compiled.contains(&"mac"))];
    if f["ios"] == true {
        outputs.push(("ios", true));
    }
    Ok(
        json!({"variants":variants, "outputs":outputs, "kernel":kernel, "bounded":bounded, "reader":reader}),
    )
}

fn retry(f: &Value) -> Value {
    let mut lost = Vec::new();
    for (field, label) in [
        ("layer", "layer"),
        ("typed", "integer output"),
        ("early", "pool early depth"),
    ] {
        if f[field] == true {
            lost.push(label);
        }
    }
    json!(lost)
}

pub(crate) fn run(action: &str, f: &Value) -> Result<Value> {
    match action {
        "pipeline" => pipeline(f),
        "resources" => resources(f),
        "geometry" => geometry(f),
        "retry" => Ok(retry(f)),
        _ => bail!("Unknown shader finish action {action}"),
    }
}

static ENTRY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(vertex|fragment|kernel)\s+\S+\s+(\w+)\s*\(").unwrap());
static ATTRIBUTE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\w+)\s+\w+\s*\[\[attribute\(([0-9]+)\)\]\]").unwrap());

fn attributes(source: &str) -> Result<Vec<(u64, &str)>> {
    // Avoid a regex scan of large shader bodies when only a few header
    // lines contain attributes. Match declarations in source order.
    let Some(first) = source.find("[[attribute(") else {
        return Ok(Vec::new());
    };
    let last = source.rfind("[[attribute(").unwrap_or(first);
    let start = source[..first].rfind('\n').map_or(0, |i| i + 1);
    let end = source[last..].find('\n').map_or(source.len(), |i| last + i);
    ATTRIBUTE
        .captures_iter(&source[start..end])
        .map(|m| Ok((m[2].parse()?, m.get(1).unwrap().as_str())))
        .collect()
}

fn layer_out(src: &str) -> bool {
    src.split_once("struct main0_out\n{\n")
        .and_then(|(_, rest)| rest.split_once("\n};"))
        .is_some_and(|(fields, _)| fields.contains("[[render_target_array_index]]"))
}

// Use rows for ordered JSON dictionaries. Large nested values stay in the
// worker and replace reserved fields without changing their insertion order.
pub(crate) fn reflection(source: &str, f: &Value) -> Result<Value> {
    let stage = stage(f)?;
    let key = f["key"].as_str().context("Expected shader key")?;
    let mesh = &f["mesh"];
    let kind = mesh["kind"].as_str();
    let mut rows = vec![
        ("key", json!(format!("{key}_b"))),
        ("route", json!("B")),
        ("chain", f["chain"].clone()),
        ("dm_ctl", json!(key)),
        ("source", f["origin"].clone()),
        ("pc_paired", f["pc"].clone()),
        ("stage", json!(kind.unwrap_or(stage))),
    ];
    if let Some(kind) = kind {
        let task = mesh.get("task").cloned().unwrap_or(Value::Bool(true));
        let mut fields = vec![
            ("kind", json!(kind)),
            ("threads", mesh["threads"].clone()),
            ("payload", mesh["payload"].clone()),
            ("task", task.clone()),
        ];
        if mesh["prim"] == 1 || mesh["prim"] == true {
            fields.push(("prim", json!(1)));
        }
        rows.push(("mesh_stage", json!(fields)));
        if kind == "ms" {
            rows.push(("entry_z", json!("main0_z")));
            if task == false || task == 0 {
                rows.push(("entry_object", json!("main0_o")));
            }
        }
        if mesh["spill"] == 1 || mesh["spill"] == true {
            rows.push(("mesh_spill", json!(1)));
        }
    }
    let entry = ENTRY.captures(source);
    rows.push(("entry", json!(entry.as_ref().map_or("main0", |m| &m[2]))));
    rows.push(("msl_entry_kind", json!(entry.as_ref().map(|m| &m[1]))));
    if stage == "vs" || stage == "ds" && f["domain"] == true {
        rows.extend([
            ("entry_z", json!("main0_z")),
            ("entry_geometry_capture", json!("main0_gs")),
        ]);
    }
    if f["viewport"] == true {
        rows.push(("viewport_mask", json!(true)));
    }
    if stage == "vs" && layer_out(source) {
        rows.push(("layer_out", json!(true)));
    }
    if f["discard"] == true {
        rows.push(("entry_discard", json!("main0_discard")));
    }
    if let Some(streams) = f["tf"].as_array().filter(|s| !s.is_empty()) {
        let strides: Vec<_> = streams
            .iter()
            .map(|s| s.get("stride").cloned().unwrap_or(json!(0)))
            .collect();
        rows.extend([
            ("entry_tf", json!("main0_tf")),
            ("tf_strides", json!(strides)),
        ]);
    }
    if f["layer"] == true {
        rows.extend([
            ("entry_layer", json!("main0_l")),
            ("entry_layer_z", json!("main0_lz")),
            ("layer_from", Value::Null),
        ]);
    }
    let typed = f["typed"].as_array();
    if let Some(typed) = typed {
        rows.push(("entry_u", json!("main0_u")));
        for (op, field) in [
            ("alpha", "entry_u_alpha"),
            ("logic", "entry_u_logic"),
            ("dual", "entry_u_dual"),
            ("depth", "entry_u_depth"),
        ] {
            if typed.iter().any(|v| v == op) {
                rows.push((field, json!(true)));
            }
        }
    }
    if f["blend"] == true {
        rows.push(("blend_zero", json!(true)));
    }
    if f["lost"]
        .as_array()
        .is_some_and(|entries| !entries.is_empty())
    {
        rows.push(("entries_lost", f["lost"].clone()));
    }
    if f["store"] == true {
        rows.push(("first_store", Value::Null));
    }
    if f["spill"] == true {
        rows.push(("tg_spill", Value::Null));
    }
    if stage == "cs" && f["loops"] == true {
        rows.push(("loop_sites", Value::Null));
    }
    rows.push(("threadgroup_size", f["local"].clone()));
    let notes = if f["defaults"] == true {
        vec!["not in the answer table, queries use defaults"]
    } else {
        vec![]
    };
    let mut early = Vec::new();
    if f["early"] == true {
        early.push(("entry_early", json!("main0_early")));
        if f["read_only"] == true {
            early.push(("early_read_only", json!(true)));
        }
    }
    Ok(json!([rows, notes, attributes(source)?, early]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_uses_binding_order_and_preserves_ties() -> Result<()> {
        let r = resources(&json!({
            "shader":"vs", "fixed":{"4":256, "1":128}, "pool":255,
            "cbufs":[{"slot":4,"fixed":16},{"slot":1,"fixed":512},{"slot":5,"fixed":48}],
            "sbufs":[
                {"binding":7,"cb_slot":1,"flags":0},
                {"binding":2,"cb_slot":255,"flags":0},
                {"binding":2,"cb_slot":2,"flags":2},
                {"binding":4,"cb_slot":2,"flags":1}
            ]
        }))?;
        assert_eq!(r[0], json!([[0, 256], [1, 512]]));
        assert_eq!(r[1], json!([1, 3]));
        assert_eq!(r[2].as_array().unwrap().last().unwrap()[0], "sb_fits");
        Ok(())
    }

    #[test]
    fn attributes_only_scan_declaration_lines() -> Result<()> {
        let src = "bad\n  float3 a [[attribute(9)]];\nuint4 b[[attribute(0)]]";
        assert_eq!(attributes(src)?, [(9, "float3"), (0, "uint4")]);
        assert!(!layer_out(
            "struct main0l_out\n{\nuint l [[render_target_array_index]];\n};"
        ));
        assert!(layer_out(
            "struct main0_out\n{\nuint l [[render_target_array_index]];\n};"
        ));
        Ok(())
    }

    #[test]
    fn invalid_geometry_never_translates() {
        let request = json!({"key":"abc", "header":[0,0,0], "targets":["mac"]});
        assert_eq!(
            geometry(&request).unwrap_err().to_string(),
            "invalid geometry header or input topology"
        );
    }
}
