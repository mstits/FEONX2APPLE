//! Generate the alpha test for translated Metal fragment entry points.
use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::{Value, json};
use std::{fmt::Write, sync::LazyLock};

// SPIRV-Cross can emit an ordinary floating point output or conditional
// alternatives that carry its bits in a signed or unsigned attachment.
type Colour<'a> = (&'a str, &'a str, Option<&'a str>);

fn output<'a>(msl: &'a str, name: &str) -> Option<&'a str> {
    msl.match_indices("struct ").find_map(|(offset, prefix)| {
        let rest = msl[offset + prefix.len()..].strip_prefix(name)?;
        let fields = rest.trim_start().strip_prefix('{')?;
        Some(fields.split_once("};")?.0)
    })
}

fn colours(body: &str) -> Vec<Colour<'_>> {
    static FIELD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)^\s*(float4|half4|uint4|int4)\s+([\pL\pN_]+)\s*",
            r"\[\[color\(0\)(?:, index\(0\))?",
            r"(?:, function_constant\(([\pL\pN_]+)\))?\]\];"
        ))
        .unwrap()
    });
    FIELD
        .captures_iter(body)
        .map(|m| {
            (
                m.get(1).unwrap().as_str(),
                m.get(2).unwrap().as_str(),
                m.get(3).map(|v| v.as_str()),
            )
        })
        .collect()
}

fn integer(ty: &str) -> bool {
    matches!(ty, "uint4" | "int4")
}

fn text<'a>(obj: &'a Value, field: &str) -> Result<&'a str> {
    obj[field]
        .as_str()
        .with_context(|| format!("Missing alpha shader field {field}"))
}

fn entry(msl: &str, e: &Value, slot: u64) -> Result<Value> {
    let ret = text(e, "ret")?;
    let fields = colours(output(msl, ret).unwrap_or_default());
    if fields.is_empty() {
        return Ok(Value::Null);
    }
    let attr = text(e, "attr")?;
    let name = text(e, "name")?;
    let args = text(e, "args")?;
    let mut source = format!("{attr}fragment {ret} {name}_a(");
    for param in e["params"]
        .as_array()
        .context("Missing fragment parameters")?
    {
        let declaration = param.as_str().context("Invalid fragment parameter")?;
        write!(source, "{declaration}, ")?;
    }
    writeln!(
        source,
        "constant dm_alpha_state& dm_alpha [[buffer({slot})]])"
    )?;
    writeln!(source, "{{\n    {ret} dm_r = dm_body_{name}({args});")?;
    source.push_str("    float dm_a = 1.0f;");
    for (ty, field, guard) in fields {
        if let Some(condition) = guard {
            write!(source, " if ({condition})")?;
        }
        let cast = if integer(ty) {
            "as_type<float>"
        } else {
            "float"
        };
        write!(source, " dm_a = {cast}(dm_r.{field}.w);")?;
    }
    source.push_str(
        "\n    if (!dm_alpha_pass(dm_a, dm_alpha)) discard_fragment();\n    return dm_r;\n}\n",
    );
    Ok(Value::String(source))
}

pub(crate) fn run(action: &str, req: &Value) -> Result<Value> {
    let msl = text(req, "msl")?;
    if action == "colour0" {
        let body = output(msl, text(req, "ret")?).unwrap_or_default();
        return Ok(json!(colours(body)));
    }
    let slot = req["slot"].as_u64().context("Invalid alpha buffer slot")?;
    match action {
        "entry" => return entry(msl, &req["entry"], slot),
        "refused" | "test" => (),
        _ => bail!("Unknown alpha shader action {action}"),
    }
    let reject = |reason: &str| {
        if action == "refused" {
            Value::String(reason.to_owned())
        } else {
            Value::Null
        }
    };
    let Some(body) = output(msl, "main0_out") else {
        return Ok(reject("no colour output"));
    };
    let fields = colours(body);
    if fields.is_empty() || matches!(fields.as_slice(), [(ty, _, _)] if integer(ty)) {
        return Ok(reject(if body.contains("[[color(0)]]") {
            "colour 0 has no float alpha"
        } else {
            "no colour 0 output"
        }));
    }
    if msl.contains(&format!("[[buffer({slot})]]")) {
        return Ok(reject(&format!("fragment buffer {slot} is taken")));
    }
    if action == "test" {
        let mut plain = fields.into_iter().filter(|field| field.2.is_none());
        if let Some((ty, member, _)) = plain.next()
            && !integer(ty)
            && plain.next().is_none()
        {
            let var = text(req, "var")?;
            return Ok(Value::String(format!(
                "if (!dm_alpha_pass(float({var}.{member}.w), dm_alpha)) discard_fragment();"
            )));
        }
    }
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unguarded_float_and_conditional_integer() -> Result<()> {
        let req = json!({
            "msl": "struct main0_out { half4 c [[color(0)]];\nuint4 q [[color(0), index(0), function_constant(bits)]]; };",
            "var":"out", "slot":12,
            "entry":{"ret":"main0_out","name":"sample","attr":"","args":"","params":[]}
        });
        assert_eq!(run("refused", &req)?, Value::Null);
        assert!(
            run("test", &req)?
                .as_str()
                .unwrap()
                .contains("float(out.c.w)")
        );
        let entry = run("entry", &req)?;
        let msl = entry.as_str().unwrap();
        assert!(msl.contains("sample_a(constant dm_alpha_state& dm_alpha [[buffer(12)]])"));
        assert!(msl.contains("if (bits) dm_a = as_type<float>(dm_r.q.w);"));
        Ok(())
    }

    #[test]
    fn reserved_buffer_prevents_injection() -> Result<()> {
        let req = json!({
            "msl":"struct main0_out { float4 c [[color(0)]]; };\nconstant uint& u [[buffer(8)]]",
            "slot":8
        });
        assert_eq!(run("refused", &req)?, "fragment buffer 8 is taken");
        assert_eq!(run("test", &req)?, Value::Null);
        Ok(())
    }
}
