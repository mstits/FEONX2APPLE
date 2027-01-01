//! Lower SPIRV-Cross tessellation to the Mac replay's compute hull and
//! vertex domain stages. Match fields by SPIR-V location so the two stages
//! can be built independently. The shared subdivision MSL stays in the pin.
use anyhow::{Context, Result, anyhow, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fmt::Write,
    fs,
    ops::Range,
    sync::{LazyLock, OnceLock},
};

const CP_SLOTS: usize = 33;
const PATCH_SLOTS: usize = 32;
const CAPTURE_WORDS: usize = 144;
const CP_BUFFER: usize = 14;
const INFO_BUFFER: usize = 15;
const INDEX_BUFFER: usize = 24;
const CAPTURE_BUFFER: usize = 25;
const MODE: u8 = 0x11;
const SPACING: u8 = 0x06;
const WINDING: u8 = 0x08;
const POINT: u8 = 0x20;
const MODE_FIELDS: [&str; 4] = ["mode", "spacing", "winding", "point_mode"];

static KERNEL: OnceLock<String> = OnceLock::new();

macro_rules! pattern {
    ($s:literal) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($s).unwrap());
        &*RE
    }};
}

fn field<'a>(req: &'a Value, key: &str) -> Result<&'a str> {
    req[key]
        .as_str()
        .with_context(|| format!("Missing tessellation field {key}"))
}

fn register(req: &Value) -> Result<Value> {
    ensure!(
        req["layout"]
            == json!([
                CP_SLOTS,
                PATCH_SLOTS,
                CAPTURE_WORDS,
                CP_BUFFER,
                INFO_BUFFER,
                INDEX_BUFFER,
                CAPTURE_BUFFER,
                MODE,
                SPACING,
                WINDING,
                POINT
            ]),
        "Incompatible tessellation layout"
    );
    let msl = field(req, "msl")?;
    ensure!(
        msl.contains("float3 dm_tvert("),
        "Missing tessellation kernel"
    );
    if let Err(other) = KERNEL.set(msl.to_owned()) {
        ensure!(
            KERNEL.get() == Some(&other),
            "Inconsistent tessellation kernel"
        );
    }
    Ok(Value::Null)
}

fn point_enabled(mode: &Value) -> bool {
    match &mode["point_mode"] {
        Value::Null => false,
        Value::Bool(v) => *v,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Object(m) => !m.is_empty(),
        Value::Array(a) => !a.is_empty(),
    }
}

// The mask distinguishes a missing declaration from an explicit default.
// An unsupported spacing is a Python KeyError, distinct from a shader
// rejection (ValueError), so pass the offending key back to the adapter.
fn mode_bits(mode: &Value, complete: bool) -> Result<(u8, u8), Value> {
    let (mut bits, mut mask) = (0, 0);
    if let Some(kind) = mode.get("mode") {
        mask |= MODE;
        match kind.as_str() {
            Some("triangles") => bits |= 1,
            Some("isolines") if !complete => bits |= 0x10,
            _ => {}
        }
    } else if complete {
        return Err("mode".into());
    }
    if let Some(spacing) = mode.get("spacing") {
        mask |= SPACING;
        bits |= match spacing.as_str() {
            Some("equal") => 0,
            Some("fractional_odd") => 2,
            Some("fractional_even") => 4,
            _ => return Err(spacing.clone()),
        };
    } else if complete {
        return Err("spacing".into());
    }
    if let Some(winding) = mode.get("winding") {
        mask |= WINDING;
        if winding == "cw" {
            bits |= WINDING;
        }
    } else if complete {
        return Err("winding".into());
    }
    if !complete && mode.get("point_mode").is_some() {
        mask |= POINT;
        if point_enabled(mode) {
            bits |= POINT;
        }
    }
    Ok((bits, mask))
}

fn resolve(ds: i64, ds_mask: i64, hs: i64, hs_mask: i64) -> i64 {
    // Any undeclared fields come from the hull, then triangles/equal/CCW.
    (ds & ds_mask) | (hs & hs_mask & !ds_mask) | (1 & !(ds_mask | hs_mask))
}

fn mode_fields(mode: &Value, fields: [&str; 4]) -> Vec<Value> {
    fields
        .into_iter()
        .filter_map(|k| mode.get(k).map(|v| json!([k, v])))
        .collect()
}

