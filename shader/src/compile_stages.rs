//! Execution plans for the offline Metal worker. Source strings, resource
//! dictionaries and compiler objects remain in the worker. Only decisions
//! about variants and ordered reflection fields cross the bridge.
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

fn text<'a>(fields: &'a Value, key: &str) -> Result<&'a str> {
    fields[key]
        .as_str()
        .with_context(|| format!("Missing shader {key}"))
}

fn rows<'a>(fields: &'a Value, key: &str) -> Result<&'a [Value]> {
    fields[key]
        .as_array()
        .map(Vec::as_slice)
        .with_context(|| format!("Missing shader {key}"))
}

// A split compile can be retried. The final base compile always propagates
// errors to the calling worker, which may still be able to remove entries.
fn base(jobs: &Value, remove: &[&str]) -> Value {
    json!({"jobs":jobs, "prune":remove, "drop":[], "stats":[], "fields":[],
           "cuts":[], "retry":null, "before":[]})
}

// Dictionary merge retains the position of an overridden entry. Shadow
// rows themselves stay in the worker so their channel order is unchanged.
fn vertex_fields(f: &Value, name: &str, combined: bool) -> Result<Value> {
    let mut fields = match name {
        "vin" => vec![json!(["entry", "main0"]), json!(["entry_z", "main0_z"])],
        "pull" => rows(f, "info")?.to_vec(),
        "bias_depth" => Vec::new(),
        _ => bail!("Unknown vertex library {name}"),
    };
    if combined {
        let index = match name {
            "pull" => 0,
            "vin" => 1,
            _ => 2,
        };
        let entries = f["whole"][index]
            .as_object()
            .context("Missing vertex entries")?;
        for (k, v) in entries {
            if let Some(row) = fields.iter_mut().find(|r| r[0] == *k) {
                row[1] = v.clone();
            } else {
                fields.push(json!([k, v]));
            }
        }
    }
    fields.retain(|r| !r[1].is_null());
    Ok(Value::Array(fields))
}

fn vertex(f: &Value) -> Result<Value> {
    let plan = crate::groups::run("vertex", f)?;
    let mut attempts = Vec::new();
    let mut separate = Vec::new();
    let mut plain = base(&plan["fallback"], &["_bd"]);
    plain["warning"] = json!(
        "its libraries do not build from one compile ({}): each is compiled from its own source"
    );
    let mut combined = base(&plan["jobs"], &[]);
    combined["retry"] = json!("unit");
    combined["stats"] = plan["stats"].clone();
    combined["cuts"] = plan["cuts"].clone();
    let mut metadata = Vec::new();
    for field in rows(&plan, "fields")? {
        let name = field.as_str().context("Missing vertex field")?;
        metadata.push((name, vertex_fields(f, name, true)?));
    }
    combined["fields"] = json!(metadata);
    let dirs = if f["ios"] == true {
        json!(["mac", "ios"])
    } else {
        json!(["mac"])
    };
    for item in rows(&plan, "standalone")? {
        let name = text(item, "name")?;
        let (kind, fallback) = if name == "vin" {
            ("shadow-input", "its integer inputs keep the CPU conversion")
        } else {
            (
                "pulling",
                "its pipelines are always built for the draw's vertex layout",
            )
        };
        let warning = item["warning"]
            .as_str()
            .map(|why| format!("no {kind} library ({why}): {fallback}"));
        let failure = format!("the {kind} library does not compile ({{}}): {fallback}");
        let value = if item["job"].is_null() {
            Value::Null
        } else {
            vertex_fields(f, name, false)?
        };
        separate.push(json!({
            "value":value,
            "job":item["job"], "before":item["before"], "after":item["after"],
            "warning":warning, "failure":failure, "kind":name, "field":name,
            "dirs":dirs, "suffix":item["suffix"]
        }));
    }
    // A layer shader may still need a separate shadow after a successful
    // unit. A failed unit needs both standalone variants in generation order.
    if f["combine"] == true && f["why"].is_null() {
        let n = plan["separate"]
            .as_u64()
            .context("Missing separate count")? as usize;
        combined["optional"] = json!(&separate[..n]);
        attempts.push(combined);
    }
    plain["optional"] = Value::Array(separate);
    attempts.push(plain);
    Ok(json!({"attempts":attempts, "targets":f["targets"], "why":f["why"]}))
}

