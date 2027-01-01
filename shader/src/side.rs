//! Share Metal function bodies between base and alternate entry points. Keep
//! byte indices internally and expose Python character offsets to callers.
use crate::{alpha, logic, metal_cut};
use anyhow::{Context, Result, bail, ensure};
use regex::{Captures, Regex};
use serde_json::{Value, json};
use std::{fmt::Write, sync::LazyLock};

static ENTRY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^((?:\[\[[^\]]*\]\]\s*)?)fragment\s+([\pL\pN_]+)\s+([\pL\pN_]+)\s*\(").unwrap()
});
static BODY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"static (__attribute__\(\(always_inline\)\) )?main0_out dm_body_main0\(").unwrap()
});
const INLINE: &str = "static __attribute__((always_inline)) main0_out dm_body_main0(";

fn text<'a>(req: &'a Value, key: &str) -> Result<&'a str> {
    req[key]
        .as_str()
        .with_context(|| format!("Missing shader side field {key}"))
}

fn offset(src: &str, index: usize) -> usize {
    src[..index].chars().count()
}

pub(super) fn close(src: &str, at: usize, open: char, shut: char) -> Option<usize> {
    let mut depth = 1usize;
    for (i, ch) in src.get(at..)?.match_indices([open, shut]) {
        if ch.starts_with(open) {
            depth += 1;
        } else {
            depth -= 1;
            if depth == 0 {
                return Some(at + i + ch.len());
            }
        }
    }
    None
}

pub(super) fn params(src: &str) -> Vec<&str> {
    let mut items = vec![];
    let mut depth = 0isize;
    let mut begin = 0;
    for (i, byte) in src.bytes().enumerate() {
        match byte {
            b'<' | b'(' | b'[' => depth += 1,
            b'>' | b')' | b']' => depth -= 1,
            b',' if depth == 0 => {
                items.push(src[begin..i].trim());
                begin = i + 1;
            }
            _ => (),
        }
    }
    let last = src[begin..].trim();
    if !last.is_empty() {
        items.push(last);
    }
    items
}

fn arguments(name: &str, params: &[&str]) -> Result<(String, String)> {
    static ATTR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s*\[\[.*\]\]$").unwrap());
    static ARG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\pL\pN_]+$").unwrap());
    let mut decl = vec![];
    let mut args = vec![];
    for &param in params {
        let d = ATTR.find(param).map_or(param, |m| &param[..m.start()]);
        let Some(arg) = ARG.find(d).filter(|_| !param.contains("function_constant")) else {
            bail!(
                "a parameter of {name}: {}",
                param.chars().take(80).collect::<String>()
            );
        };
        decl.push(d);
        args.push(arg.as_str());
    }
    Ok((decl.join(", "), args.join(", ")))
}

pub(super) struct Fragment<'a> {
    attr: &'a str,
    pub(super) ret: &'a str,
    name: &'a str,
    pub(super) params: Vec<&'a str>,
    decl: String,
    args: String,
    pub(super) start: usize,
    pub(super) head: usize,
    pub(super) end: usize,
}

impl<'a> Fragment<'a> {
    fn parse(src: &'a str, m: Captures<'a>) -> Result<Self> {
        let (whole, [attr, ret, name]) = m.extract();
        let start = m.get(0).unwrap().start();
        let at = start + whole.len();
        let missing = || format!("no body for {name}");
        let head = close(src, at, '(', ')').with_context(missing)?;
        let end = src[head..]
            .find('{')
            .and_then(|i| close(src, head + i + 1, '{', '}'))
            .with_context(missing)?;
        let params = params(&src[at..head - 1]);
        let (decl, args) = arguments(name, &params)?;
        Ok(Self {
            attr,
            ret,
            name,
            params,
            decl,
            args,
            start,
            head,
            end,
        })
    }

    fn json(&self, src: &str) -> Value {
        json!({
            "attr": self.attr, "ret": self.ret, "name": self.name, "params": self.params,
            "decl": self.decl, "args": self.args, "start": offset(src, self.start),
            "head": offset(src, self.head), "end": offset(src, self.end),
        })
    }
}