fn control(req: &Value) -> Result<Value> {
    let ctl: Vec<u8> = serde_json::from_value(req["ctl"].clone())?;
    let ampere = ctl.len() >= 0x48 && ctl.starts_with(&[0x34, 0x12, 0x76, 0x98, 0xc9, 0, 0, 0]);
    let stage = if req["shader"] == "ds" { "ds" } else { "hs" };
    let Some(mode) = crate::job_plan::tess_mode(&ctl, ampere, stage) else {
        return Ok(Value::Null);
    };
    // The two control layouts report fields in different orders.
    let fields = if ampere {
        ["mode", "spacing", "point_mode", "winding"]
    } else {
        MODE_FIELDS
    };
    Ok(Value::Array(mode_fields(&mode, fields)))
}

#[derive(Default)]
struct Variable {
    storage: Option<&'static str>,
    location: Option<u32>,
    patch: bool,
    builtin: Option<u32>,
}

#[derive(Default)]
struct Interface {
    vars: HashMap<u32, Variable>,
    order: Vec<u32>,
}

impl Interface {
    fn parse(words: &[[u8; 4]]) -> Result<Self> {
        let mut io = Self::default();
        let mut at = 5;
        while at < words.len() {
            let word = u32::from_le_bytes(words[at]);
            let n = (word >> 16) as usize;
            ensure!(
                n != 0 && n <= words.len() - at,
                "tessellation: invalid SPIR-V"
            );
            let arg = |i: usize| u32::from_le_bytes(words[at + i]);
            match word & 0xffff {
                71 if n >= 3 => {
                    // OpDecorate
                    let entry = io.vars.entry(arg(1)).or_default();
                    match arg(2) {
                        30 if n >= 4 => entry.location = Some(arg(3)),
                        15 => entry.patch = true,
                        11 if n >= 4 => entry.builtin = Some(arg(3)),
                        _ => {}
                    }
                }
                59 if n >= 4 && matches!(arg(3), 1 | 3) => {
                    // OpVariable
                    let id = arg(2);
                    let entry = io.vars.entry(id).or_default();
                    if entry.storage.is_none() {
                        io.order.push(id);
                    }
                    entry.storage = Some(if arg(3) == 1 { "in" } else { "out" });
                }
                _ => {}
            }
            at += n;
        }
        Ok(io)
    }

    fn rows(&self) -> Value {
        Value::Array(
            self.order
                .iter()
                .map(|id| {
                    let v = &self.vars[id];
                    json!([id, v.storage, v.location, v.patch, v.builtin])
                })
                .collect(),
        )
    }

    fn location(&self, name: &str, storage: &str, patch: bool) -> Result<usize> {
        let id = name
            .strip_prefix("m_")
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .with_context(|| {
                format!("tessellation: member {name} is not a SPIR-V variable name")
            })?;
        let loc = id
            .parse::<u32>()
            .ok()
            .and_then(|id| self.vars.get(&id))
            .filter(|v| v.storage == Some(storage) && v.patch == patch)
            .and_then(|v| v.location)
            .map(|v| v as usize)
            .filter(|&v| v < PATCH_SLOTS);
        loc.with_context(|| {
            let prefix = if patch { "patch " } else { "" };
            format!("tessellation: no {prefix}{storage}put location for {name}")
        })
    }
}

struct Block<'a> {
    range: Range<usize>,
    fields: &'a str,
}

impl<'a> Block<'a> {
    fn lines(&self) -> impl Iterator<Item = &'a str> {
        self.fields
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
    }
}

fn block<'a>(src: &'a str, name: &str) -> Option<Block<'a>> {
    let pattern = match name {
        "main0_in" => pattern!(r"(?s)struct main0_in\s*\{(.*?)\};"),
        "main0_out" => pattern!(r"(?s)struct main0_out\s*\{(.*?)\};"),
        "main0_patchIn" => pattern!(r"(?s)struct main0_patchIn\s*\{(.*?)\};"),
        "main0_patchOut" => pattern!(r"(?s)struct main0_patchOut\s*\{(.*?)\};"),
        _ => return None,
    };
    let c = pattern.captures(src)?;
    Some(Block {
        range: c.get(0)?.range(),
        fields: c.get(1)?.as_str(),
    })
}

