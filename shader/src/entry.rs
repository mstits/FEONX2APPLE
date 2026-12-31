//! Metal entry points for the NVN translation chain. Keep the raster variant
//! separate from the unculled vertex body used by capture and later stages.
//! Fragment variants share one body and specialize the output register types
//! at pipeline creation.
use anyhow::{Context, Result, bail, ensure};
use regex::{Captures, Regex};
use serde_json::{Value, json};
use std::{fmt::Write, sync::LazyLock};

macro_rules! pattern {
    ($expr:literal) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($expr).unwrap());
        &*RE
    }};
}

const POINT: &str = "out.gl_PointSize";
const POINT_FIELD: &str = "\n    float gl_PointSize [[point_size]];";
const LAYER: &str = "[[render_target_array_index]]";
const DEPTH: &str =
    "out.gl_Position.z = fma(out.gl_Position.z, 0.5, out.gl_Position.w * 0.5);\n    return out;";
const VIEWPORT: &str = "gl_ViewportMask";
const MASK: &str = "dm_vertex_viewport_mask";

fn text<'a>(req: &'a Value, key: &str) -> Result<&'a str> {
    req[key]
        .as_str()
        .with_context(|| format!("Missing entry field {key}"))
}

fn number(req: &Value, key: &str) -> Result<u64> {
    req[key]
        .as_u64()
        .with_context(|| format!("Invalid entry index {key}"))
}

fn main_vertex() -> &'static Regex {
    pattern!(r"\bvertex\s+main0_out\s+main0\s*\(")
}

fn varying() -> &'static Regex {
    pattern!(r"\n    float4 (\w+) \[\[user\(locn(\d+)\)\]\];")
}

// Restrict layer reflection to the original output. A folded geometry slice
// also has a layer declaration, in its own main0l_out.
fn output(src: &str) -> Option<&str> {
    let rest = &src[src.find("struct main0_out\n{\n")?..];
    Some(rest.split_once("\n};")?.0)
}

fn fields(src: &str) -> Option<&str> {
    pattern!(r"(?s)struct main0_out\s*\{(.*?)\};")
        .captures(src)?
        .get(1)
        .map(|m| m.as_str())
}

// Return the range inside the braces, leaving their delimiters in place.
fn body_range(src: &str, open: usize) -> Option<std::ops::Range<usize>> {
    let start = open + 1;
    let mut depth = 1;
    for (i, ch) in src[start..].match_indices(['{', '}']) {
        depth += if ch == "{" { 1 } else { -1 };
        if depth == 0 {
            return Some(start..start + i);
        }
    }
    None
}

fn discard(src: &str) -> Result<String> {
    let header = pattern!(r"(?s)\bvertex\s+main0_out\s+main0\s*\((.*?)\)\s*\{")
        .captures(src)
        .context("vertex shader has no main0 entry for rasterizer discard")?;
    let body = src[header.get(0).unwrap().end()..].replace("return out;", "return;");
    Ok(format!(
        "\nvertex void main0_discard({})\n{{{body}",
        &header[1]
    ))
}

fn cast(prefix: &str) -> bool {
    prefix.ends_with("as_type<int>(") || prefix.ends_with("as_type<uint>(")
}