pub(super) fn entry<'a>(src: &'a str, name: &str) -> Result<Option<Fragment<'a>>> {
    ENTRY
        .captures_iter(src)
        .find(|m| &m[3] == name)
        .map(|m| Fragment::parse(src, m))
        .transpose()
}

pub(super) fn body_bytes(src: &str) -> Option<[usize; 3]> {
    let m = BODY.find(src)?;
    let head = close(src, m.end(), '(', ')')?;
    let start = src[head..].find('{').map_or(0, |i| head + i + 1);
    let end = close(src, start, '{', '}')?;
    Some([m.start(), head, end])
}

pub(super) fn body(src: &str) -> Option<[usize; 3]> {
    body_bytes(src).map(|indices| indices.map(|i| offset(src, i)))
}

fn calling(attr: &str, params: &[&str], args: &str, name: &str, ret: &str, tail: &str) -> String {
    format!(
        "{attr}fragment {ret} {name}({})\n{{\n    main0_out out = dm_body_main0({args});\n    {tail}\n}}\n",
        params.join(", ")
    )
}

fn shared_body(src: &str) -> Option<String> {
    if let Some(m) = BODY.find(src) {
        return Some(if m.as_str() == INLINE {
            src.to_owned()
        } else {
            BODY.replace(src, INLINE).into_owned()
        });
    }
    let e = entry(src, "main0").ok()??;
    if e.ret != "main0_out" {
        return None;
    }
    let wrapper = calling(e.attr, &e.params, &e.args, e.name, e.ret, "return out;");
    Some(format!(
        "{}{INLINE}{}){}\n{wrapper}{}",
        &src[..e.start],
        e.decl,
        &src[e.head..e.end],
        &src[e.end..]
    ))
}

// Only the original main0 can take a logic op. A typed main0_u handles
// its own specialization. The host requires alpha on every original entry
// or none, and keeps all entry names in first-seen order.
fn unit(src: &str, req: &Value) -> Result<Value> {
    static TYPED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\bfragment\s+main0_out_u\s+main0_u\s*\(").unwrap());
    let mut entries = Vec::new();
    for m in ENTRY.captures_iter(src) {
        if matches!(&m[3], "main0_u" | "main0_early") {
            continue;
        }
        match Fragment::parse(src, m) {
            Ok(e) => entries.push(e),
            Err(e) => return Ok(json!([null,{"why":e.to_string()}])),
        }
    }
    let Some(first) = entries.first().filter(|e| e.name == "main0") else {
        return Ok(json!([null, {"why":"no fragment entry point main0"}]));
    };
    // Both passes operate on the same source and ABI fields in-process.
    let mut fields = json!({"msl":src, "slot":req["alpha_slot"], "buffer":req["logic_slot"]});
    let mut no_alpha = alpha::run("refused", &fields)?;
    let no_logic = logic::run("refused", &fields)?;
    let typed = TYPED.is_match(src);
    let mut alpha = Vec::<(&str, Value)>::new();
    let mut logic = Value::Null;
    for e in &entries {
        fields["entry"] = json!({
            "name": e.name, "ret": e.ret, "attr": e.attr,
            "args": e.args, "params": e.params,
        });
        if no_alpha.is_null() {
            let wrapper = alpha::run("entry", &fields)?;
            if let Some(item) = alpha.iter_mut().find(|item| item.0 == e.name) {
                item.1 = wrapper;
            } else {
                alpha.push((e.name, wrapper));
            }
        }
        if e.name == "main0" && !typed && no_logic.is_null() {
            let wrapper = logic::run("entry", &fields)?;
            if !wrapper.is_null() {
                logic = wrapper;
            }
        }
    }
    if alpha.iter().any(|item| item.1.is_null()) {
        alpha.clear();
        no_alpha = json!("an entry point without a colour 0");
    }
    if alpha.is_empty() && logic.is_null() {
        return Ok(
            json!([null,{"why":no_alpha.as_str().or(no_logic.as_str()).unwrap_or("no colour output")}]),
        );
    }
    let mut at = first.start;
    let mut out = src[..at].to_owned();
    if !src.contains("struct dm_alpha_state ") {
        out.push_str(text(req, "alpha_helper")?);
    }
    if !src.contains("struct dm_logic_state ") {
        out.push_str(text(req, "logic_helper")?);
    }
    if !logic.is_null() {
        let constants = logic::run(
            "constants",
            &json!({"targets":logic[1],"first":req["first"]}),
        )?;
        out.push_str(constants.as_str().context("Missing logic constants")?);
    }
    let shared = BODY.is_match(src);
    let mut plain = String::new();
    for e in entries {
        if at < e.start {
            out.push_str(&src[at..e.start]);
        }
        if !shared || e.name != "main0" {
            write!(
                out,
                "static {} dm_body_{}({}){}",
                e.ret,
                e.name,
                e.decl,
                &src[e.head..e.end]
            )?;
        }
        at = e.end;
        writeln!(
            plain,
            "{}fragment {} {}({})\n{{\n    return dm_body_{}({});\n}}",
            e.attr,
            e.ret,
            e.name,
            e.params.join(", "),
            e.name,
            e.args
        )?;
    }
    out.push_str(&src[at..]);
    out.push('\n');
    out.push_str(&plain);
    let mut alpha_names = vec![];
    for (name, a) in alpha {
        out.push_str(a.as_str().context("Missing alpha wrapper")?);
        alpha_names.push(format!("{name}_a"));
    }
    let mut logic_names = vec![];
    if !logic.is_null() {
        out.push_str(logic[0].as_str().context("Missing logic wrapper")?);
        logic_names.push("main0_l");
    }
    Ok(json!([out,{"alpha":alpha_names,"logic":logic_names}]))
}

const DEPTH: &str = "out.gl_Position.z = fma(out.gl_Position.z, 0.5, out.gl_Position.w * 0.5);";
const WIDE: &str = "\nstatic inline main0_in dm_wl_in(";
const PULL: [&str; 2] = ["main0_p", "main0_zp"];
const SHADOW: [&str; 2] = ["main0_v", "main0_zv"];
const BIAS: [&str; 2] = ["main0_bc", "main0_v_bc"];

struct Vertex<'a> {
    name: &'a str,
    ret: &'a str,
    params: &'a str,
    start: usize,
    body: usize,
    end: usize,
}