fn pixel(f: &Value) -> Result<Value> {
    let plan = &f["plan"];
    let mut attempts = Vec::new();
    for choice in rows(plan, "attempts")? {
        let mut candidate = base(&json!([choice["job"]]), &[]);
        let mut fields = Vec::new();
        for field in rows(choice, "fields")? {
            let name = field.as_str().context("Missing pixel field")?;
            // Fetch calls include ordered, nested metadata. Keep it local.
            let value = match name {
                "fetch" => Value::Null,
                "entry_u_side" => Value::Bool(true),
                _ => json!({"entries":f["side"][name]}),
            };
            fields.push((name, value));
        }
        candidate["fields"] = json!(fields);
        for key in ["drop", "stats"] {
            candidate[key] = choice[key].clone();
        }
        candidate["retry"] = choice["failure"].clone();
        candidate["failure"] = json!(if choice["failure"] == "fetch" {
            "the readable-tile version does not build ({}): its draws go without the tile read"
        } else {
            "the side library (alpha test, logic operation, typed outputs) does not build ({}): its draws go without the alpha test and logic operation, its typed outputs come from <key>_b"
        });
        attempts.push(candidate);
    }
    let mut plain = base(&json!([plan["plain"]]), &[]);
    plain["prune"] = plan["drop"].clone();
    plain["before"] = json!([["side", "not generated", plan["skip"]]]);
    attempts.push(plain);
    let pv = json!({
        "job":plan["per_vertex"],"before":[],"after":[["pv","generated",1]],
        "failure":"pre-Apple10 per-vertex side library (<key>_bpv) does not build ({})",
        "rewrite":"pre-Apple10 per-vertex side library rewrite failed ({})",
        "kind":"pv","field":"per_vertex_lib","value":true,"dirs":plan["targets"],"suffix":"_bpv"
    });
    Ok(json!({"attempts":attempts, "targets":plan["targets"], "optional":[pv], "why":null}))
}

fn geometry_header(f: &Value, suffix: &str) -> Result<Vec<(&'static str, Value)>> {
    let key = text(f, "key")?;
    Ok(vec![
        ("key", json!(format!("{key}{suffix}"))),
        ("route", json!("B")),
        ("chain", f["chain"].clone()),
        ("dm_ctl", json!(key)),
        ("source", f["origin"].clone()),
        ("pc_paired", f["pc"].clone()),
        ("stage", json!("gs")),
    ])
}

fn slice(f: &Value) -> Result<Value> {
    let mut fields = geometry_header(f, "_b")?;
    fields.extend([
        ("gs_slice", Value::Null),
        ("notes", json!([])),
        ("drv_reads", json!("")),
        ("drv_unfillable", json!([])),
        ("bindings", json!([])),
    ]);
    Ok(json!(fields))
}

// Populate ordered headers once for all topologies. Runtime fields such as
// the translator's stride and the reflection objects keep their original
// dictionaries (including the order of nested keys).
fn geometry(f: &Value) -> Result<Value> {
    let mut plan = crate::finish::run("geometry", f)?;
    let key = text(f, "key")?;
    let mut header = geometry_header(f, "_b")?;
    header.extend([
        ("entry", json!("main0")),
        ("msl_entry_kind", json!("kernel")),
        ("threadgroup_size", json!([32, 1, 1])),
    ]);
    let mut reader = vec![
        ("key", json!(format!("{key}_bgv"))),
        ("route", json!("B")),
        ("chain", f["chain"].clone()),
        ("dm_ctl", json!(key)),
        ("stage", json!("vs")),
        ("entry", json!("main0")),
        ("entry_z", json!("main0_z")),
        ("msl_entry_kind", json!("vertex")),
        ("geometry_reader", json!(true)),
    ];
    let mut kernels = Vec::new();
    for v in rows(&plan, "variants")? {
        let suffix = text(v, "suffix")?;
        let mut outputs = vec![json!([suffix, v["layout"]])];
        if let Some(lean) = v["lean"].as_str() {
            let mut layout = rows(v, "layout")?.to_vec();
            layout.extend([json!(["stride", 1]), json!(["lean", true])]);
            outputs.push(json!([lean, layout]));
        }
        if v["base"] == true {
            let row = rows(v, "layout")?
                .iter()
                .find(|r| r[0] == "output")
                .context("Missing geometry output")?;
            reader.push(("geometry_output", row[1].clone()));
            outputs.push(json!(["_b", v["layout"]]));
        }
        kernels.push(Value::Array(outputs));
    }
    let mut feedback = Vec::new();
    if let Some(tf) = f["tf"].as_array().filter(|v| !v.is_empty()) {
        let strides: Vec<_> = tf
            .iter()
            .map(|s| s.get("stride").cloned().unwrap_or(json!(0)))
            .collect();
        feedback.extend([
            ("entry_tf", json!("main0_tf")),
            ("tf_strides", json!(strides)),
        ]);
    }
    for name in ["kernel", "bounded", "reader"] {
        let mut passes = rewrites(&plan[name])?;
        if name != "reader" {
            passes.extend([pass("apply", ""), pass("sparse_storage_inline", "")]);
        }
        plan[name] = Value::Array(passes);
    }
    plan["header"] = json!(header);
    plan["kernels"] = Value::Array(kernels);
    plan["reader_fields"] = json!(reader);
    plan["feedback"] = json!(feedback);
    Ok(plan)
}

// Each pass has one source input and an optional extra argument. Route
// tuple results to the matching reflection field, ignoring any counters.
// An empty reason propagates a fatal exception to the worker unchanged.
fn pass(name: &str, failure: &str) -> Value {
    scheduled(name, failure, "")
}