fn word(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

fn line(body: &str, at: usize) -> &str {
    let start = body[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = body[at..].find('\n').map_or_else(
        || body.char_indices().next_back().map_or(0, |(i, _)| i),
        |n| at + n,
    );
    &body[start..end]
}

// A cast proves the bits are wanted only if every other use is also a
// bit-cast or a plain copy. Check aliases without compiling name-specific
// expressions for each input or temporary.
fn integer_input(body: &str, name: &str) -> bool {
    let reference = format!("in.{name}");
    let mut used = false;
    for (at, token) in body.match_indices(&reference) {
        if body[at + token.len()..].starts_with(word) {
            continue;
        }
        if cast(&body[..at]) {
            used = true;
            continue;
        }
        let Some(assign) = pattern!(r"^\s*float\s+(_\w+)\s*=\s*in\.(\w+)\.[xyzw];$")
            .captures(line(body, at))
            .filter(|m| &m[2] == name)
        else {
            return false;
        };
        let temp = &assign[1];
        for (pos, _) in body
            .match_indices(temp)
            .filter(|(pos, _)| {
                !body[..*pos].ends_with(word) && !body[*pos + temp.len()..].starts_with(word)
            })
            .skip(1)
        {
            if cast(&body[..pos]) {
                used = true;
            } else if pattern!(r"^\s*[\w.\[\]]+\s*=\s*(\w+);$")
                .captures(line(body, pos))
                .is_none_or(|m| &m[1] != temp)
            {
                return false;
            }
        }
    }
    used
}

fn int_inputs(src: &str) -> Result<Value> {
    let mut inputs = Vec::<(&str, u64)>::new();
    let (Some(first), Some(last), Some(start)) = (
        src.find("[[attribute("),
        src.rfind("[[attribute("),
        src.find("vertex main0_out main0("),
    ) else {
        return Ok(json!([]));
    };
    let lo = src[..first].rfind('\n').map_or(0, |i| i + 1);
    let hi = src[last..].find('\n').map_or(src.len(), |i| last + i);
    for m in pattern!(r"\w+\s+(\w+)\s*\[\[attribute\((\d+)\)\]\]").captures_iter(&src[lo..hi]) {
        let name = m.get(1).unwrap().as_str();
        let index = m[2].parse()?;
        if let Some(row) = inputs.iter_mut().find(|r| r.0 == name) {
            row.1 = index;
        } else {
            inputs.push((name, index));
        }
    }
    let rows = inputs
        .into_iter()
        .filter(|(name, _)| integer_input(&src[start..], name))
        .map(|(_, index)| (index.to_string(), "uint"))
        .collect::<Vec<_>>();
    Ok(json!(rows))
}

fn initialize(src: &str) -> Result<String> {
    const INIT: &str = "main0_out out = {};";
    let (Some(fields), Some((before, after))) = (output(src), src.split_once(INIT)) else {
        return Ok(src.to_owned());
    };
    let mut result = format!("{before}{INIT}");
    for m in varying().captures_iter(fields) {
        write!(result, "\n    out.{} = float4(0.0, 0.0, 0.0, 1.0);", &m[1])?;
    }
    result.push_str(after);
    Ok(result)
}

fn base_instance(src: &str, word: &str) -> String {
    if !src.contains(word) {
        return src.to_owned();
    }
    let replaced = src.replace(word, "as_type<float>(gl_BaseInstance)");
    pattern!(r"\bvertex\s+\w+\s+main0\s*\((?:[^()]|\([^()]*\))*\)")
        .replace_all(&replaced, |m: &Captures| {
            let head = &m[0];
            if head.contains("[[base_instance]]") {
                head.to_owned()
            } else {
                format!(
                    "{}, uint gl_BaseInstance [[base_instance]])",
                    &head[..head.len() - 1]
                )
            }
        })
        .into_owned()
}

fn drop_point_size(src: &str) -> Result<String> {
    const ERROR: &str = "[RED] a point size output used outside a vertex function";
    let clean = pattern!(r"\n    out\.gl_PointSize = [^;\n]*;").replace_all(src, "");
    let mut rest = clean.as_ref();
    let mut result = String::new();
    while let Some(at) = rest.find(POINT) {
        // An output passed by reference still needs a local write target.
        let function = pattern!(r"\bvertex\s+\w+\s+\w+\s*\(")
            .find_iter(&rest[..at])
            .last()
            .context(ERROR)?;
        let open = function.end() + rest[function.end()..].find('{').context(ERROR)?;
        let body = body_range(rest, open)
            .filter(|body| body.contains(&at))
            .context(ERROR)?;
        result.push_str(&rest[..body.start]);
        result.push_str("\n    float dmsh_point_size = 1.0;");
        result.push_str(&rest[body.clone()].replace(POINT, "dmsh_point_size"));
        rest = &rest[body.end..];
    }
    result.push_str(rest);
    Ok(result)
}

fn layer(src: &str) -> Result<String> {
    if let Some(fields) = output(src)
        && fields.contains(LAYER)
        && fields.contains("[[point_size]]")
    {
        return drop_point_size(&src.replacen(fields, &fields.replacen(POINT_FIELD, "", 1), 1));
    }
    Ok(src.to_owned())
}

fn layer_entry(src: &str) -> Result<Value> {
    let Some(fields) =
        output(src).filter(|fields| !fields.contains(LAYER) && src.contains("gl_InstanceIndex"))
    else {
        return Ok(Value::Null);
    };
    let locs = varying()
        .captures_iter(fields)
        .map(|m| (m.get(1).unwrap().as_str(), m.get(2).unwrap().as_str()))
        .collect::<std::collections::HashMap<_, _>>();
    let Some(store) = pattern!(r"\n    out\.(\w+)\.([xyzw]) = as_type<float>\(")
        .captures_iter(src)
        .find(|m| locs.contains_key(&m[1]))
    else {
        return Ok(Value::Null);
    };
    let (name, comp) = (&store[1], &store[2]);
    let loc = locs[name].parse::<u64>()?;
    let fields =
        fields
            .replace(POINT_FIELD, "")
            .replacen("struct main0_out", "struct main0l_out", 1);
    let mut extra = format!("\n{fields}\n    uint gl_Layer {LAYER};\n}};\n");
    let store = format!("out.gl_Layer = as_type<uint>(out.{name}.{comp});\n    return out;");
    for (head, original, new) in [
        (main_vertex(), " main0(", " main0_l("),
        (
            pattern!(r"\bvertex\s+main0_out\s+main0_z\s*\("),
            " main0_z(",
            " main0_lz(",
        ),
    ] {
        let Some(m) = head.find(src) else {
            return Ok(Value::Null);
        };
        let Some(body) = src[m.end()..]
            .find('{')
            .and_then(|i| body_range(src, m.end() + i))
        else {
            return Ok(Value::Null);
        };
        let entry = src[m.start()..=body.end]
            .replace("main0_out", "main0l_out")
            .replacen(original, new, 1);
        writeln!(
            extra,
            "\n{}",
            drop_point_size(&entry)?.replace("return out;", &store)
        )?;
    }
    Ok(json!([extra, loc, comp]))
}

// main0 gets the GL depth range. Keep the original for the near-zero
// convention. Return the suffix separately so the bridge sends main0 once.
fn depth(src: &str) -> Result<Value> {
    let header = main_vertex().find(src).context(
        "[RED] vertex shader without a main0 main function, cannot add the depth entry points",
    )?;
    let (prefix, body) = src.split_at(header.start());
    let gl = body.replace("return out;", DEPTH);
    let zero = pattern!(r"\bmain0\s*\(").replace(body, "main0_z(");
    Ok(json!([format!("{prefix}{gl}"), format!("\n{zero}")]))
}

fn structure<'a>(src: &'a str, name: &str) -> Option<&'a str> {
    pattern!(r"\bstruct\s+(\w+)\s*\{([^{}]*)\};")
        .captures_iter(src)
        .find(|m| &m[1] == name)
        .map(|m| m.get(2).unwrap().as_str())
}