fn vertices(src: &str) -> Result<Vec<Vertex<'_>>> {
    static HEADER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^vertex (\S+) ([\pL\pN_]+)\((.*)\)\n\{\n").unwrap());
    static END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n\}(?:\n|$)").unwrap());
    let mut result: Vec<Vertex<'_>> = vec![];
    for m in HEADER.captures_iter(src) {
        let (_, [ret, name, params]) = m.extract();
        let header = m.get(0).unwrap();
        let end = END
            .find_at(src, header.end() - 1)
            .with_context(|| format!("no end of {name}"))?
            .end();
        let e = Vertex {
            name,
            ret,
            params,
            start: header.start(),
            body: header.end(),
            end,
        };
        if let Some(prev) = result.iter_mut().find(|v| v.name == name) {
            *prev = e;
        } else {
            result.push(e);
        }
    }
    Ok(result)
}

fn bias_struct(src: &str, slot: u64) -> Option<String> {
    static FIELD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^[\pL\pN_]+\s+([\pL\pN_]+)(?:\[(\d+)\])?\s*\[\[([^\]]*)\]\](?:\s*\[(\d+)\])?;$",
        )
        .unwrap()
    });
    let body = src
        .split_once("\nstruct main0_out\n{\n")?
        .1
        .split_once("\n};")?
        .0;
    let mut fields = String::new();
    let mut copies = String::new();
    let mut pos = None;
    for line in body.split('\n') {
        let s = line.trim();
        if s.is_empty() || s.contains("[[user(") {
            continue;
        }
        let m = FIELD.captures(s)?;
        let name = m.get(1)?.as_str();
        writeln!(fields, "{line}").ok()?;
        if m[3].contains("position") {
            pos = Some(name);
        }
        if let Some(count) = m.get(2).or_else(|| m.get(4)) {
            writeln!(
                copies,
                "    for (int i = 0; i < {}; i++) r.{name}[i] = o.{name}[i];",
                count.as_str()
            )
            .ok()?;
        } else {
            writeln!(copies, "    r.{name} = o.{name};").ok()?;
        }
    }
    let pos = pos?;
    Some(format!(
        "\nconstant bool dm_bc_z0 [[function_constant({slot})]];\nstruct dm_bc_out\n{{\n{fields}    float2 dm_zw [[user(locn0)]];\n}};\nstatic inline dm_bc_out dm_to_bc(main0_out o)\n{{\n    dm_bc_out r = {{}};\n{copies}    r.dm_zw = float2(o.{pos}.z, o.{pos}.w);\n    return r;\n}}\n"
    ))
}

