//! Build pulling vertex shaders and wide-line entry points. Adapted from
//! nxnative dm/gfx/tools/dmsh_pull.py (MIT). Keep the exact MSL layout used
//! by the combined vertex, mesh and per-vertex primitive passes.
use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::{Value, json};
use std::{fmt::Write, sync::LazyLock};

static VERTEX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^vertex \S+ (\w+)\(").unwrap());
static INPUT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^    (float4|uint4|int4) (m_\d+(?:_\d+)*) \[\[attribute\((\d+)\)\]\];$").unwrap()
});
static POSITION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"struct main0_out\n\{[^}]*?float4 (\w+) \[\[position").unwrap());
static OUTPUT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^    (\w+) (\w+)(?: \[\[([^\]]*)\]\])?(?: \[(\d+)\])?;$").unwrap()
});
static PARAM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(.*?(\w+)) \[\[(\w+)(?:\(\d+\))?\]\]$").unwrap());
const ENTRIES: [&str; 2] = ["main0", "main0_z"];
static HEADER: LazyLock<[Regex; 2]> = LazyLock::new(|| {
    ENTRIES.map(|entry| {
        Regex::new(&format!(
            r"\nvertex main0_out {entry}\(main0_in in \[\[stage_in\]\](?:, ([^\n]*))?\)\n\{{\n"
        ))
        .unwrap()
    })
});
static IDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"uint (\w+) \[\[(vertex_id|instance_id|base_instance)\]\]").unwrap()
});

// Translator-generated top-level functions end with an unindented brace.
// Keep empty lines, including an optional trailing newline, exactly.
fn drop_entries(msl: &str, keep: &[&str]) -> String {
    let mut lines = msl.split('\n');
    let mut out = String::with_capacity(msl.len());
    let mut first = true;
    while let Some(line) = lines.next() {
        if line.starts_with("vertex ")
            && let Some(cap) = VERTEX.captures(line)
            && !keep.contains(&&cap[1])
        {
            lines.find(|&s| s == "}");
            continue;
        }
        if !first {
            out.push('\n');
        }
        first = false;
        out.push_str(line);
    }
    out
}

fn params(rest: &str) -> Vec<&str> {
    let mut depth = 0;
    let mut parts: Vec<_> = rest
        .split(|c| {
            match c {
                '<' | '(' => depth += 1,
                '>' | ')' => depth -= 1,
                _ => (),
            }
            c == ',' && depth == 0
        })
        .map(str::trim)
        .collect();
    if parts.last() == Some(&"") {
        parts.pop();
    }
    parts
}

// Interpolate only floating, non-flat outputs. If a declaration cannot be
// classified the ordinary pulling variant remains usable without wide lines.
fn mix_outputs(msl: &str) -> Option<String> {
    let (_, rest) = msl.split_once("\nstruct main0_out\n{\n")?;
    let (fields, _) = rest.split_once("\n};")?;
    let mut out = String::from(
        "\nstatic inline main0_out dm_wl_mix(main0_out a, main0_out b, float t)\n{\n    main0_out r = a;\n",
    );
    for line in fields.split('\n') {
        let field = OUTPUT.captures(line)?;
        if !(field[1].starts_with("float") || field[1].starts_with("half"))
            || field.get(3).is_some_and(|a| a.as_str().contains("flat"))
        {
            continue;
        }
        let name = &field[2];
        if let Some(n) = field.get(4) {
            writeln!(
                out,
                "    for (int i = 0; i < {}; i++) r.{name}[i] = mix(a.{name}[i], b.{name}[i], t);",
                n.as_str()
            )
            .unwrap();
        } else {
            writeln!(out, "    r.{name} = mix(a.{name}, b.{name}, t);").unwrap();
        }
    }
    out.push_str("    return r;\n}\n");
    Some(out)
}