// A fixed UBO component is uniform only when both pointers are constant
// and the index is a literal within the declared array.
fn viewport_uniform(src: &str, params: &str, value: &str) -> bool {
    let mut value = value.trim();
    while let Some(m) = pattern!(r"^(?:as_type<(?:int|uint)>|int|uint)\((.*)\)$").captures(value) {
        value = m.get(1).unwrap().as_str().trim();
    }
    if pattern!(r"^-?(?:0[xX][0-9a-fA-F]+|[0-9]+)[uU]?$").is_match(value) {
        return true;
    }
    let constant = |name: &str| {
        pattern!(r"\bconstant\s+(\w+)\s*&\s*(\w+)\s*\[\[buffer\(\d+\)\]\]")
            .captures_iter(params)
            .filter(|m| &m[2] == name)
            .last()
            .map(|m| m.get(1).unwrap().as_str())
    };
    if matches!(constant(value), Some("int" | "uint")) {
        return true;
    }
    let Some(load) =
        pattern!(r"^\(\*(\w+)\.(\w+)\)\.(\w+)\[(0[xX][0-9a-fA-F]+|[0-9]+)[uU]?\]\.[xyzw]$")
            .captures(value)
    else {
        return false;
    };
    let Some(descriptor) = constant(&load[1]).and_then(|ty| structure(src, ty)) else {
        return false;
    };
    let Some(buffer) = pattern!(r"\bconstant\s+(\w+)\s*\*\s*(\w+)\s*\[\[id\(\d+\)\]\];")
        .captures_iter(descriptor)
        .find(|m| m[2] == load[2])
        .and_then(|m| structure(src, &m[1]))
    else {
        return false;
    };
    let Some(array) = pattern!(r"\b(?:float|int|uint)4\s+(\w+)\[(\d+)\];")
        .captures_iter(buffer)
        .find(|m| m[1] == load[3])
    else {
        return false;
    };
    let raw = &load[4];
    let index = if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16)
    } else {
        raw.parse()
    };
    matches!((index,array[2].parse::<u64>()), (Ok(i),Ok(n)) if i < n)
}