struct Bodies<'a> {
    gl: &'a str,
    zero: &'a str,
    args: String,
}

impl Bodies<'_> {
    fn calls(&self, src: &str, function: &str, gl: bool, zero: bool) -> Result<String> {
        let expected = (usize::from(gl), usize::from(zero));
        let counts = (src.matches(self.gl).count(), src.matches(self.zero).count());
        ensure!(
            counts == expected,
            "{} and {} copies of the body where {} and {} belong",
            counts.0,
            counts.1,
            expected.0,
            expected.1
        );
        let call = format!("{function}({});", self.args);
        Ok(src
            .replace(
                self.gl,
                &format!("    main0_out out = {call}\n    {DEPTH}\n    return out;\n}}\n"),
            )
            .replace(self.zero, &format!("    return {call}\n}}\n")))
    }

    fn bias_call(&self) -> String {
        format!(
            "    main0_out out = dm_vs_body({});\n    if (!dm_bc_z0) {{ {DEPTH} }}\n    return dm_to_bc(out);\n}}\n",
            self.args
        )
    }

    fn variant(&self, out: &mut String, src: &str, names: [&str; 2], bias: bool) -> Result<Value> {
        let entries = vertices(src)?;
        ensure!(
            entries.iter().any(|e| e.name == "main0"),
            "a variant without main0"
        );
        let mut reflect = json!({});
        let mut bias_entry = None;
        for (i, name) in ["main0", "main0_z"].into_iter().enumerate() {
            let Some(e) = entries.iter().find(|e| e.name == name) else {
                continue;
            };
            let body = src[e.start..e.end]
                .strip_prefix(&format!("vertex main0_out {name}("))
                .with_context(|| format!("the variant's {name} does not return main0_out"))?;
            let renamed = format!("vertex main0_out {}({body}", names[i]);
            out.push('\n');
            out.push_str(&self.calls(&renamed, "dm_vs_body", i == 0, i == 1)?);
            reflect[if i == 0 { "entry" } else { "entry_z" }] = json!(names[i]);
            if i == 0 && bias {
                bias_entry = Some(body);
            }
        }
        if let Some(body) = bias_entry {
            let count = body.matches(self.gl).count();
            ensure!(count == 1, "{count} copies of the body where 1 belongs");
            write!(
                out,
                "\nvertex dm_bc_out {}({}",
                BIAS[1],
                body.replace(self.gl, &self.bias_call())
            )?;
        }
        Ok(reflect)
    }

    // Capture uses one out-of-line copy. The viewport mask only culls
    // rasterization, so preserve an unculled capture body verbatim.
    fn capture(
        &self,
        src: &str,
        main: &Vertex<'_>,
        after: usize,
        gs: &Vertex<'_>,
    ) -> Result<Option<String>> {
        static EPI: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"\{ dm_cw\(.*? return; \}").unwrap());
        static MASK: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            r"\{ if \(\(dm_vertex_viewport_mask & 1u\) == 0u\) out\.[\pL\pN_]+ = float4\(2\.0, 0\.0, 0\.0, 1\.0\); return out; \}"
        ).unwrap()
        });
        const WHY: &str = "main0_gs is not the body with the capture epilogue";
        let body = &src[gs.body..gs.end];
        let epi = EPI.find(body).context(WHY)?.as_str();
        ensure!(
            gs.start >= after
                && gs.ret == "void"
                && (main.params.is_empty()
                    || gs.params == main.params
                    || gs.params.starts_with(&format!("{}, ", main.params))),
            WHY
        );
        if let Some(prologue) = body.strip_suffix(&self.zero.replace("return out;", epi)) {
            return Ok(Some(format!(
                "{}{prologue}    main0_out out = dm_vs_body_o({});\n    {epi}\n}}\n{}",
                &src[after..gs.body],
                self.args,
                &src[gs.end..]
            )));
        }
        ensure!(
            self.zero.contains("dm_vertex_viewport_mask")
                && body.ends_with(MASK.replace_all(self.zero, regex::NoExpand(epi)).as_ref()),
            WHY
        );
        Ok(None)
    }
}