fn scheduled(name: &str, failure: &str, marker: &str) -> Value {
    let module = match name {
        "check_msl" => "atomic",
        "pool_arrays" => "reflect",
        "wide_loads" => "wide",
        "apply" => "metalwa",
        "to_stage" => "meshstage",
        "domain" | "hull" => "tess",
        "vs_init" | "vs_layer" | "vs_base_instance" => "entry",
        _ => "rewrite",
    };
    let capture = match name {
        "blend_zero" | "tg_spill" => Some(name),
        "compute_loops" => Some("loop_sites"),
        "domain" | "hull" => Some("tess"),
        _ => None,
    };
    json!([module, name, marker, capture, failure])
}

fn rewrites(items: &Value) -> Result<Vec<Value>> {
    items
        .as_array()
        .context("Missing rewrite schedule")?
        .iter()
        .map(|p| {
            Ok(pass(
                p[0].as_str().context("Missing rewrite")?,
                p[1].as_str().context("Missing rewrite diagnostic")?,
            ))
        })
        .collect()
}

// Workarounds precede kernel lowering. Mesh functions came from compute
// shaders but must not run the ordinary shared-memory and loop rewrites.
fn pipeline(f: &Value) -> Result<Value> {
    let mut plan = crate::finish::run("pipeline", f)?;
    plan["before"] = Value::Array(rewrites(&plan["before"])?);
    let mut post = Vec::new();
    if let Some(tess) = plan["tess"].as_str() {
        post.push(pass(tess, ""));
    }
    if plan["workarounds"] == true {
        post.push(pass("apply", "metal workaround rewrite failed"));
    }
    if f["mesh"].is_string() {
        post.push(pass("to_stage", "mesh stage failed"));
    } else if plan["compute"] == true {
        post.extend([
            pass("tg_spill", "shared memory rewrite failed"),
            pass("compute_loops", "compute loop containment failed"),
            pass("max_threads", ""),
        ]);
    }
    post.extend([
        scheduled("raw_noinline", "", "dmsh_raw_find"),
        scheduled("sparse_storage_inline", "", "dmsh_sparse_storage_"),
    ]);
    if f["shader"] == "vs" {
        post.extend([
            pass("vs_init", ""),
            pass("vs_layer", ""),
            pass("vs_base_instance", ""),
        ]);
    }
    plan["post"] = Value::Array(post);
    Ok(plan)
}

fn resources(f: &Value) -> Result<Value> {
    let mut resources = crate::finish::run("resources", f)?;
    resources[2] = Value::Array(rewrites(&resources[2])?);
    Ok(resources)
}

pub(crate) fn run(action: &str, fields: &Value) -> Result<Value> {
    match action {
        "vertex" => vertex(fields),
        "pixel_jobs" => pixel(fields),
        "slice" => slice(fields),
        "geometry" => geometry(fields),
        "pipeline" => pipeline(fields),
        "resources" => resources(fields),
        _ => bail!("Unknown shader compile stage {action}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_unit_keeps_original_pull_names_and_shadow_order() -> Result<()> {
        let mut request = json!({
            "targets":["mac","ios"],"ios":true,"ios_pull":false,
            "combine":true,"pull":true,"shadow":true,"has_pull":true,"has_vin":true,
            "info":[["entry","main0"],["entry_z",null],["slot",16],["inputs",[2,7]]],
            "shadows":[{"location":7,"sint":18}],
            "whole":[{"entry":"main0_p","entry_z":"main0_pz"},{"entry":"main0_v"},{"entry":"main0_d"}],
            "rest":[{},{"entry":"main0_v"},{"entry":"main0_d"}]
        });
        let choices = vertex(&request)?;
        let combined = &choices["attempts"][0];
        assert_eq!(combined["jobs"][1][1], "rest");
        assert_eq!(combined["optional"], json!([]));
        assert_eq!(
            combined["fields"][0][1],
            json!([
                ["entry", "main0_p"],
                ["entry_z", "main0_pz"],
                ["slot", 16],
                ["inputs", [2, 7]]
            ])
        );
        let fallback = &choices["attempts"][1];
        assert_eq!(fallback["optional"][0]["kind"], "vin");
        assert_eq!(
            fallback["optional"][1]["value"],
            json!([["entry", "main0"], ["slot", 16], ["inputs", [2, 7]]])
        );
        request["why"] = json!("failed to combine");
        assert_eq!(vertex(&request)?["attempts"], json!([fallback]));
        Ok(())
    }

    #[test]
    fn compute_and_mesh_have_distinct_post_processing() -> Result<()> {
        for (mesh, expected) in [
            (
                json!(null),
                vec![
                    "apply",
                    "tg_spill",
                    "compute_loops",
                    "max_threads",
                    "raw_noinline",
                    "sparse_storage_inline",
                ],
            ),
            (
                json!("ms"),
                vec!["apply", "to_stage", "raw_noinline", "sparse_storage_inline"],
            ),
        ] {
            let plan = pipeline(&json!({"shader":"cs","mesh":mesh,"targets":["mac"]}))?;
            let actual = rows(&plan, "post")?
                .iter()
                .map(|p| p[1].as_str().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(actual, expected);
        }
        Ok(())
    }
}