fn viewport(src: &str) -> Result<Value> {
    if !src.contains(VIEWPORT) {
        return Ok(Value::Null);
    }
    // Preserve byte offsets for edits into the original source, including
    // when annotations contain multi-byte UTF-8.
    let comment = pattern!(r#"(?s)//[^\n]*|/\*.*?\*/|"(?:\\.|[^"\\])*""#);
    let code = comment.replace_all(src, |m: &Captures| {
        m[0].bytes()
            .map(|c| if c == b'\n' { '\n' } else { ' ' })
            .collect::<String>()
    });
    if !code.contains(VIEWPORT) {
        return Ok(Value::Null);
    }
    ensure!(
        !code.contains(MASK),
        "vertex viewport mask: local name already used"
    );
    const MISSING: &str = "vertex viewport mask: missing position or entry";
    let position = fields(&code)
        .and_then(|f| pattern!(r"\bfloat4 (\w+) \[\[position(?:, invariant)?\]\];").captures(f))
        .context(MISSING)?;
    let header = pattern!(r"\bvertex\s+main0_out\s+main0\s*\(([^{}]*)\)\s*\{")
        .captures(&code)
        .context(MISSING)?;
    let span = body_range(&code, header.get(0).unwrap().end() - 1)
        .context("vertex viewport mask: unterminated entry")?;
    let body = &code[span.clone()];
    let store = pattern!(r"\bgl_ViewportMask\s*\[\s*0u?\s*\]\s*=\s*([^;\n]+);")
        .captures(body)
        .filter(|_| code.matches(VIEWPORT).count() == 1)
        .context("vertex viewport mask: requires one draw-uniform element-zero store")?;
    let stmt = store.get(0).unwrap();
    let prefix = body[..stmt.start()].trim_end();
    ensure!(
        prefix.matches('{').count() == prefix.matches('}').count()
            && (prefix.is_empty() || prefix.ends_with([';', '}']))
            && !pattern!(r"\breturn\b").is_match(prefix)
            && viewport_uniform(&code, &header[1], &store[1]),
        "vertex viewport mask: requires an unconditional draw-uniform store before every return"
    );

    let expression = store.get(1).unwrap();
    let raw = &src[span.clone()][expression.range()];
    let value = comment.replace_all(raw, |m: &Captures| " ".repeat(m[0].chars().count()));
    let original = &src[span.clone()];
    let before = format!(
        "{}\n    int {MASK} = 1;{}{MASK} = {value};",
        &src[..span.start],
        &original[..stmt.start()]
    );
    let after = &src[span.end..];
    let capture = format!("{before}{}{after}", &original[stmt.end()..]);
    let mut raster = before;
    let mut cursor = stmt.end();
    for ret in pattern!(r"\breturn out;").find_iter(body) {
        raster.push_str(&original[cursor..ret.start()]);
        write!(
            raster,
            "{{ if (({MASK} & 1u) == 0u) out.{} = float4(2.0, 0.0, 0.0, 1.0); return out; }}",
            &position[1]
        )?;
        cursor = ret.end();
    }
    ensure!(cursor > stmt.end(), "vertex viewport mask: missing return");
    raster.push_str(&src[span.start + cursor..]);
    Ok(json!([raster, capture]))
}

struct Member<'a> {
    ty: &'a str,
    name: &'a str,
    attr: &'a str,
    colour: Option<usize>,
    depth: bool,
}