fn vs_unit(src: &str, req: &Value) -> Result<Value> {
    let pull = req["pulled"].as_str().filter(|s| !s.is_empty());
    let shadow = req["shadowed"].as_str().filter(|s| !s.is_empty());
    let bias = req["bias"].as_bool() == Some(true);
    let entries = vertices(src)?;
    let get = |name: &str| entries.iter().find(|e| e.name == name);
    let (Some(main), Some(z)) = (get("main0"), get("main0_z")) else {
        bail!("no main0 and main0_z");
    };
    ensure!(
        main.end <= z.start
            && main.ret == "main0_out"
            && z.ret == "main0_out"
            && main.params == z.params,
        "main0 and main0_z differ in more than their bodies"
    );
    let gl = &src[main.body..main.end];
    let zero = &src[z.body..z.end];
    ensure!(
        zero.contains("return out;")
            && gl == zero.replace("return out;", &format!("{DEPTH}\n    return out;")),
        "main0 is not main0_z with the depth line"
    );
    for name in PULL
        .into_iter()
        .chain(SHADOW)
        .chain(BIAS.into_iter().filter(|_| bias))
        .chain(["main0_wl", "main0_z_wl"])
    {
        ensure!(get(name).is_none(), "the source has a {name} already");
    }
    for name in ["dm_vs_body", "dm_wl_in"] {
        ensure!(
            !src.contains(&format!("{name}(")),
            "the source has a {name} already"
        );
    }
    let (decl, args) = arguments("main0", &params(main.params))?;
    let bodies = Bodies { gl, zero, args };
    let wide = pull.and_then(|s| s.find(WIDE).map(|i| &s[i..]));
    let captured = match get("main0_gs") {
        Some(gs) => bodies.capture(src, main, z.end, gs)?,
        None => None,
    };
    let mut out = src[..main.start].to_owned();
    if pull.is_some() {
        let marker = "using namespace metal;";
        let index = out.find(marker).context("no \"using namespace metal;\"")? + marker.len();
        let extra = if wide.is_some() {
            text(req, "wide")?
        } else {
            ""
        };
        out.insert_str(index, &format!("\n\n{}{extra}", text(req, "fetch")?));
    }
    let bc = if bias {
        bias_struct(src, req["slot"].as_u64().context("Missing bias constant")?)
    } else {
        None
    };
    if let Some(s) = &bc {
        out.push_str(s);
    }
    writeln!(
        out,
        "static __attribute__((always_inline)) main0_out dm_vs_body({decl})\n{{\n{zero}"
    )?;
    if wide.is_some() || captured.is_some() {
        writeln!(
            out,
            "static main0_out dm_vs_body_o({decl})\n{{\n    return dm_vs_body({});\n}}\n",
            bodies.args
        )?;
    }
    out.push_str(&bodies.calls(&src[main.start..z.end], "dm_vs_body", true, true)?);
    out.push_str(captured.as_deref().unwrap_or(&src[z.end..]));
    let (mut pn, mut vn, mut bn) = (json!({}), json!({}), json!({}));
    if bc.is_some() {
        write!(
            out,
            "\nvertex dm_bc_out {}({})\n{{\n{}",
            BIAS[0],
            main.params,
            bodies.bias_call()
        )?;
        bn["entry"] = json!(BIAS[0]);
    }
    if let Some(pv) = pull {
        pn = bodies.variant(&mut out, pv, PULL, false)?;
        if let Some(wl) = wide {
            for (key, name) in [("entry_wl", "main0_wl"), ("entry_z_wl", "main0_z_wl")] {
                if wl.contains(&format!("\nvertex main0_out {name}(")) {
                    pn[key] = json!(name);
                }
            }
            out.push_str(&bodies.calls(
                wl,
                "dm_vs_body_o",
                pn["entry_wl"].is_string(),
                pn["entry_z_wl"].is_string(),
            )?);
        }
    }
    if let Some(vv) = shadow {
        static SHADOW_STRUCT: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?s)\nstruct main0_in_v\n\{\n.*?\n\};").unwrap());
        let st = SHADOW_STRUCT
            .find(vv)
            .context("a shadow-input variant without main0_in_v")?;
        writeln!(out, "\n{}", st.as_str())?;
        vn = bodies.variant(&mut out, vv, SHADOW, bc.is_some())?;
        if bc.is_some() {
            bn["entry_v"] = json!(BIAS[1]);
        }
    }
    let mut result = vec![Value::String(out), pn, vn];
    if bias {
        result.push(bn);
    }
    Ok(Value::Array(result))
}

