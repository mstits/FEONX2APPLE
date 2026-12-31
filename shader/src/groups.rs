//! Library plans for the pinned dmsh_build worker. Keep MSL in the worker:
//! each compile refers to a source by name. Cut groups are ordered exactly
//! like their output libraries, excluding the implicit base library.
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{CString, c_char},
    fmt::Write,
    panic::catch_unwind,
    ptr, slice,
    sync::LazyLock,
};

static LAYER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^vertex \S+ main0_l\(").unwrap());
static TYPED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bfragment\s+main0_out_u\s+main0_u\s*\(").unwrap());
static LOCATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[\[user\(locn([0-9]+)\)").unwrap());

fn flag(fields: &Value, key: &str) -> Result<bool> {
    fields[key]
        .as_bool()
        .with_context(|| format!("Missing library flag {key}"))
}

fn targets(fields: &Value) -> Result<Vec<&'static str>> {
    let active = fields["targets"]
        .as_array()
        .context("Expected shader targets")?;
    Ok(["mac", "ios"]
        .into_iter()
        .filter(|t| active.iter().any(|v| v == t))
        .collect())
}

fn locations(source: &str) -> Result<BTreeSet<u64>> {
    LOCATION
        .captures_iter(source)
        .map(|c| c[1].parse().context("Invalid shader location"))
        .collect()
}

fn indices(list: &Value) -> Result<BTreeSet<u64>> {
    list.as_array()
        .context("Expected location list")?
        .iter()
        .map(|v| v.as_u64().context("Invalid location"))
        .collect()
}

// Take the union after filling in each partner's missing declarations.
// A default applied after the union would miss one partner's full read.
fn reads(fields: &Value) -> Result<Value> {
    let partners = fields["partners"]
        .as_array()
        .context("Expected partner list")?;
    if partners.is_empty() {
        return Ok(Value::Null);
    }
    let mut merged = BTreeMap::<u64, u64>::new();
    for partner in partners {
        let mut declared = indices(&partner[1])?;
        for pair in partner[0].as_array().context("Expected SPH inputs")? {
            let n = pair[0].as_u64().context("Invalid SPH location")?;
            let mask = pair[1]
                .as_u64()
                .filter(|&v| v <= 15)
                .context("Invalid SPH mask")?;
            declared.remove(&n);
            *merged.entry(n).or_default() |= mask;
        }
        for n in declared {
            merged.insert(n, 15);
        }
    }
    Ok(json!(merged.into_iter().collect::<Vec<_>>()))
}

fn pad(source: &str, fields: &Value) -> Result<Value> {
    const INIT: &str = "main0_out out = {};";
    let want = indices(&fields["want"])?;
    let have = locations(source)?;
    let missing: Vec<_> = want.difference(&have).copied().collect();
    let Some(start) = source.find("struct main0_out\n{\n") else {
        return Ok(Value::Null);
    };
    let Some(end) = source[start..].find("\n};").map(|n| n + start) else {
        return Ok(Value::Null);
    };
    let Some(init) = source.find(INIT).map(|n| n + INIT.len()) else {
        return Ok(Value::Null);
    };
    if missing.is_empty() {
        return Ok(Value::Null);
    }
    let (mut members, mut defaults) = (String::new(), String::new());
    for n in &missing {
        write!(members, "\n    float4 dm_pad{n} [[user(locn{n})]];")?;
        write!(
            defaults,
            "\n    out.dm_pad{n} = float4(0.0, 0.0, 0.0, 1.0);"
        )?;
    }
    let mut src = String::with_capacity(source.len() + members.len() + defaults.len());
    src.push_str(source);
    src.insert_str(end, &members);
    src.insert_str(
        if end < init {
            init + members.len()
        } else {
            init
        },
        &defaults,
    );
    Ok(json!([src, missing]))
}

fn vertex_shape(source: &str, fields: &Value) -> Result<Value> {
    let pull = flag(fields, "pull")? && fields["info"].is_object();
    let combine = pull || fields["info"] == "no stage input";
    // A layer shader must compile its shadow variant separately because
    // that variant repeats main0_l in the base namespace.
    let shadow = combine && flag(fields, "shadow")? && !LAYER.is_match(source);
    Ok(json!([combine, pull, shadow]))
}

fn vertex_unit(target: &str, source: &str, maps: &Value) -> Result<Value> {
    let mut names = vec!["_b"];
    let mut groups = Vec::new();
    if !maps.is_null() {
        let maps = maps.as_array().context("Missing vertex entry maps")?;
        ensure!(maps.len() == 3, "Expected three vertex entry maps");
        for (name, entries) in ["_bp", "_bv", "_bd"].into_iter().zip(maps) {
            let entries = entries.as_object().context("Invalid vertex entry map")?;
            if !entries.is_empty() {
                names.push(name);
                let group = entries
                    .values()
                    .map(|s| s.as_str().context("Invalid vertex entry"))
                    .collect::<Result<BTreeSet<_>>>()?;
                groups.push(group);
            }
        }
    }
    if groups.is_empty() {
        Ok(json!([[target], null, null, names, null]))
    } else {
        Ok(json!([
            [target],
            source,
            format!("_bu_{target}"),
            names,
            groups
        ]))
    }
}

fn shadow_counts(shadows: &Value) -> Result<(usize, usize)> {
    let rows = shadows.as_array().context("Expected shadow inputs")?;
    Ok((
        rows.len(),
        rows.iter()
            .filter(|v| v.get("sint").is_none() && v.get("uint").is_none())
            .count(),
    ))
}

// Standalone variants run in shadow-then-pull order. The pinned worker
// counts a generated shadow even when its separate compile fails, but
// only counts a successfully compiled pull variant.
fn standalone(fields: &Value, targets: &[&str], ios_pull: bool) -> Result<Value> {
    let mut result = Vec::with_capacity(2);
    for (name, suffix, reason, present) in [
        ("vin", "_bv", "shadows", "has_vin"),
        ("pull", "_bp", "info", "has_pull"),
    ] {
        let compile: Vec<_> = targets
            .iter()
            .filter(|&&t| name != "pull" || t != "ios" || ios_pull)
            .collect();
        let mut before = Vec::new();
        let mut after = Vec::new();
        let mut warning = None;
        let job = if flag(fields, present)? {
            if name == "vin" {
                before.push((name, "generated", 1));
                let (n, float) = shadow_counts(&fields["shadows"])?;
                after.extend([(name, "inputs", n), (name, "float only", float)]);
            } else {
                after.push((name, "generated", 1));
            }
            json!([compile, name, suffix, [suffix], null])
        } else {
            let why = fields[reason]
                .as_str()
                .context("Missing vertex variant diagnostic")?;
            match (name, why) {
                ("vin", "no integer input") => {}
                ("pull", "no stage input") => before.push((name, "no stage input", 1)),
                _ => {
                    before.push((name, "not generated", 1));
                    warning = Some(why);
                }
            }
            Value::Null
        };
        result.push(json!({
            "name":name,"suffix":suffix,"job":job,"warning":warning,
            "before":before,"after":after,
        }));
    }
    Ok(Value::Array(result))
}

fn vertex(fields: &Value) -> Result<Value> {
    let targets = targets(fields)?;
    let pull = flag(fields, "pull")?;
    let shadow = flag(fields, "shadow")?;
    let ios_pull = flag(fields, "ios_pull")?;
    let mut jobs = Vec::new();
    let mut cuts = Vec::new();
    let mut stats = Vec::new();
    let mut reflection = Vec::new();
    if !fields["whole"].is_null() {
        for target in &targets {
            let source = if *target == "ios" && !ios_pull && pull {
                "rest"
            } else {
                "whole"
            };
            let job = vertex_unit(target, source, &fields[source])?;
            if !job[4].is_null() {
                cuts.push(*target);
            }
            jobs.push(job);
        }
        stats.push(("pull", if pull { "generated" } else { "no stage input" }, 1));
        stats.push(("pull", "unit", usize::from(!cuts.is_empty())));
        if pull {
            reflection.push("pull");
        }
        if shadow {
            reflection.push("vin");
            let (n, float) = shadow_counts(&fields["shadows"])?;
            stats.extend([
                ("vin", "generated", 1),
                ("vin", "inputs", n),
                ("vin", "float only", float),
            ]);
        }
        let bias = fields["whole"][2]
            .as_object()
            .is_some_and(|v| !v.is_empty());
        if bias {
            reflection.push("bias_depth");
        }
        stats.push(("bias", if bias { "generated" } else { "not generated" }, 1));
    }
    let fallback = targets
        .iter()
        .map(|t| json!([[t], null, null, ["_b"], null]))
        .collect::<Vec<_>>();
    Ok(json!({
        "jobs":jobs,"cuts":cuts,"stats":stats,"fields":reflection,
        "separate":usize::from(!shadow),"standalone":standalone(fields,&targets,ios_pull)?,
        "fallback":fallback,
    }))
}

fn pixel(source: &str, fields: &Value) -> Result<Value> {
    let targets = targets(fields)?;
    let has_side = !fields["side"].is_null();
    let typed = TYPED.is_match(source);
    let mut names = BTreeSet::new();
    let mut reflection = Vec::new();
    if has_side {
        for kind in ["alpha", "logic"] {
            let entries = fields["side"][kind]
                .as_array()
                .context("Expected fragment entries")?;
            if !entries.is_empty() {
                reflection.push(kind);
                for entry in entries {
                    names.insert(entry.as_str().context("Invalid fragment entry")?);
                }
            }
        }
    }
    if typed {
        names.insert("main0_u");
    }
    let generated = names.iter().any(|&n| !typed || n != "main0_u");
    let mut attempts = Vec::new();
    // If folding fails we can still keep the typed/alpha/logic unit. A
    // shader with only a fetch variant goes straight back to plain MSL.
    for (src, available, fetch) in [
        ("folded", flag(fields, "folded")?, flag(fields, "fetch")?),
        ("side", has_side || typed, false),
    ] {
        if !available {
            continue;
        }
        let mut outputs = vec!["_b"];
        let mut groups = Vec::new();
        let mut drop = Vec::new();
        let mut metadata = reflection.clone();
        if names.is_empty() {
            drop.push("_bx");
        } else {
            outputs.push("_bx");
            groups.push(json!(names));
        }
        if fetch {
            outputs.push("_bf");
            groups.push(json!(["main0_f"]));
            metadata.push("fetch");
        } else {
            drop.push("_bf");
        }
        if typed {
            metadata.push("entry_u_side");
        }
        attempts.push(json!({
            "job":[targets,src,"_bu",outputs,groups],
            "drop":drop,"fields":metadata,
            "stats":[["side","generated",usize::from(generated)],["fetch","generated",usize::from(fetch)]],
            "failure":if fetch {"fetch"} else {"side"},
        }));
    }
    Ok(json!({
        "attempts":attempts, "targets":targets, "plain":[targets,null,null,["_b"],null],
        "skip":usize::from(!has_side), "drop":["_bx","_bf"],
        "per_vertex":source.contains("vertex_value<").then(|| json!([targets,"pv","_bpv",["_bpv"],null])),
    }))
}

pub(crate) fn run(action: &str, fields: &Value) -> Result<Value> {
    match action {
        "vertex" => vertex(fields),
        "reads" => reads(fields),
        _ => bail!("Unknown shader group action {action}"),
    }
}

fn with_source(source: &str, request: &[u8]) -> Result<Value> {
    let (action, fields): (String, Value) = serde_json::from_slice(request)?;
    match action.as_str() {
        "shape" => vertex_shape(source, &fields),
        "pixel" => pixel(source, &fields),
        "locations" => Ok(json!(locations(source)?)),
        "pad" => pad(source, &fields),
        "finish" => crate::finish::reflection(source, &fields),
        _ => bail!("Unknown shader source action {action}"),
    }
}

/// Borrow the source separately from the small JSON metadata to avoid
/// serializing every paired pixel shader and every combined unit.
///
/// # Safety
/// Both buffers must be readable for their specified lengths during this
/// call. Release every non-null result once with feo_shader_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_shader_groups(
    source: *const u8,
    size: usize,
    request: *const u8,
    len: usize,
) -> *mut c_char {
    if source.is_null()
        || request.is_null()
        || size > isize::MAX as usize
        || len > isize::MAX as usize
    {
        return ptr::null_mut();
    }
    catch_unwind(|| {
        // SAFETY: the caller supplies both buffers until the return.
        let source = unsafe { slice::from_raw_parts(source, size) };
        // SAFETY: as above, no borrow is retained.
        let request = unsafe { slice::from_raw_parts(request, len) };
        let result = std::str::from_utf8(source)
            .map_err(anyhow::Error::from)
            .and_then(|s| with_source(s, request));
        let reply = match result {
            Ok(value) => (true, value),
            Err(error) => (false, Value::String(error.to_string())),
        };
        CString::new(serde_json::to_vec(&reply).ok()?).ok()
    })
    .ok()
    .flatten()
    .map_or(ptr::null_mut(), CString::into_raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_and_fetch_fallback() -> Result<()> {
        let fields = json!({
            "targets":["ios","mac"], "side":null, "folded":true, "fetch":true
        });
        let unit = pixel("fragment main0_out_u main0_u (", &fields)?;
        let attempts = &unit["attempts"];
        assert_eq!(attempts[0]["job"][0], json!(["mac", "ios"]));
        assert_eq!(attempts[0]["job"][3], json!(["_b", "_bx", "_bf"]));
        assert_eq!(attempts[0]["job"][4], json!([["main0_u"], ["main0_f"]]));
        assert_eq!(attempts[1]["drop"], json!(["_bf"]));
        assert_eq!(attempts[1]["fields"], json!(["entry_u_side"]));
        assert_eq!(attempts[1]["stats"][0][2], 0);
        let plain = pixel("xfragment main0_out_u main0_u(", &fields)?;
        assert_eq!(plain["attempts"].as_array().unwrap().len(), 1);
        assert_eq!(plain["attempts"][0]["drop"], json!(["_bx"]));
        Ok(())
    }

    #[test]
    fn pulling_disabled_on_one_target() -> Result<()> {
        let unit = vertex(&json!({
            "targets":["ios","mac"], "pull":true, "shadow":false, "ios_pull":false,
            "has_vin":false,"has_pull":true,"shadows":"no integer input",
            "whole":[{"entry":"main0_p","entry_z":"main0_zp"},{},{}], "rest":null
        }))?;
        assert_eq!(unit["cuts"], json!(["mac"]));
        assert_eq!(unit["jobs"][0][3], json!(["_b", "_bp"]));
        assert_eq!(unit["jobs"][1], json!([["ios"], null, null, ["_b"], null]));
        assert_eq!(unit["standalone"][1]["job"][0], json!(["mac"]));
        assert!(vertex_unit("mac", "whole", &json!([{}, {}])).is_err());
        Ok(())
    }

    #[test]
    fn missing_partner_records_force_full_reads() -> Result<()> {
        assert_eq!(reads(&json!({"partners":[]}))?, Value::Null);
        assert_eq!(reads(&json!({"partners":[[[],[]]]}))?, json!([]));
        assert_eq!(
            reads(&json!({"partners":[[[[5,1],[6,2]],[5]],[[[5,4]],[6,9]]]}))?,
            json!([[5, 5], [6, 15], [9, 15]])
        );
        assert!(reads(&json!({"partners":[[[[1,16]],[]]]})).is_err());
        let src = "struct main0_out\n{\n    float4 a [[user(locn5)]];\n};\nmain0_out out = {};";
        let padded = pad(src, &json!({"want":[9,6,9,5]}))?;
        assert_eq!(padded[1], json!([6, 9]));
        assert_eq!(
            pad(padded[0].as_str().unwrap(), &json!({"want":[6,9,5]}))?,
            Value::Null
        );
        Ok(())
    }

    #[test]
    fn rejects_malformed_requests() {
        assert!(with_source("", br#"["unknown",{}]"#).is_err());
        assert!(with_source("", br#"["shape",{}]"#).is_err());
        assert!(run("vertex", &Value::Null).is_err());
        // SAFETY: neither invalid size nor null pointer is dereferenced.
        unsafe {
            assert!(feo_shader_groups(ptr::null(), 0, ptr::null(), 0).is_null());
            assert!(feo_shader_groups(b"x".as_ptr(), usize::MAX, b"y".as_ptr(), 1).is_null());
        }
    }
}