impl<'a> Member<'a> {
    fn parse(m: Captures<'a>) -> Self {
        let ty = m.get(1).unwrap().as_str();
        let name = m.get(2).unwrap().as_str();
        let attr = m.get(3).map_or("", |v| v.as_str());
        let colour = pattern!(r"^\[\[color\(([0-7])\)\]\]$")
            .captures(attr)
            .map(|c| usize::from(c[1].as_bytes()[0] - b'0'));
        let depth = matches!(
            attr,
            "[[depth(any)]]" | "[[depth(greater)]]" | "[[depth(less)]]"
        );
        Self {
            ty,
            name,
            attr,
            colour,
            depth,
        }
    }

    fn typed(&self) -> Option<(usize, &str)> {
        let index = self.colour?;
        let m = pattern!(r"^(?:float|uint|int)([234]?)$").captures(self.ty)?;
        Some((index, m.get(1).unwrap().as_str()))
    }

    fn generate(&self, dual: bool, members: &mut String, stores: &mut String) -> Result<()> {
        let (ty, name, attr) = (self.ty, self.name, self.attr);
        if self.depth {
            writeln!(
                members,
                "    {ty} {name} {}, function_constant(dm_wd)]];",
                &attr[..attr.len() - 2]
            )?;
            writeln!(stores, "    if (dm_wd) r.{name} = out.{name};")?;
            return Ok(());
        }
        let Some((n, width)) = self.typed() else {
            let sep = if attr.is_empty() { "" } else { " " };
            writeln!(members, "    {ty} {name}{sep}{attr};")?;
            writeln!(stores, "    r.{name} = out.{name};")?;
            return Ok(());
        };
        for (kind, suffix, gate) in [
            ("float", "", "uf"),
            ("uint", "_ui", "ui"),
            ("int", "_si", "si"),
        ] {
            writeln!(
                members,
                "    {kind}{width} {name}{suffix} [[color({n}), function_constant(dm_{gate}{n})]];"
            )?;
        }
        let put = |kind: &str, suffix: &str| {
            if ty.starts_with(kind) {
                format!("r.{name}{suffix} = out.{name};")
            } else {
                format!("r.{name}{suffix} = as_type<{kind}{width}>(out.{name});")
            }
        };
        let body = format!(
            "if (dm_ui{n}) {} else if (dm_si{n}) {} else {}",
            put("uint", "_ui"),
            put("int", "_si"),
            put("float", "")
        );
        if dual && n == 1 {
            writeln!(
                members,
                "    float{width} {name}_du [[color(0), index(1), function_constant(dm_du)]];"
            )?;
            writeln!(stores, "    if (dm_du) {} else {body}", put("float", "_du"))?;
        } else if dual && n >= 2 {
            writeln!(stores, "    if (!dm_du) {{ {body} }}")?;
        } else {
            writeln!(stores, "    {body}")?;
        }
        Ok(())
    }
}

fn constant(dst: &mut String, flag: &str, id: u64) -> Result<()> {
    writeln!(dst, "constant bool dm_{flag} [[function_constant({id})]];")?;
    Ok(())
}

fn strings(v: &Value) -> Result<Vec<&str>> {
    v.as_array()
        .context("Missing entry list")?
        .iter()
        .map(|s| s.as_str().context("Invalid entry list element"))
        .collect()
}