pub(crate) fn run(action: &str, req: &Value) -> Result<Value> {
    let src = if action == "calling" {
        ""
    } else {
        text(req, "msl")?
    };
    match action {
        "close" => {
            let i = req["index"]
                .as_i64()
                .context("Missing bracket offset")?
                .max(0) as usize;
            let at = src.char_indices().nth(i).map_or(src.len(), |x| x.0);
            let open = text(req, "open")?
                .chars()
                .next()
                .context("Missing opening bracket")?;
            let shut = text(req, "shut")?
                .chars()
                .next()
                .context("Missing closing bracket")?;
            Ok(json!(
                close(src, at, open, shut).map_or(-1, |end| offset(src, end) as i64)
            ))
        }
        "params" => Ok(json!(params(src))),
        "entry" => Ok(entry(src, text(req, "name")?)?.map_or(Value::Null, |e| e.json(src))),
        "entries" => {
            let skip = req["skip"].as_array().context("Missing skipped names")?;
            let entries = ENTRY
                .captures_iter(src)
                .filter(|m| !skip.iter().any(|n| n == &m[3]))
                .map(|m| Fragment::parse(src, m).map(|e| e.json(src)))
                .collect::<Result<Vec<_>>>()?;
            Ok(Value::Array(entries))
        }
        "body" => Ok(json!(body(src))),
        "shared_body" => Ok(json!(shared_body(src))),
        "calling" => {
            let e = &req["entry"];
            let params = e["params"]
                .as_array()
                .context("Missing parameters")?
                .iter()
                .map(|p| p.as_str().context("Invalid parameter"))
                .collect::<Result<Vec<_>>>()?;
            Ok(Value::String(calling(
                text(e, "attr")?,
                &params,
                text(e, "args")?,
                text(req, "name")?,
                text(req, "ret")?,
                text(req, "tail")?,
            )))
        }
        "unit" => unit(src, req),
        "vs_entries" => Ok(Value::Array(
            vertices(src)?
                .iter()
                .map(|e| {
                    json!([e.name, {
                        "ret": e.ret, "params": e.params, "start": offset(src, e.start),
                        "body": offset(src, e.body), "end": offset(src, e.end),
                    }])
                })
                .collect(),
        )),
        "bc_struct" => Ok(json!(bias_struct(
            src,
            req["slot"].as_u64().context("Missing bias constant")?
        ))),
        "vs_unit" => vs_unit(src, req),
        _ => bail!("Unknown shader side action {action}"),
    }
}

// A Metal library may be many megabytes. Pass it directly; only the small
// group-name table is JSON. Slot zero carries an error, remaining slots
// borrow the output buffers until the Python caller has copied them.
#[repr(C)]
pub struct Part {
    data: *const u8,
    len: usize,
}

