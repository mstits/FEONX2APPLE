//! Shadow vertex attributes for mixed floating, signed and unsigned fetches.
use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::{borrow::Cow, collections::HashSet, fmt::Write, sync::LazyLock};

const SLOTS: usize = 31;

static MEMBER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^    (float4|uint4|int4) (m_\d+(?:_\d+)*) \[\[attribute\((\d+)\)\]\];$").unwrap()
});
static ENTRY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\nvertex main0_out (main0(?:_z)?)\(main0_in in \[\[stage_in\]\]([^\n]*)\)\n\{\n")
        .unwrap()
});
static CAST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bas_type<u?int\d?>\(\s*").unwrap());
static OPERAND: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([A-Za-z_]\w*)(?:\.(\w+))?").unwrap());
static ALIAS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(?:float|u?int)\d?\s+([A-Za-z_]\w*)\s*=\s*in\.(\w+)").unwrap());

// The translator orders negative zero before positive zero by testing the
// underlying bits. Those tests alone never imply an integer vertex format.
// Check the captured temporary names explicitly to avoid backtracking.
static ZERO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?m)^[ \t]+int (_\w+) = as_type<int>\([^\n]+\) << 1;\n",
        r"[ \t]+bool _\w+ = (_\w+) == 0;\n",
        r"|^[ \t]+int (_\w+) = as_type<int>\([^\n]+\) \| as_type<int>\([^\n]+\);\n",
        r"[ \t]+int (_\w+) = (_\w+) << 1;\n",
        r"[ \t]+bool (_\w+) = (_\w+) == 0;\n",
        r"(?:[ \t]+float _\w+ = precise::(?:min|max)\([^\n]+\n)?",
        r"(?:[ \t]+int _\w+ = as_type<int>\([^\n]+\) & as_type<int>\([^\n]+\);\n)?",
        r"([ \t]+(?:int|float) _\w+ = (_\w+) \? [^\n]+\n)?",
    ))
    .unwrap()
});

fn without_signed_zero(body: &str) -> Cow<'_, str> {
    if !body.contains(" << 1;\n") {
        return Cow::Borrowed(body);
    }
    let mut out = String::new();
    let mut cursor = 0;
    for cap in ZERO.captures_iter(body) {
        let block = cap.get(0).unwrap();
        let mut end = block.end();
        if cap.get(1).is_some() {
            if cap[1] != cap[2] {
                continue;
            }
        } else {
            if cap[3] != cap[5] || cap[4] != cap[7] {
                continue;
            }
            if let Some(tail) = cap.get(8)
                && cap[6] != cap[9]
            {
                end = tail.start();
            }
        }
        out.push_str(&body[cursor..block.start()]);
        cursor = end;
    }
    if cursor == 0 {
        return Cow::Borrowed(body);
    }
    out.push_str(&body[cursor..]);
    Cow::Owned(out)
}

#[derive(Clone, Copy)]
struct Member<'a> {
    ty: &'a str,
    name: &'a str,
    location: usize,
}

fn cast_inputs<'a>(members: &[Member<'a>], body: &str) -> Vec<Member<'a>> {
    if !body.contains("as_type<") || !members.iter().any(|m| m.ty == "float4") {
        return Vec::new();
    }
    let scan = without_signed_zero(body);
    let mut names = HashSet::new();
    let mut fields = HashSet::new();
    // Match only through the opening parenthesis, so nested casts stay visible.
    for start in CAST.find_iter(&scan) {
        if let Some(op) = OPERAND.captures(&scan[start.end()..]) {
            let name = op.get(1).unwrap().as_str();
            names.insert(name);
            if name == "in"
                && let Some(field) = op.get(2)
            {
                fields.insert(field.as_str());
            }
        }
    }
    if names.is_empty() {
        return Vec::new();
    }
    for alias in ALIAS.captures_iter(&scan) {
        if names.contains(&alias[1]) {
            fields.insert(alias.get(2).unwrap().as_str());
        }
    }
    members
        .iter()
        .copied()
        .filter(|m| m.ty == "float4" && fields.contains(m.name))
        .collect()
}