fn fragment(req: &Value, src: &str) -> Result<Value> {
    let entry = &req["entry"];
    let Some(fields) = fields(src).filter(|_| entry["ret"] == "main0_out") else {
        return Ok(Value::Null);
    };
    let outputs = pattern!(r"(?m)^\s*(\w+)\s+(\w+)\s*(\[\[[^\]]*\]\])?;")
        .captures_iter(fields)
        .map(Member::parse)
        .collect::<Vec<_>>();
    let mut widths = [None; 8];
    for (n, width) in outputs.iter().filter_map(Member::typed) {
        widths[n] = Some(width);
    }
    let depth = outputs.iter().any(|m| m.depth);
    if !depth && widths.iter().all(Option::is_none) {
        return Ok(Value::Null);
    }
    // Dual-source blending uses colour 1 as the second source at colour 0.
    // Every higher colour must be suppressible in this specialization.
    let dual = widths[0].is_some()
        && widths[0] == widths[1]
        && outputs
            .iter()
            .all(|m| m.colour.is_none_or(|n| n == 0) || m.typed().is_some());
    let mut decl = String::new();
    if dual {
        constant(&mut decl, "du", number(req, "dual")?)?;
    }
    if depth {
        constant(&mut decl, "wd", number(req, "depth")?)?;
    }
    for (n, width) in widths.iter().enumerate() {
        if width.is_none() {
            continue;
        }
        for (gate, id) in [("ui", "uint"), ("si", "sint")] {
            constant(
                &mut decl,
                &format!("{gate}{n}"),
                number(req, id)?
                    .checked_add(n as u64)
                    .context("Entry constant overflow")?,
            )?;
        }
        let guard = if dual && n > 0 { " && !dm_du" } else { "" };
        writeln!(
            decl,
            "constant bool dm_uf{n} = !dm_ui{n} && !dm_si{n}{guard};"
        )?;
    }
    let mut members = String::new();
    let mut stores = String::new();
    for member in &outputs {
        member.generate(dual, &mut members, &mut stores)?;
    }

    // Reuse the same alpha and logic passes as ordinary fragment entries.
    // The request contains both ABI slots, so these can borrow the original
    // shader without copying it or crossing the bridge a second time.
    let alpha = crate::alpha::run("test", req)?;
    let logic = if crate::logic::run("refused", req)?.is_null() {
        crate::logic::run(
            "parts",
            &json!({"members":members,"var":"r","gate":"dm_lo"}),
        )?
    } else {
        Value::Null
    };
    let mut params = strings(&entry["params"])?
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let mut pre = String::new();
    if let Some(test) = alpha.as_str() {
        constant(&mut decl, "at", number(req, "alpha")?)?;
        params.push(format!(
            "constant dm_alpha_state& dm_alpha [[buffer({}), function_constant(dm_at)]]",
            number(req, "slot")?
        ));
        writeln!(pre, "    if (dm_at) {{ {test} }}")?;
    }
    if !logic.is_null() {
        constant(&mut decl, "lo", number(req, "logic")?)?;
        let constants = crate::logic::run(
            "constants",
            &json!({"targets":logic[3],"first":number(req,"first")?}),
        )?;
        decl.push_str(constants.as_str().context("Missing logic constants")?);
        decl.push_str(logic[0].as_str().context("Missing logic gates")?);
        params.extend(strings(&logic[1])?.into_iter().map(str::to_owned));
        params.push(format!(
            "constant dm_logic_state& dm_lop [[buffer({}), function_constant(dm_lo)]]",
            number(req, "buffer")?
        ));
        writeln!(stores, "    {}", strings(&logic[2])?.join(" "))?;
    }
    write!(decl, "\nstruct main0_out_u\n{{\n{members}}};\n\n")?;
    writeln!(
        decl,
        "{}fragment main0_out_u main0_u({})",
        text(entry, "attr")?,
        params.join(", ")
    )?;
    writeln!(
        decl,
        "{{\n    main0_out out = dm_body_main0({});",
        text(entry, "args")?
    )?;
    writeln!(
        decl,
        "{pre}    main0_out_u r = {{}};\n{stores}    return r;\n}}"
    )?;
    Ok(json!([!alpha.is_null(), !logic.is_null(), decl]))
}