/// # Safety
/// data and groups must be readable for their stated lengths. parts must
/// point to count writable, initialized, exclusive Part slots (one for the
/// diagnostic, one for the base and one per group). Release each non-null
/// return once with feo_shader_cut_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_shader_cut(
    data: *const u8,
    len: usize,
    groups: *const u8,
    n: usize,
    parts: *mut Part,
    count: usize,
) -> *mut std::ffi::c_void {
    if data.is_null()
        || groups.is_null()
        || parts.is_null()
        || len > isize::MAX as usize
        || n > isize::MAX as usize
        || count < 2
        || count > isize::MAX as usize / size_of::<Part>()
    {
        return std::ptr::null_mut();
    }
    // SAFETY: all slices remain inside the caller's allocations for this call.
    let (data, request, parts) = unsafe {
        (
            std::slice::from_raw_parts(data, len),
            std::slice::from_raw_parts(groups, n),
            std::slice::from_raw_parts_mut(parts, count),
        )
    };
    let cut = std::panic::catch_unwind(|| -> Result<Vec<Vec<u8>>> {
        let names: Vec<Vec<String>> = serde_json::from_slice(request)?;
        ensure!(
            names.len() == count - 2,
            "Invalid Metal library result capacity"
        );
        metal_cut::cut(data, &names)
    });
    let (start, owned) = match cut {
        Ok(Ok(outputs)) => (1, outputs),
        Ok(Err(e)) => (0, vec![e.to_string().into_bytes()]),
        Err(_) => return std::ptr::null_mut(),
    };
    parts[0] = Part {
        data: std::ptr::null(),
        len: 0,
    };
    for (part, bytes) in parts[start..].iter_mut().zip(&owned) {
        *part = Part {
            data: bytes.as_ptr(),
            len: bytes.len(),
        };
    }
    Box::into_raw(Box::new(owned)).cast()
}

/// # Safety
/// The pointer must be null or the live result of feo_shader_cut. No
/// corresponding Part data may be used after this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_shader_cut_free(result: *mut std::ffi::c_void) {
    if !result.is_null() {
        // SAFETY: the caller returns the sole owner allocated above.
        drop(unsafe { Box::from_raw(result.cast::<Vec<Vec<u8>>>()) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_parameters_and_unicode_spans() -> Result<()> {
        let src = "// αβ\nfragment main0_out main0(array<float, 4> a, uint n [[buffer(2)]])\n{ if (n) {} }";
        let entry = run("entry", &json!({"msl":src,"name":"main0"}))?;
        assert_eq!(entry["start"], 6);
        assert_eq!(entry["end"], src.chars().count());
        assert_eq!(entry["args"], "a, n");
        let shared = shared_body(src).unwrap();
        assert_eq!(shared_body(&shared).as_deref(), Some(shared.as_str()));
        Ok(())
    }

    #[test]
    fn binary_bridge_reports_invalid_groups_and_releases_results() {
        let data = b"MTLB";
        let request = b"[]";
        let mut parts = [const {
            Part {
                data: std::ptr::null(),
                len: 0,
            }
        }; 3];
        // SAFETY: all inputs and output slots are live through the call,
        // and the error buffer is copied before its owner is released.
        unsafe {
            let owner = feo_shader_cut(
                data.as_ptr(),
                data.len(),
                request.as_ptr(),
                request.len(),
                parts.as_mut_ptr(),
                parts.len(),
            );
            assert!(!owner.is_null());
            assert!(!parts[0].data.is_null());
            let error = std::slice::from_raw_parts(parts[0].data, parts[0].len).to_vec();
            feo_shader_cut_free(owner);
            assert_eq!(error, b"Invalid Metal library result capacity");
            feo_shader_cut_free(std::ptr::null_mut());
        }
    }

    #[test]
    fn mismatched_depth_and_invalid_parameters_are_refused() {
        let src = "vertex main0_out main0()\n{\n    return out;\n}\nvertex main0_out main0_z()\n{\n    return out;\n}\n";
        assert!(
            vs_unit(src, &json!({}))
                .unwrap_err()
                .to_string()
                .contains("depth line")
        );
        assert!(
            entry(
                "fragment F main0(int p [[function_constant(c)]]) {}",
                "main0"
            )
            .is_err()
        );
    }
}