struct Member<'a> {
    scalar: &'a str,
    width: &'a str,
    name: &'a str,
    attribute: &'a str,
}

impl<'a> Member<'a> {
    fn parse(line: &'a str, role: &str, input: bool) -> Result<Self> {
        let c = pattern!(r"^(float|int|uint)([0-9]?) (\w+)(?: \[\[([^\]]*)\]\])?;$")
            .captures(line)
            .with_context(|| format!("tessellation: unknown {role} {line}"))?;
        let attribute = c.get(4).map_or("", |v| v.as_str());
        let valid = if input {
            attribute.starts_with("attribute(")
        } else {
            attribute.is_empty()
        };
        ensure!(valid, "tessellation: unknown {role} {line}");
        Ok(Self {
            scalar: c.get(1).unwrap().as_str(),
            width: c.get(2).unwrap().as_str(),
            name: c.get(3).unwrap().as_str(),
            attribute,
        })
    }

    fn slot(&self, io: &Interface, storage: &str, patch: bool) -> Result<usize> {
        if self.name == "gl_Position" && !patch {
            Ok(CP_SLOTS - 1)
        } else {
            io.location(self.name, storage, patch)
        }
    }

    fn capture(&self, io: &Interface) -> Result<String> {
        let base = if self.name == "gl_Position" {
            0
        } else {
            let loc = io.location(self.name, "in", false)?;
            let arg = self
                .attribute
                .strip_prefix("attribute(")
                .unwrap_or_default();
            let attr = arg
                .char_indices()
                .next_back()
                .map_or("", |(end, _)| &arg[..end]);
            let value = attr
                .trim()
                .parse::<i64>()
                .map_err(|_| anyhow!("invalid literal for int() with base 10: '{attr}'"))?;
            ensure!(
                value == loc as i64,
                "tessellation: hull input {} attribute is not its location",
                self.name
            );
            16 + 4 * loc
        };
        let n = self.width.parse::<usize>().unwrap_or(1);
        let suffix = if n > 1 { self.width } else { "" };
        let words = (base..base + n)
            .map(|i| format!("dm_r[{i}]"))
            .collect::<Vec<_>>()
            .join(", ");
        let read = format!("uint{suffix}({words})");
        Ok(if self.scalar == "uint" {
            read
        } else {
            format!("as_type<{}{suffix}>({read})", self.scalar)
        })
    }
}

fn plain_struct(name: &str, fields: &[String]) -> String {
    format!("struct {name}\n{{\n{}\n}};", fields.join("\n"))
}

// One float4-sized slot per location. Keep the original names and slot
// types, including integer outputs. A missing location still occupies space.
fn output_struct(b: &Block<'_>, io: &Interface, name: &str, patch: bool) -> Result<String> {
    let mut members = Vec::new();
    for line in b.lines() {
        let m = Member::parse(line, "hull output", false)?;
        members.push((m.slot(io, "out", patch)?, m));
    }
    let slots = if patch { PATCH_SLOTS } else { CP_SLOTS };
    let mut by = vec![None; slots];
    for (slot, m) in members {
        ensure!(
            m.width == "4" && by[slot].is_none(),
            "tessellation: {name}.{} is not one 4-component slot",
            m.name
        );
        by[slot] = Some(format!("    {}4 {};", m.scalar, m.name));
    }
    let fields: Vec<_> = by
        .into_iter()
        .enumerate()
        .map(|(i, m)| m.unwrap_or_else(|| format!("    float4 dm_p{i};")))
        .collect();
    Ok(plain_struct(name, &fields))
}