struct Shadow {
    location: usize,
    first: (&'static str, usize),
    second: Option<(&'static str, usize)>,
}

impl Shadow {
    // Send pairs rather than a sorted JSON object to preserve reflection order.
    fn reflection(&self) -> Value {
        let mut row = vec![json!(["location", self.location]), json!(self.first)];
        if let Some(other) = self.second {
            row.push(json!(other));
        }
        Value::Array(row)
    }
}

fn allocate(
    members: &[Member<'_>],
    free: &mut impl Iterator<Item = usize>,
    decl: &mut String,
    shadows: &mut Vec<Shadow>,
) {
    // Give the whole group its common conversion before allocating the
    // secondary conversion. The integer group has priority over float casts.
    let start = shadows.len();
    for (m, slot) in members.iter().zip(&mut *free) {
        let (ty, suffix, key) = if m.ty == "float4" {
            ("uint4", "vu", "uint")
        } else {
            ("float4", "vf", "float")
        };
        writeln!(decl, "    {ty} {}_{suffix} [[attribute({slot})]];", m.name).unwrap();
        shadows.push(Shadow {
            location: m.location,
            first: (key, slot),
            second: None,
        });
    }
    for ((m, shadow), slot) in members.iter().zip(&mut shadows[start..]).zip(free) {
        let (ty, suffix, key) = match m.ty {
            "float4" => ("int4", "vs", "sint"),
            "int4" => ("uint4", "vo", "uint"),
            _ => ("int4", "vo", "sint"),
        };
        writeln!(decl, "    {ty} {}_{suffix} [[attribute({slot})]];", m.name).unwrap();
        shadow.second = Some((key, slot));
    }
}

fn prologue(members: &[Member<'_>], shadows: &[Shadow]) -> String {
    let mut by_slot = [None; SLOTS];
    for s in shadows {
        by_slot[s.location] = Some(s);
    }
    let mut code = String::from("    main0_in in = {};\n");
    for &Member { ty, name, location } in members {
        let Some(s) = by_slot[location] else {
            writeln!(code, "    in.{name} = dm_in.{name};").unwrap();
            continue;
        };
        if ty == "float4" {
            write!(
                code,
                "    in.{name} = as_type<float4>(as_type<uint4>(dm_in.{name})"
            )
            .unwrap();
            let has = |key| s.first.0 == key || s.second.is_some_and(|item| item.0 == key);
            if has("uint") {
                write!(code, " | dm_in.{name}_vu").unwrap();
            }
            if has("sint") {
                write!(code, " | as_type<uint4>(dm_in.{name}_vs)").unwrap();
            }
            code.push_str(");\n");
        } else {
            write!(
                code,
                "    in.{name} = dm_in.{name} | as_type<{ty}>(dm_in.{name}_vf)"
            )
            .unwrap();
            if s.second.is_some() || s.first.0 == "uint" {
                write!(code, " | as_type<{ty}>(dm_in.{name}_vo)").unwrap();
            }
            code.push_str(";\n");
        }
    }
    code
}

fn refused(why: &str) -> Value {
    json!([null, why])
}

fn variant(msl: &str) -> Value {
    let Some((fields, rest)) = msl
        .split_once("\nstruct main0_in\n{\n")
        .and_then(|(_, text)| text.split_once("\n};"))
    else {
        return refused(if msl.contains("[[stage_in]]") {
            "no main0_in struct"
        } else {
            "no integer input"
        });
    };
    let mut members = Vec::new();
    for line in fields.split('\n') {
        let Some(m) = MEMBER.captures(line) else {
            let detail: String = line.trim().chars().take(60).collect();
            return refused(&format!("an input declaration not understood: {detail}"));
        };
        members.push(Member {
            ty: m.get(1).unwrap().as_str(),
            name: m.get(2).unwrap().as_str(),
            location: m[3].parse().unwrap_or(SLOTS),
        });
    }
    let body = match rest.find("\nvertex void main0_tf(") {
        Some(end) => &rest[..=end],
        None => rest,
    };
    let ints: Vec<_> = members
        .iter()
        .copied()
        .filter(|m| m.ty != "float4")
        .collect();
    let floats = cast_inputs(&members, body);
    if ints.is_empty() && floats.is_empty() {
        return refused("no integer input");
    }
    let mut used = 0_u32;
    for m in &members {
        if m.location >= SLOTS {
            return refused("an input at attribute 31 or above");
        }
        used |= 1 << m.location;
    }
    let mut free = (16..SLOTS).chain(0..16).filter(|s| used & (1 << s) == 0);
    let mut output = String::with_capacity(msl.len() + fields.len() * 4);
    output.push_str(&msl[..msl.len() - rest.len()]);
    output.push_str("\n\nstruct main0_in_v\n{\n");
    output.push_str(fields);
    output.push('\n');
    let mut shadows = Vec::new();
    allocate(&ints, &mut free, &mut output, &mut shadows);
    allocate(&floats, &mut free, &mut output, &mut shadows);
    if shadows.is_empty() {
        return refused("no free attribute slots for shadow inputs");
    }
    output.push_str("};");
    let setup = prologue(&members, &shadows);
    let mut cursor = 0;
    let mut seen = [false; 2];
    for entry in ENTRY.captures_iter(body) {
        let z = usize::from(&entry[1] == "main0_z");
        if seen[z] {
            continue;
        }
        let span = entry.get(0).unwrap();
        output.push_str(&body[cursor..span.start()]);
        write!(
            output,
            "\nvertex main0_out {}(main0_in_v dm_in [[stage_in]]{})\n{{\n{setup}",
            &entry[1], &entry[2]
        )
        .unwrap();
        cursor = span.end();
        seen[z] = true;
    }
    if !seen[0] {
        return refused("main0 signature not recognized");
    }
    output.push_str(&body[cursor..]);
    Value::Array(vec![
        Value::String(output),
        Value::Array(shadows.iter().map(Shadow::reflection).collect()),
    ])
}

pub(crate) fn run(action: &str, req: &Value) -> Result<Value> {
    ensure!(
        action == "variant",
        "Unknown vertex input operation {action}"
    );
    Ok(variant(
        req["msl"]
            .as_str()
            .context("Missing vertex shader source")?,
    ))
}
