//! Translate fragment outputs to Metal logic-operation reads and writes.
//! Buffer and function constant numbers come from the host's shader ABI.
use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::{Value, json};
use std::{collections::BTreeSet, fmt::Write, sync::LazyLock};

static FETCH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[\[color\([0-9]+\)\]\]\s*[,)]").unwrap());

static OUTPUT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?m)^\s*((?:float|uint)[234]?)\s+([\p{L}\p{N}_]+)\s*",
        r"\[\[color\(([0-9]+)\)(?:, function_constant\(([\p{L}\p{N}_]+)\))?\]\];",
    ))
    .unwrap()
});

fn text<'a>(args: &'a Value, name: &str) -> Result<&'a str> {
    args[name]
        .as_str()
        .with_context(|| format!("Expected logic shader field {name}"))
}

fn number(value: &Value) -> Result<u64> {
    value
        .as_u64()
        .context("Expected unsigned logic shader index")
}

fn declarations(args: &Value) -> Result<String> {
    let first = number(&args["first"])?;
    let mut targets = args["targets"]
        .as_array()
        .context("Missing logic targets")?
        .iter()
        .map(number)
        .collect::<Result<Vec<_>>>()?;
    targets.sort_unstable();
    let mut out = String::new();
    for index in targets {
        let id = first
            .checked_add(index)
            .context("Logic function constant overflow")?;
        writeln!(
            out,
            "constant bool dm_lfb{index} [[function_constant({id})]];"
        )?;
    }
    Ok(out)
}

#[derive(Default)]
struct Parts {
    constants: String,
    fetch: Vec<String>,
    apply: Vec<String>,
    targets: BTreeSet<u32>,
}

// A typed fragment can have overlapping members at one color index. Each
// gets its own gate, but the host declares one read constant for that index.
fn parts(members: &str, var: &str, gate: &str) -> Result<Option<Parts>> {
    let mut out = Parts::default();
    for field in OUTPUT.captures_iter(members) {
        let (ty, member) = (&field[1], &field[2]);
        let index = field[3].parse::<u32>()?;
        let fc = field.get(4).map(|m| m.as_str());
        let mut enabled = format!("dm_lfb{index}");
        if fc.is_some() || !gate.is_empty() {
            write!(enabled, "_{}", fc.unwrap_or("on"))?;
            write!(out.constants, "constant bool {enabled} = dm_lfb{index}")?;
            for flag in [fc.unwrap_or_default(), gate] {
                if !flag.is_empty() {
                    write!(out.constants, " && {flag}")?;
                }
            }
            out.constants.push_str(";\n");
        }
        let (scalar, zero, op) = if ty.starts_with("uint") {
            ("uint", ", 0u", "dm_logic")
        } else {
            ("float", ", 0.0f", "dm_logic_norm")
        };
        let width = match ty.as_bytes().last() {
            Some(b'2') => 2,
            Some(b'3') => 3,
            Some(b'4') => 4,
            _ => 1,
        };
        let pad = zero.repeat(4 - width);
        let select = ["", ".x", ".xy", ".xyz", ""][width];
        let dst = enabled.replace("dm_lfb", "dm_fb");
        out.fetch.push(format!(
            "{scalar}4 {dst} [[color({index}), function_constant({enabled})]]"
        ));
        out.apply.push(format!("if ({enabled}) {var}.{member} = {ty}({op}({scalar}4({var}.{member}{pad}), {dst}, dm_lop, {index}u){select});"));
        out.targets.insert(index);
    }
    Ok((!out.targets.is_empty()).then_some(out))
}

fn entry(req: &Value) -> Result<Value> {
    let e = &req["entry"];
    if text(e, "name")? != "main0" {
        return Ok(Value::Null);
    }
    let ret = text(e, "ret")?;
    let source = text(req, "msl")?;
    // Return types are identifiers from the entry reader. A literal search
    // avoids compiling a new expression for each shader's result type.
    let head = format!("struct {ret}");
    let Some(body) = source
        .match_indices(&head)
        .find_map(|(i, _)| source[i + head.len()..].trim_start().strip_prefix('{'))
        .and_then(|tail| tail.split_once("};"))
        .map(|(body, _)| body)
    else {
        return Ok(Value::Null);
    };
    let Some(mut parts) = parts(body, "dm_r", "")? else {
        return Ok(Value::Null);
    };
    let buffer = number(&req["buffer"])?;
    parts.fetch.push(format!(
        "constant dm_logic_state& dm_lop [[buffer({buffer})]]"
    ));
    let mut params = e["params"]
        .as_array()
        .context("Missing fragment parameters")?
        .iter()
        .map(|v| v.as_str().context("Invalid fragment parameter"))
        .collect::<Result<Vec<_>>>()?;
    params.extend(parts.fetch.iter().map(String::as_str));
    let mut src = parts.constants;
    let attr = text(e, "attr")?;
    let args = text(e, "args")?;
    writeln!(src, "{attr}fragment {ret} main0_l({})", params.join(", "))?;
    writeln!(src, "{{\n    {ret} dm_r = dm_body_main0({args});")?;
    writeln!(src, "    {}\n    return dm_r;\n}}", parts.apply.join(" "))?;
    Ok(json!([src, parts.targets]))
}

pub(crate) fn run(action: &str, req: &Value) -> Result<Value> {
    match action {
        "refused" => {
            let msl = text(req, "msl")?;
            let buffer = number(&req["buffer"])?;
            if msl.contains(&format!("[[buffer({buffer})]]")) {
                Ok(json!(format!("fragment buffer {buffer} is taken")))
            } else if FETCH.is_match(msl) {
                Ok(json!("an entry point already reads an attachment"))
            } else {
                Ok(Value::Null)
            }
        }
        "constants" => Ok(Value::String(declarations(req)?)),
        "parts" => {
            let gate = req["gate"].as_str().unwrap_or_default();
            Ok(
                match parts(text(req, "members")?, text(req, "var")?, gate)? {
                    Some(p) => json!([p.constants, p.fetch, p.apply, p.targets]),
                    None => Value::Null,
                },
            )
        }
        "entry" => entry(req),
        _ => bail!("Unknown logic shader action {action}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_member_keeps_its_gate_but_shared_targets_appear_once() -> Result<()> {
        let p = parts("uint a [[color(2), function_constant(use_a)]];\nint4 skip [[color(0)]];\nfloat3 b [[color(2)]];", "result", "active")?.unwrap();
        assert_eq!(p.targets, BTreeSet::from([2]));
        assert_eq!(p.fetch.len(), 2);
        assert!(p.constants.contains("dm_lfb2 && use_a && active"));
        assert!(p.constants.contains("dm_lfb2_on = dm_lfb2 && active"));
        assert!(p.apply[0].contains("uint4(result.a, 0u, 0u, 0u)"));
        assert!(p.apply[1].contains("dm_logic_norm(float4(result.b, 0.0f)"));
        Ok(())
    }

    #[test]
    fn reserve_buffer_before_considering_attachment_reads() -> Result<()> {
        let msl = "fragment void f(float4 x [[color(2)]], constant int& i [[buffer(7)]]) {}";
        assert_eq!(
            run("refused", &json!({"msl":msl, "buffer":7}))?,
            "fragment buffer 7 is taken"
        );
        assert_eq!(
            run("refused", &json!({"msl":msl, "buffer":3}))?,
            "an entry point already reads an attachment"
        );
        Ok(())
    }
}