// Hull output is a compute entry. The input array is still written by each
// invocation, but its data now comes from the vertex capture, indexed by the
// patch. Out-of-range control point reads have Maxwell's zero semantics.
fn hull(mut src: String, io: &Interface) -> Result<(String, Vec<Value>)> {
    ensure!(
        pattern!(r"\bkernel void main0\(main0_in in \[\[stage_in\]\], ").is_match(&src),
        "tessellation: hull kernel without a stage_in control point"
    );
    let out_cp = pattern!(r"device main0_out\* gl_out = &spvOut\[gl_PrimitiveID \* (\d+)\];")
        .captures(&src)
        .context("tessellation: hull output control point count not found")?[1]
        .parse::<u64>()?;
    let input = block(&src, "main0_in").context("tessellation: hull without main0_in")?;
    let mut fields = Vec::new();
    let mut loads = String::new();
    for line in input.lines() {
        let m = Member::parse(line, "hull input", true)?;
        writeln!(loads, "        in.{} = {};", m.name, m.capture(io)?)?;
        fields.push(format!("    {}{} {};", m.scalar, m.width, m.name));
    }
    let mut plain = plain_struct("main0_in", &fields);
    plain.push_str("\n\n// Maxwell reads an input control point past the patch (the translator's index 0x80000000 for one) as zero\n");
    plain.push_str("static inline main0_in dm_gin(threadgroup main0_in* p, int i, uint n) { return uint(i) < n ? p[i] : main0_in{}; }");
    src.replace_range(input.range, &plain);

    for (name, patch) in [("main0_out", false), ("main0_patchOut", true)] {
        let Some(b) = block(&src, name) else {
            ensure!(patch, "tessellation: hull without main0_out");
            continue;
        };
        let plain = output_struct(&b, io, name, patch)?;
        src.replace_range(b.range, &plain);
    }

    let stage_in = "kernel void main0(main0_in in [[stage_in]], ";
    if let Some(start) = src.find(stage_in) {
        src.replace_range(start..start + stage_in.len(), "kernel void main0(");
    }
    let last = "threadgroup main0_in* gl_in [[threadgroup(0)]])";
    if let Some(start) = src.find(last) {
        let params = format!(
            ", device const uint* dm_tidx [[buffer({INDEX_BUFFER})]], device const uint* dm_tcap [[buffer({CAPTURE_BUFFER})]]"
        );
        src.insert_str(start + last.len() - 1, &params);
    }
    ensure!(
        src.contains("dm_tcap"),
        "tessellation: hull kernel parameters not recognized"
    );
    let start = pattern!(r"kernel void main0\([^{]*\)\s*\{\n")
        .find(&src)
        .context("tessellation: hull kernel body not found")?
        .end();
    let prologue = format!(
        "    main0_in in = {{}};\n    if (gl_InvocationID < spvIndirectParams[0])\n    {{\n        device const uint* dm_r = dm_tcap + ulong(dm_tidx[gl_PrimitiveID * spvIndirectParams[0] + gl_InvocationID]) * {CAPTURE_WORDS}u;\n{loads}    }}\n"
    );
    src.insert_str(start, &prologue);
    let out =
        pattern!(r"\bgl_in\[(_\d+)\]").replace_all(&src, "dm_gin(gl_in, $1, spvIndirectParams[0])");
    ensure!(
        out.contains("gl_in[gl_InvocationID] = in;"),
        "tessellation: hull without its control point store"
    );
    let facts = vec![
        json!(["out_cp", out_cp]),
        json!(["in_bytes", fields.len() * 16]),
    ];
    Ok((out.into_owned(), facts))
}

const PATCH_PARAM: &str = "main0_patchIn patchIn [[stage_in]]";
const CP_HELPER: &str = "template<typename T> struct dm_cps
{
    T e[32];
    uint n;
    T operator[](uint i) const thread { return i < n && i < 32u ? e[i] : T{}; }
    uint size() const thread { return n; }
};

";

fn domain_entry(src: &str) -> Option<regex::Captures<'_>> {
    pattern!(r"(?s)\[\[ patch\(\w+, \d+\) \]\] vertex main0_out main0\((.*?)\)\s*\{\n")
        .captures(src)
}

fn parameters(params: &str) -> Result<(String, bool)> {
    let mut keep = Vec::new();
    let mut patch = false;
    for param in params.split(", ").map(str::trim) {
        match param {
            PATCH_PARAM => patch = true,
            ""
            | "float3 gl_TessCoord [[position_in_patch]]"
            | "uint gl_PrimitiveID [[patch_id]]" => {}
            p if p.starts_with("constant spvDescriptorSetBuffer0& ") => keep.push(p),
            _ => bail!("tessellation: unknown domain parameter {param}"),
        }
    }
    keep.push("uint dm_vid [[vertex_id]]");
    let head = format!(
        "vertex main0_out main0({}, device const float4* dm_tbuf [[buffer({CP_BUFFER})]], constant uint4* dm_tinfo [[buffer({INFO_BUFFER})]])\n{{\n",
        keep.join(", ")
    );
    Ok((head, patch))
}