fn typed_ops(req: &Value, src: &str) -> Result<Value> {
    let mut ops = Vec::new();
    for (name, gate) in [
        ("alpha", "at"),
        ("logic", "lo"),
        ("dual", "du"),
        ("depth", "wd"),
    ] {
        let id = number(req, name)?;
        ops.push((
            name,
            src.contains(&format!("dm_{gate} [[function_constant({id})]]")),
        ));
    }
    Ok(json!(ops))
}

pub(crate) fn run(action: &str, req: &Value) -> Result<Value> {
    let src = text(req, "msl")?;
    match action {
        "vs_writes" => Ok(json!(
            req["writes"]
                .as_bool()
                .context("Missing writable bindings")?
                || pattern!(r"access::(?:read_)?write\b").is_match(src)
        )),
        "vs_discard" => Ok(Value::String(discard(src)?)),
        "int_inputs" => int_inputs(src),
        "vs_init" => Ok(Value::String(initialize(src)?)),
        "vs_base_instance" => Ok(Value::String(base_instance(src, text(req, "word")?))),
        "drop_point_size" => Ok(Value::String(drop_point_size(src)?)),
        "vs_layer" => Ok(Value::String(layer(src)?)),
        "layer_out" => Ok(json!(output(src).is_some_and(|s| s.contains(LAYER)))),
        "vs_layer_entry" => layer_entry(src),
        "_viewport_uniform" => Ok(json!(viewport_uniform(
            src,
            text(req, "params")?,
            text(req, "value")?
        ))),
        "vs_viewport_mask" => viewport(src),
        "vs_depth" => depth(src),
        "fs_uint" => fragment(req, src),
        "typed_ops" => typed_ops(req, src),
        _ => bail!("Unknown entry shader action {action}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_alias_demands_only_bit_preserving_uses() {
        let body = "float _3 = in.bones.y;\nout.p.x = _3;\nuint i = as_type<uint>(_3);\n";
        assert!(integer_input(body, "bones"));
        assert!(!integer_input(body, "bone"));
        assert!(!integer_input(
            &format!("{body}out.p.y = _3 + 1.0;\n"),
            "bones"
        ));
    }

    #[test]
    fn cull_only_the_raster_variant() -> Result<()> {
        let source = concat!(
            "struct main0_out { float4 pos [[position]]; };\n",
            "vertex main0_out main0(constant uint& mask [[buffer(0)]]) {\n",
            "    /* λ } */ gl_ViewportMask[0u] = as_type<int>(mask);\n",
            "    if (b) { return out; } return out;\n}"
        );
        let pair = viewport(source)?;
        assert_eq!(pair[0].as_str().unwrap().matches("out.pos =").count(), 2);
        assert!(!pair[1].as_str().unwrap().contains("out.pos ="));
        assert!(viewport(&source.replace("constant", "device")).is_err());
        assert!(viewport(&source.replace("/* λ } */", "if (b)")).is_err());
        Ok(())
    }

    #[test]
    fn typed_fragment_shares_alpha_logic_and_depth_gates() -> Result<()> {
        let req = json!({
            "msl": "struct main0_out {\nfloat4 a [[color(0)]];\nint4 b [[color(1)]];\nfloat z [[depth(less)]];\n};",
            "entry": {"ret":"main0_out", "args":"", "attr":"", "params":[]},
            "alpha":1, "logic":2, "dual":3, "depth":4, "uint":5, "sint":13,
            "slot":2, "var":"out", "buffer":3, "first":21
        });
        let result = run("fs_uint", &req)?;
        let source = result[2].as_str().unwrap();
        assert!(source.contains("if (dm_du) r.b_du = as_type<float4>(out.b);"));
        assert!(source.contains("if (dm_wd) r.z = out.z;"));
        assert_eq!(
            typed_ops(&req, source)?,
            json!([
                ["alpha", true],
                ["logic", true],
                ["dual", true],
                ["depth", true]
            ])
        );
        Ok(())
    }
}