fn wide_line(
    entry: &str,
    params: &[&str],
    body: &str,
    pos: &str,
    instance: &str,
    base: &str,
) -> Option<String> {
    let mut decls = Vec::new();
    let mut args = Vec::new();
    let mut wide = Vec::new();
    for &p in params {
        let cap = PARAM.captures(p)?;
        decls.push(cap.get(1)?.as_str());
        args.push(match &cap[3] {
            "vertex_id" => "{v}",
            "base_vertex" => "uint(dm_wl.base)",
            "buffer" | "texture" | "sampler" | "instance_id" | "base_instance" => {
                cap.get(2)?.as_str()
            }
            _ => return None,
        });
        if !p.ends_with("[[vertex_id]]") && !p.ends_with("[[base_vertex]]") {
            wide.push(p);
        }
    }
    wide.push("uint dm_wcorner [[vertex_id]]");
    wide.push("constant dm_wline& dm_wl [[buffer(15)]]");
    let args = args.join(", ");
    let call = |v: &str| {
        format!(
            "dm_wlb_{entry}(dm_wl_in(dm_lay, {v}, {instance}, {base}), {})",
            args.replace("{v}", v)
        )
    };
    Some(format!(
        r#"
static inline main0_out dm_wlb_{entry}(main0_in in, {})
{{
{body}
vertex main0_out {entry}_wl({})
{{
    bool dm_cut = false; uint3 dm_e = dm_wl_ends(dm_wl, dm_wcorner, dm_cut);
    if (dm_cut) return main0_out{{}};   // a segment with a restart index: nothing drawn
    main0_out out = {}, dm_o = {};
    float4 dm_p = out.{pos}, dm_q = dm_o.{pos};
    float2 dm_t = dm_wl_cut(dm_p, dm_q, dm_wl);
    if (dm_t.x > 1.0f) return main0_out{{}};   // the segment is wholly behind the eye (or the near plane)
    if (dm_t.x > 0.0f) out = dm_wl_mix(out, dm_o, dm_t.x);
    out.{pos} = dm_wl_offset(out.{pos}, mix(dm_q, dm_p, dm_t.y), dm_wl, dm_e.z);
    return out;
}}
"#,
        decls.join(", "),
        wide.join(", "),
        call("dm_e.x"),
        call("dm_e.y")
    ))
}

struct Input<'a> {
    ty: &'a str,
    name: &'a str,
    location: u8,
}

fn fetch(out: &mut String, inputs: &[Input<'_>], [v, i, b]: [&str; 3]) {
    out.push_str("    main0_in in;\n");
    for Input { ty, name, location } in inputs {
        writeln!(
            out,
            "    in.{name} = as_type<{ty}>(dm_fetch(dm_lay, {location}u, {v}, {i}, {b}));"
        )
        .unwrap();
    }
}

// Keep the shader's existing IDs. The extra arguments follow the layout
// block in vertex, instance, base-instance order.
fn signature(rest: &str) -> (Vec<&str>, [&str; 3]) {
    let mut params = params(rest);
    params.push("constant dm_vlayout& dm_lay [[buffer(16)]]");
    let mut ids = [None; 3];
    for cap in IDS.captures_iter(rest) {
        let index = match &cap[2] {
            "vertex_id" => 0,
            "instance_id" => 1,
            _ => 2,
        };
        ids[index].get_or_insert(cap.get(1).unwrap().as_str());
    }
    let mut names = ["dm_vid", "dm_iid", "dm_bi"];
    for (index, decl) in [
        "uint dm_vid [[vertex_id]]",
        "uint dm_iid [[instance_id]]",
        "uint dm_bi [[base_instance]]",
    ]
    .into_iter()
    .enumerate()
    {
        if let Some(id) = ids[index] {
            names[index] = id;
        } else {
            params.push(decl);
        }
    }
    (params, names)
}

fn refused(why: &str) -> Value {
    json!([null, why])
}

fn variant(msl: &str) -> Value {
    const STRUCT: &str = "\nstruct main0_in\n{\n";
    let Some((head, fields, rest)) = msl.split_once(STRUCT).and_then(|(head, s)| {
        s.split_once("\n};")
            .map(|(fields, rest)| (head, fields, rest))
    }) else {
        return refused("no stage input");
    };
    if msl.contains("[[buffer(16)]]") {
        return refused("buffer 16 is taken");
    }
    let mut inputs = Vec::new();
    for line in fields.split('\n') {
        let Some(cap) = INPUT.captures(line) else {
            let detail: String = line.trim().chars().take(60).collect();
            return refused(&format!("an input declaration not understood: {detail}"));
        };
        inputs.push(Input {
            ty: cap.get(1).unwrap().as_str(),
            name: cap.get(2).unwrap().as_str(),
            location: cap[3].parse().unwrap_or(32),
        });
    }
    if inputs.iter().any(|m| m.location >= 32) {
        return refused("an input at attribute 32 or above");
    }
    let pos = POSITION.captures(msl).and_then(|m| m.get(1));
    let mut body = drop_entries(rest, &ENTRIES);
    let mut has_z = false;
    let mut wide = [None, None];
    for (index, entry) in ENTRIES.into_iter().enumerate() {
        let Some(header) = HEADER[index].captures(&body) else {
            if index == 0 {
                return refused("main0 signature not recognized");
            }
            continue;
        };
        let span = header.get(0).unwrap();
        let rest = header.get(1).map_or("", |m| m.as_str());
        let (params, ids) = signature(rest);
        let tail = &body[span.end()..];
        let Some(end) = tail.find("\n}\n") else {
            return refused(&format!("end of {entry} not found"));
        };
        let mut new = format!("\nvertex main0_out {entry}({})\n{{\n", params.join(", "));
        fetch(&mut new, &inputs, ids);
        if let Some(pos) = pos {
            wide[index] = wide_line(
                entry,
                &params,
                &tail[..end + 3],
                pos.as_str(),
                ids[1],
                ids[2],
            );
        }
        body.replace_range(span.range(), &new);
        has_z = index == 1;
    }
    let Some((prefix, suffix)) = head.split_once("using namespace metal;") else {
        return refused("no \"using namespace metal;\"");
    };
    let mix = if wide.iter().any(Option::is_some) {
        mix_outputs(msl)
    } else {
        None
    };
    let wrappers = if mix.is_some() {
        wide.iter().flatten().map(String::len).sum::<usize>()
    } else {
        0
    };
    let mut after =
        String::with_capacity(suffix.len() + fields.len() + body.len() + wrappers + 256);
    after.push_str(suffix);
    after.push_str(STRUCT);
    for Input { ty, name, .. } in &inputs {
        writeln!(after, "    {ty} {name};").unwrap();
    }
    after.push_str("};");
    after.push_str(&body);
    // Pairs retain the pinned reflection field order through JSON.
    let mut info = vec![
        json!(["entry", "main0"]),
        json!(["entry_z", has_z.then_some("main0_z")]),
        json!(["slot", 16]),
        json!([
            "inputs",
            inputs.iter().map(|m| m.location).collect::<Vec<_>>()
        ]),
    ];
    if let Some(mix) = &mix {
        after.push_str("\nstatic inline main0_in dm_wl_in(constant dm_vlayout& dm_lay, uint dm_v, uint dm_i, uint dm_b)\n{\n");
        fetch(&mut after, &inputs, ["dm_v", "dm_i", "dm_b"]);
        after.push_str("    return in;\n}\n");
        after.push_str(mix);
        for code in wide.iter().flatten() {
            after.push_str(code);
        }
        if wide[0].is_some() {
            info.push(json!(["entry_wl", "main0_wl"]));
            info.push(json!([
                "entry_z_wl",
                wide[1].as_ref().map(|_| "main0_z_wl")
            ]));
        }
    }
    let before = format!("{prefix}using namespace metal;\n\n");
    let parts = Value::Array(vec![
        Value::String(before),
        json!(mix.is_some()),
        Value::String(after),
    ]);
    Value::Array(vec![parts, Value::Array(info)])
}

pub(crate) fn run(action: &str, req: &Value) -> Result<Value> {
    let source = req["msl"]
        .as_str()
        .context("Missing vertex shader source")?;
    match action {
        "variant" => Ok(variant(source)),
        "drop_entries" => {
            let keep = req["keep"]
                .as_array()
                .context("Missing vertex entry list")?
                .iter()
                .map(|name| name.as_str().context("Expected vertex entry name"))
                .collect::<Result<Vec<_>>>()?;
            Ok(Value::String(drop_entries(source, &keep)))
        }
        _ => bail!("Unknown vertex pulling operation {action}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_depth_entry_supports_wide_lines() -> Result<()> {
        let msl = concat!(
            "using namespace metal;\nstruct main0_out\n{\n    float4 p [[position]];\n};",
            "\nstruct main0_in\n{\n    uint4 m_1_0 [[attribute(31)]];\n};",
            "\nvertex main0_out main0(main0_in in [[stage_in]], uint view [[amplification_id]])",
            "\n{\n    return {};\n}\n",
            "\nvertex main0_out main0_z(main0_in in [[stage_in]], uint v [[vertex_id]])",
            "\n{\n    return {};\n}\n",
        );
        let result = run("variant", &json!({"msl":msl}))?;
        assert_eq!(result[0][1], true);
        let suffix = result[0][2].as_str().unwrap();
        assert!(suffix.contains("dm_fetch(dm_lay, 31u, v, dm_iid, dm_bi)"));
        assert!(suffix.contains("main0_z_wl("));
        assert!(!suffix.contains("main0_wl("));
        // Reflection advertises wide lines only if main0 can draw them.
        assert_eq!(
            result[1],
            json!([
                ["entry", "main0"],
                ["entry_z", "main0_z"],
                ["slot", 16],
                ["inputs", [31]]
            ])
        );
        Ok(())
    }

    #[test]
    fn filter_preserves_empty_lines_and_rejects_invalid_requests() -> Result<()> {
        let mut req = json!({"msl":"\nvertex void other()\n{\n    }\n}\n\nend", "keep":[]});
        assert_eq!(run("drop_entries", &req)?, "\n\nend");
        req["keep"] = json!([42]);
        assert!(run("drop_entries", &req).is_err());
        assert!(run("variant", &Value::Null).is_err());
        assert!(run("unknown", &req).is_err());
        Ok(())
    }
}