#[derive(Default)]
struct Domain {
    control_reads: String,
    patch_reads: String,
    has_cps: bool,
    has_patch: bool,
}

impl Domain {
    fn inputs(
        &mut self,
        src: &mut String,
        io: &Interface,
        patch: bool,
        kernel: &str,
    ) -> Result<()> {
        let (name, role) = if patch {
            ("main0_patchIn", "domain patch input")
        } else {
            ("main0_in", "domain input")
        };
        let b = block(src, name);
        ensure!(
            !patch || b.is_some() == self.has_patch,
            "tessellation: domain patch input struct and parameter disagree"
        );
        let Some(b) = b else {
            return Ok(());
        };
        let mut fields = Vec::new();
        for line in b.lines() {
            if patch && line == "patch_control_point<main0_in> gl_in;" {
                self.has_cps = true;
                fields.push("    dm_cps<main0_in> gl_in;".to_owned());
                continue;
            }
            let m = Member::parse(line, role, true)?;
            ensure!(
                m.width == "4",
                "tessellation: {role} {} is not a 4-component slot",
                m.name
            );
            let slot = m.slot(io, "in", patch)?;
            fields.push(format!("    {}4 {};", m.scalar, m.name));
            let mut read = if patch {
                format!("dm_pp[{slot}u]")
            } else {
                format!("dm_cp[dm_i * {CP_SLOTS}u + {slot}u]")
            };
            if m.scalar != "float" {
                read = format!("as_type<{}4>({read})", m.scalar);
            }
            if patch {
                writeln!(self.patch_reads, "    patchIn.{} = {read};", m.name)?;
            } else {
                writeln!(
                    self.control_reads,
                    "        patchIn.gl_in.e[dm_i].{} = {read};",
                    m.name
                )?;
            }
        }
        let mut plain = String::new();
        if patch {
            writeln!(plain, "{CP_HELPER}{kernel}")?;
        }
        plain.push_str(&plain_struct(name, &fields));
        src.replace_range(b.range, &plain);
        Ok(())
    }

    // Each expansion-list entry describes six vertices. The high bits
    // identify the patch and the low 12 bits select its local pair of
    // triangles. The host resolves the mode when pairing the two stages.
    fn prologue(&self, out: &mut String) -> Result<()> {
        if self.has_cps {
            out.push_str("    uint dm_ncp = dm_tinfo[0].y;\n");
        }
        out.push_str("    uint dm_e = ((device const uint*)((device const uchar*)dm_tbuf + dm_tinfo[1].y))[dm_vid / 6u];
    uint gl_PrimitiveID = dm_e >> 12, dm_k = dm_vid % 6u;
    device const half* dm_lev = (device const half*)((device const uchar*)dm_tbuf + dm_tinfo[1].x) + ulong(gl_PrimitiveID) * 6u;
    float3 gl_TessCoord = dm_tvert(dm_e & 4095u, dm_k, dm_lev, float(dm_tinfo[1].w), dm_tinfo[1].z);
");
        if self.has_cps {
            writeln!(
                out,
                "    device const float4* dm_cp = dm_tbuf + ulong(gl_PrimitiveID) * dm_ncp * {CP_SLOTS}u;"
            )?;
        }
        if self.has_patch {
            writeln!(
                out,
                "    device const float4* dm_pp = dm_tbuf + dm_tinfo[0].z / 16u + ulong(gl_PrimitiveID) * {PATCH_SLOTS}u;"
            )?;
            out.push_str("    main0_patchIn patchIn;\n");
        }
        if self.has_cps {
            out.push_str(
                "    patchIn.gl_in.n = dm_ncp;
    for (uint dm_i = 0; dm_i < dm_ncp && dm_i < 32u; dm_i++)
    {
",
            );
            out.push_str(&self.control_reads);
            out.push_str("    }\n");
        }
        out.push_str(&self.patch_reads);
        Ok(())
    }
}

fn body_end(body: &str) -> usize {
    let mut depth = 1usize;
    for (at, b) in body.bytes().enumerate() {
        match b {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return at;
                }
            }
            _ => {}
        }
    }
    // The reference keeps the final character as the entry suffix even
    // for truncated text. The return check below still applies.
    body.char_indices().next_back().map_or(0, |(at, _)| at)
}

fn domain(mut src: String, io: &Interface, kernel: &str) -> Result<String> {
    let entry = domain_entry(&src).context("tessellation: domain without a patch vertex entry")?;
    let (head, has_patch) = parameters(&entry[1])?;
    let mut d = Domain {
        has_patch,
        ..Default::default()
    };
    d.inputs(&mut src, io, false, kernel)?;
    d.inputs(&mut src, io, true, kernel)?;
    ensure!(
        block(&src, "main0_out")
            .is_some_and(
                |b| pattern!(r"float4 (\w+) \[\[position(?:, invariant)?\]\];").is_match(b.fields)
            ),
        "tessellation: domain output without a position"
    );
    let entry = domain_entry(&src)
        .context("tessellation: domain entry point not found")?
        .get(0)
        .unwrap();
    let end = entry.end() + body_end(&src[entry.end()..]);
    let body = &src[entry.end()..end];
    ensure!(
        body.contains("return out;"),
        "tessellation: domain without return"
    );
    let mut out = String::with_capacity(src.len() + 1024);
    out.push_str(&src[..entry.start()]);
    if !d.has_patch {
        writeln!(out, "{kernel}")?;
    }
    out.push_str(&head);
    d.prologue(&mut out)?;
    if d.has_cps {
        out.push_str(body);
    } else {
        // Procedural domains have no gl_in member. The size still comes
        // from the same draw-time control-point count.
        out.push_str(
            &pattern!(r"(uint gl_PatchVerticesIn = )\w+\.gl_in\.size\(\);")
                .replace_all(body, "${1}dm_tinfo[0].y;"),
        );
    }
    out.push_str(&src[end..]);
    Ok(out)
}

fn check_domain(mode: &Value) -> Result<()> {
    ensure!(!mode.is_null(), "tessellation: domain mode is missing");
    ensure!(
        mode["mode"] != "isolines",
        "tessellation: domain mode isolines is not implemented (quads and triangles)"
    );
    ensure!(
        !point_enabled(mode),
        "tessellation: domain point mode is not implemented"
    );
    Ok(())
}

fn rewrite(action: &str, req: &Value) -> Result<Value> {
    let mode = &req["mode"];
    // Domain eligibility is checked before opening SPIR-V. For hulls,
    // mode metadata is only consumed after a successful rewrite.
    if action == "domain" {
        check_domain(mode)?;
    }
    let bits = mode_bits(mode, false);
    if action == "domain"
        && let Err(key) = &bits
    {
        return Ok(json!({"key": key}));
    }
    let path = field(req, "path")?;
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(e) => {
            if let Some(errno) = e.raw_os_error() {
                return Ok(json!({"errno":errno}));
            }
            return Err(e.into());
        }
    };
    let (words, tail) = data.as_chunks::<4>();
    if !tail.is_empty() {
        return Ok(json!({"unpack":words.len()*4}));
    }
    let io = Interface::parse(words)?;
    if action == "io" {
        return Ok(io.rows());
    }
    let src = field(req, "src")?.to_owned();
    let (source, mut facts) = if action == "hull" {
        hull(src, &io)?
    } else {
        let kernel = KERNEL.get().context("Missing tessellation kernel")?;
        (domain(src, &io, kernel)?, Vec::new())
    };
    let (md, mask) = match bits {
        Ok(pair) => pair,
        Err(key) => return Ok(json!({"key":key})),
    };
    let layout = [
        json!(["cp_slots", CP_SLOTS]),
        json!(["patch_slots", PATCH_SLOTS]),
    ];
    let flags = [json!(["md", md]), json!(["md_mask", mask])];
    // Preserve the different key order emitted in the two reflection files.
    if action == "hull" {
        facts.extend(layout);
        facts.extend(flags);
    } else {
        facts.extend(flags);
        facts.extend(layout);
    }
    facts.extend(mode_fields(mode, MODE_FIELDS));
    Ok(Value::Array(vec![source.into(), Value::Array(facts)]))
}

pub(crate) fn run(action: &str, req: &Value) -> Result<Value> {
    match action {
        "kernel" => register(req),
        "control" => control(req),
        "resolve" => {
            let [ds, ds_mask, hs, hs_mask] = serde_json::from_value(req["fields"].clone())?;
            Ok(resolve(ds, ds_mask, hs, hs_mask).into())
        }
        "bits" | "mask" => Ok(match mode_bits(&req["mode"], action == "bits") {
            Ok((bits, _)) if action == "bits" => bits.into(),
            Ok(pair) => json!(pair),
            Err(key) => json!({"key":key}),
        }),
        "io" | "hull" | "domain" => rewrite(action, req),
        _ => bail!("Unknown tessellation action {action}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_mode_pairs_resolve_field_by_field() {
        let hs =
            json!({"mode":"isolines","point_mode":true,"winding":"cw","spacing":"fractional_even"});
        let ds =
            json!({"mode":"quads","point_mode":false,"winding":"ccw","spacing":"fractional_odd"});
        let partial = |v: &Value, mask| {
            let mut selected = json!({});
            for (i, k) in MODE_FIELDS.iter().enumerate() {
                if mask & (1 << i) != 0 {
                    selected[*k] = v[*k].clone();
                }
            }
            mode_bits(&selected, false).unwrap()
        };
        for d in 0..16 {
            for h in 0..16 {
                let (ds, dm) = partial(&ds, d);
                let (hs, hm) = partial(&hs, h);
                let value = resolve(ds.into(), dm.into(), hs.into(), hm.into());
                for (bit, mask) in [MODE, SPACING, WINDING, POINT].into_iter().enumerate() {
                    let expected = if d & (1 << bit) != 0 {
                        2
                    } else if h & (1 << bit) != 0 {
                        0x3c
                    } else {
                        1
                    };
                    assert_eq!(value & i64::from(mask), expected & i64::from(mask));
                }
            }
        }
    }

    #[test]
    fn decoration_order_and_duplicate_variables() -> Result<()> {
        let mut words = vec![0u32; 5];
        words.extend([
            0x40047, 7, 30, 31, 0x30047, 7, 15, 0x4003b, 1, 8, 1, 0x4003b, 1, 7, 1, 0x40047, 8, 11,
            3, 0x4003b, 1, 8, 3,
        ]);
        let mut data = words.into_iter().map(u32::to_le_bytes).collect::<Vec<_>>();
        let io = Interface::parse(&data)?;
        assert_eq!(
            io.rows(),
            json!([[8, "out", null, false, 3], [7, "in", 31, true, null]])
        );
        assert_eq!(io.location("m_7", "in", true)?, 31);
        assert!(io.location("m_7", "in", false).is_err());
        assert!(io.location("m_8", "out", false).is_err());
        data.pop();
        assert!(Interface::parse(&data).is_err());
        Ok(())
    }

    #[test]
    fn capture_record_and_position_slot() -> Result<()> {
        let mut io = Interface::default();
        io.vars.insert(
            3,
            Variable {
                location: Some(31),
                storage: Some("in"),
                ..Default::default()
            },
        );
        let input = Member::parse("int2 m_3 [[attribute(31)]];", "hull input", true)?;
        assert_eq!(
            input.capture(&io)?,
            "as_type<int2>(uint2(dm_r[140], dm_r[141]))"
        );
        let position = Member::parse("float4 gl_Position [[attribute(31)]];", "hull input", true)?;
        assert_eq!(
            position.capture(&io)?,
            "as_type<float4>(uint4(dm_r[0], dm_r[1], dm_r[2], dm_r[3]))"
        );
        assert_eq!(position.slot(&io, "out", false)?, 32);
        assert!(position.slot(&io, "out", true).is_err());
        Ok(())
    }

    #[test]
    fn procedural_domain_keeps_nested_body_and_suffix() -> Result<()> {
        let src = "struct main0_out { float4 pos [[position, invariant]]; };\n\
            [[ patch(triangle, 3) ]] vertex main0_out main0(uint gl_PrimitiveID [[patch_id]])\n{\n\
            uint gl_PatchVerticesIn = _0.gl_in.size();\n\
            if (x) { out.pos = y; } return out;\n}\n// suffix";
        let out = domain(src.to_owned(), &Interface::default(), "// shared kernel\n")?;
        assert!(
            out.contains("// shared kernel\n\nvertex main0_out main0(uint dm_vid [[vertex_id]]")
        );
        assert!(out.contains("uint gl_PatchVerticesIn = dm_tinfo[0].y;"));
        assert!(!out.contains("patchIn"));
        assert!(out.ends_with("if (x) { out.pos = y; } return out;\n}\n// suffix"));
        Ok(())
    }
}
