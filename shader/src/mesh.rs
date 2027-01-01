//! Compose a pulling vertex shader and a lean geometry kernel into one
//! triangle mesh shader. Adapted from nxnative dmsh_mesh.py (MIT).
use crate::{geometry, pull, side::params};
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashSet},
    fmt::Write,
    sync::LazyLock,
};

const PRIMS: usize = 32;
const MESH_BYTES: i64 = 32768;
const DRAW_SLOT: usize = 12;
const GS_SLOT: usize = 13;
const RUN_SLOTS: usize = 31;

macro_rules! pattern {
    ($expr:literal) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($expr).unwrap());
        &*RE
    }};
}

fn out_bytes(src: &str) -> Result<i64> {
    let fields = geometry::output_struct(src).context("mesh: no main0_out")?;
    let member = pattern!(
        r"^\s*(float|int|uint|half|short|ushort)([234]?) \w+(?: \[(\d+)\])?(?: \[\[.*\]\])?\s*$"
    );
    let mut total = 0i64;
    for item in fields.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        let cap = member
            .captures(item)
            .with_context(|| format!("mesh: vertex output member {item}"))?;
        let scalar = match &cap[1] {
            "half" | "short" | "ushort" => 2,
            _ => 4,
        };
        let width = cap[2].parse::<i64>().unwrap_or(1);
        let count = cap.get(3).map_or(Ok(1), |m| m.as_str().parse::<i64>())?;
        total = count
            .checked_mul(width * scalar)
            .and_then(|n| total.checked_add(n))
            .context("mesh: vertex output size overflow")?;
    }
    Ok(total)
}

fn prims_for(bytes: i64) -> Result<usize> {
    // Three vertices and a four-byte primitive per triangle. Compare by
    // division to avoid overflowing even on an oversized array declaration.
    for p in [32, 16, 8, 4, 2, 1] {
        if bytes <= (MESH_BYTES - 4 * p) / (3 * p) {
            return Ok(p as usize);
        }
    }
    bail!("mesh: one triangle of {bytes}-byte vertices exceeds the mesh output limit")
}

fn guards(src: &str) -> Vec<&str> {
    let mut seen = HashSet::new();
    pattern!(r"(?m)^\s*#ifndef (\w+)\s*\n\s*#define (\w+)")
        .captures_iter(src)
        .filter_map(|cap| {
            let name = cap.get(1)?.as_str();
            (name == &cap[2] && seen.insert(name)).then_some(name)
        })
        .collect()
}

// Metal function constants must keep plain names and unique indices across
// the two namespaces. Strip includes without changing any retained line.
fn strip_head<'a>(src: &'a str, hoisted: &mut BTreeMap<u64, &'a str>) -> Result<String> {
    let header = pattern!(r"^\s*(?:#include\b|using namespace metal;)");
    let constant =
        pattern!(r"^\s*(constant\s+\w+\s+\w+\s+\[\[function_constant\((\d+)\)\]\];)(?:\s*//.*)?$");
    let mut keep = Vec::new();
    for line in src.split('\n') {
        if header.is_match(line) {
            continue;
        }
        let Some(cap) = constant.captures(line) else {
            keep.push(line);
            continue;
        };
        let index = cap[2].parse::<u64>()?;
        let decl = cap.get(1).unwrap().as_str();
        if let Some(prev) = hoisted.insert(index, decl)
            && prev != decl
        {
            let repr = |s: &str| s.replace('\t', "\\t").replace('\r', "\\r");
            bail!(
                "mesh: conflicting function_constant({index}): '{}' vs '{}'",
                repr(prev),
                repr(decl)
            );
        }
    }
    Ok(keep.join("\n"))
}

static PARAM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(.+?) (\w+) \[\[(\w+)(?:\((\d+)\))?\]\]$").unwrap());

struct Vertex {
    resources: String,
    takes: Option<String>,
    calls: Vec<String>,
}

// Only constant references whose slots exist in the run table can be
// reconstructed per draw. All supported resources work for single draws.
fn run_bindings(resources: &[String]) -> Option<String> {
    let slot = pattern!(r"^constant (.+?)& (\w+) \[\[buffer\((\d+)\)\]\]$");
    let mut takes = String::new();
    for resource in resources {
        let cap = slot.captures(resource)?;
        if cap[3].parse::<usize>().ok()? >= RUN_SLOTS {
            return None;
        }
        let (ty, name, index) = (&cap[1], &cap[2], &cap[3]);
        write!(
            takes,
            "\n    constant {ty}& {name} = *(constant {ty}*)dm_r.slot[{index}];"
        )
        .unwrap();
    }
    Some(takes)
}

fn vertex(src: &mut String, has_z: bool) -> Result<Vertex> {
    let headers = [
        ("main0", pattern!(r"\nvertex \w+ main0\(([^\n]*)\)\n\{\n")),
        (
            "main0_z",
            pattern!(r"\nvertex \w+ main0_z\(([^\n]*)\)\n\{\n"),
        ),
    ];
    let mut resources = Vec::new();
    let mut calls = Vec::new();
    for (name, header) in headers.into_iter().take(1 + usize::from(has_z)) {
        let entry = header
            .captures(src)
            .with_context(|| format!("mesh: no vertex {name}"))?;
        let mut args = Vec::new();
        let mut decl = Vec::new();
        let mut bindings = Vec::new();
        for p in params(&entry[1]) {
            let cap = PARAM
                .captures(p)
                .with_context(|| format!("mesh: vertex parameter {p}"))?;
            let id = cap.get(2).unwrap().as_str();
            decl.push(format!("{} {id}", &cap[1]));
            args.push(match &cap[3] {
                "vertex_id" => "dm_vid",
                "instance_id" => "dm_iid",
                "base_instance" => "dm_bi",
                "base_vertex" => "dm_bv",
                "buffer"
                    if cap.get(4).is_some_and(|m| {
                        !matches!(m.as_str().parse::<usize>(), Ok(DRAW_SLOT | GS_SLOT))
                    }) =>
                {
                    bindings.push(p.to_owned());
                    id
                }
                _ => bail!("mesh: vertex parameter {p}"),
            });
        }
        ensure!(
            calls.is_empty() || resources == bindings,
            "mesh: entries differ in resources"
        );
        resources = bindings;
        calls.push(format!("dm_vs_{name}({})", args.join(", ")));
        let replacement = format!(
            "\nstatic inline main0_out dm_vs_{name}({})\n{{\n",
            decl.join(", ")
        );
        src.replace_range(entry.get(0).unwrap().range(), &replacement);
    }
    Ok(Vertex {
        resources: resources.join(", "),
        takes: run_bindings(&resources),
        calls,
    })
}

// A triangle list has an identity topology map. Replace each lookup by
// uint(index), tracking nested lookups and unrelated subscripts in one pass.
fn topology(body: &str) -> Result<Cow<'_, str>> {
    const TABLE: &str = "spvDescriptorSet0.trb_data[";
    if !body.contains(TABLE) {
        return Ok(Cow::Borrowed(body));
    }
    let mut out = String::with_capacity(body.len());
    let mut active = Vec::new();
    let mut start = 0;
    let mut depth = 0usize;
    for (at, op) in body.match_indices(['[', ']']) {
        if op == "[" {
            depth += 1;
            if body[..=at].ends_with(TABLE) {
                active.push(depth);
                out.push_str(&body[start..at + 1 - TABLE.len()]);
                out.push_str("uint(");
                start = at + 1;
            }
        } else {
            if active.last() == Some(&depth) {
                active.pop();
                out.push_str(&body[start..at]);
                out.push(')');
                start = at + 1;
            }
            depth = depth.saturating_sub(1);
        }
    }
    ensure!(active.is_empty(), "mesh: kernel output not understood");
    out.push_str(&body[start..]);
    Ok(Cow::Owned(out))
}

fn kernel(src: &str) -> Result<(String, String)> {
    let entry = pattern!(r"\nkernel \w+ main0\(([^\n]*)\)\n\{\n")
        .captures(src)
        .context("mesh: no kernel main0")?;
    let mut decl = Vec::new();
    let mut args = Vec::new();
    for p in params(&entry[1]) {
        let cap = PARAM
            .captures(p)
            .with_context(|| format!("mesh: kernel parameter {p}"))?;
        args.push(match &cap[3] {
            "thread_position_in_grid" => "uint3(dm_p0 + dm_t, 0u, 0u)",
            "thread_index_in_simdgroup" => "dm_sg",
            _ if p == "constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]]" => {
                "dm_gset"
            }
            _ => bail!("mesh: kernel parameter {p}"),
        });
        decl.push(p.split_once(" [[").unwrap().0);
    }
    decl.extend([
        "threadgroup float* dm_rec",
        "uint dm_capture_base",
        "thread uint& dm_mask",
    ]);
    let span = entry.get(0).unwrap();
    let body = &src[span.end()..];
    ensure!(
        !pattern!(r"\bthreadgroup(?:_barrier)?\b").is_match(body),
        "mesh: kernel uses threadgroup memory"
    );
    // Primitive IDs are draw-wide. Only the capture address is local to
    // the mesh threadgroup, including in a batched draw.
    let capture = pattern!(r"\(\*spvDescriptorSet0\.vertex_output\)\._m0\[(\w+)\]")
        .replace_all(body, "dm_rec[uint($1) - dm_capture_base]");
    let mapped = topology(&capture)?;
    let masked = pattern!(r"\(\*spvDescriptorSet0\.geometry_vb_output\)\._m0\[\w+\] = (\w+);")
        .replace_all(&mapped, "dm_mask = as_type<uint>($1);");
    ensure!(matches!(masked, Cow::Owned(_)), "mesh: no mask store");
    let body = pattern!(r"\n\s*\(\*spvDescriptorSet0\.geometry_ib_output\)\._m0\[\w+\] = [^;]+;")
        .replace_all(&masked, "");
    ensure!(
        !pattern!(r"vertex_output|geometry_vb_output|geometry_ib_output|trb_data\[")
            .is_match(&body),
        "mesh: kernel output not understood"
    );
    let source = format!(
        "{}\nstatic inline void dm_gs({})\n{{\n{body}",
        &src[..span.start()],
        decl.join(", ")
    );
    Ok((source, args.join(", ")))
}

fn combined_head(vs: &str, gs: &str) -> Result<String> {
    let mut constants = BTreeMap::new();
    let vertex = strip_head(vs, &mut constants)?;
    let kernel = strip_head(gs, &mut constants)?;
    let mut out = String::from(
        "#include <metal_stdlib>\n#include <simd/simd.h>\n#include <metal_atomic>\nusing namespace metal;\n",
    );
    for decl in constants.values() {
        writeln!(out, "{decl}").unwrap();
    }
    writeln!(out, "namespace dm_v {{\n{vertex}\n}}").unwrap();
    // Each namespace needs its own copy of a shared guarded helper.
    for name in guards(vs) {
        writeln!(out, "#undef {name}").unwrap();
    }
    writeln!(out, r#"namespace dm_g {{
{kernel}
}}
using namespace dm_v;
struct dm_mesh_draw {{ device const uchar* ib; uint itype; uint first; uint count; int base_vertex; uint base_instance; }};
struct dm_mesh_prim {{ bool culled [[primitive_culled]]; }};
struct dm_mesh_rec {{ constant uchar* slot[{RUN_SLOTS}]; dm_mesh_draw d; uint group_end; uint n; }};"#).unwrap();
    Ok(out)
}

struct Capture {
    stores: String,
    count: usize,
    remap: Option<String>,
}

impl Capture {
    fn new(reads: &[i64], outputs: &[(usize, String)], has_z: bool) -> Result<Self> {
        let words: BTreeMap<_, _> = outputs
            .iter()
            .map(|(i, expr)| (*i as i64, &expr[4..]))
            .collect();
        // The kernel observes raw guest clip Z. For the GL entry alone,
        // remap it after the capture and before writing the raster vertex.
        let remap = if reads.contains(&2)
            && let Some(z) = words.get(&2)
        {
            ensure!(has_z, "mesh: clip z requires main0_z");
            let w = words.get(&3).context("mesh: missing clip w")?;
            Some(format!(
                "\n        dm_o.{z} = fma(dm_o.{z}, 0.5, dm_o.{w} * 0.5);"
            ))
        } else {
            None
        };
        let count = reads.len();
        let mut stores = String::new();
        for (i, &word) in reads.iter().enumerate() {
            if i > 0 {
                stores.push(' ');
            }
            write!(stores, "dm_rec[dm_t * {count}u + {i}u] = as_type<float>(").unwrap();
            if let Some(field) = words.get(&word) {
                write!(stores, "dm_o.{field}").unwrap();
            } else if matches!(word, 3 | 4) || (word >= 19 && word % 4 == 3) {
                stores.push_str("0x3f800000u");
            } else {
                stores.push_str("0u");
            }
            stores.push_str(");");
        }
        Ok(Self {
            stores,
            count,
            remap,
        })
    }

    fn emit(&self, out: &mut String, p: usize, vertex: &Vertex, kernel_args: &str) {
        let suffix = if p == PRIMS {
            String::new()
        } else {
            format!("_p{p}")
        };
        let head = format!(
            "metal::mesh<main0_out, dm_mesh_prim, {}, {p}, metal::topology::triangle> dm_m",
            3 * p
        );
        let stores = &self.stores;
        let stride = 3 * self.count;
        let words = p * stride;
        for (i, call) in vertex.calls.iter().enumerate() {
            let depth = if i == 0 { "" } else { "_z" };
            let (call, fix) = match (i, &self.remap) {
                (0, Some(remap)) => (&vertex.calls[1], remap.as_str()),
                _ => (call, ""),
            };
            let body = format!(
                r#"
    threadgroup float dm_rec[{words}];
    uint dm_p0 = dm_tg * {p}u, dm_np = min({p}u, dm_d.count / 3u - dm_p0);
    if (dm_t < dm_np * 3u) {{
        uint dm_i = dm_d.first + dm_p0 * 3u + dm_t;
        uint dm_ix = dm_d.itype == 0u ? dm_i : dm_d.itype == 1u ? uint(dm_d.ib[dm_i]) : dm_d.itype == 2u ? uint(((device const ushort*)dm_d.ib)[dm_i]) : ((device const uint*)dm_d.ib)[dm_i];
        uint dm_vid = dm_ix + uint(dm_d.base_vertex), dm_bv = uint(dm_d.base_vertex), dm_bi = dm_d.base_instance, dm_iid = dm_bi;
        main0_out dm_o = {call};
        {stores}{fix}
        dm_m.set_vertex(dm_t, dm_o);
    }}
    if (dm_t == 0u) dm_m.set_primitive_count(dm_np);
    threadgroup_barrier(mem_flags::mem_threadgroup);
    if (dm_t < dm_np) {{
        uint dm_mask = 0u;
        dm_g::dm_gs({kernel_args}, dm_rec, dm_p0 * {stride}u, dm_mask);
        dm_m.set_index(dm_t * 3u, dm_t * 3u); dm_m.set_index(dm_t * 3u + 1u, dm_t * 3u + 1u); dm_m.set_index(dm_t * 3u + 2u, dm_t * 3u + 2u);
        dm_m.set_primitive(dm_t, dm_mesh_prim{{(dm_mask & 1u) == 0u}});
    }}
}}"#
            );
            writeln!(out, r#"[[mesh]] void dm_mesh{depth}{suffix}({head}, {},
    constant dm_mesh_draw& dm_d [[buffer({DRAW_SLOT})]], constant dm_g::spvDescriptorSetBuffer0& dm_gset [[buffer({GS_SLOT})]],
    uint dm_t [[thread_index_in_threadgroup]], uint dm_tg [[threadgroup_position_in_grid]], uint dm_sg [[thread_index_in_simdgroup]])
{{{body}"#, vertex.resources).unwrap();
            if let Some(takes) = &vertex.takes {
                writeln!(out, r#"[[mesh]] void dm_mesh_run{depth}{suffix}({head}, constant dm_mesh_rec* dm_run [[buffer({DRAW_SLOT})]],
    uint dm_t [[thread_index_in_threadgroup]], uint dm_tgr [[threadgroup_position_in_grid]], uint dm_sg [[thread_index_in_simdgroup]])
{{
    uint dm_lo = 0u, dm_hi = dm_run[0].n - 1u;   // the draw this threadgroup belongs to: the first whose group_end is past it
    while (dm_lo < dm_hi) {{ uint dm_mid = (dm_lo + dm_hi) / 2u; if (dm_run[dm_mid].group_end <= dm_tgr) dm_lo = dm_mid + 1u; else dm_hi = dm_mid; }}
    constant dm_mesh_rec& dm_r = dm_run[dm_lo];
    uint dm_tg = dm_tgr - (dm_lo ? dm_run[dm_lo - 1u].group_end : 0u);
    constant dm_mesh_draw& dm_d = dm_r.d;
    constant dm_g::spvDescriptorSetBuffer0& dm_gset = *(constant dm_g::spvDescriptorSetBuffer0*)dm_r.slot[{GS_SLOT}];{takes}{body}"#).unwrap();
            }
        }
    }
}

fn text<'a>(req: &'a Value, field: &str) -> Result<&'a str> {
    req[field]
        .as_str()
        .with_context(|| format!("mesh: missing {field}"))
}

fn compose(req: &Value) -> Result<String> {
    let reads = req["reads"]
        .as_array()
        .filter(|r| !r.is_empty())
        .context("mesh: the kernel reads nothing")?;
    let reads = reads
        .iter()
        .map(|n| n.as_i64().context("mesh: invalid capture word"))
        .collect::<Result<Vec<_>>>()?;

    let result = pull::run("variant", req)?;
    let parts = &result[0];
    if parts.is_null() {
        bail!(
            "mesh: no pulling entry: {}",
            result[1].as_str().unwrap_or_default()
        );
    }
    let has_z = result[1]
        .as_array()
        .context("mesh: missing pulling metadata")?
        .iter()
        .any(|pair| pair[0] == "entry_z" && pair[1] == "main0_z");
    let wide = if parts[1] == true {
        text(req, "wide")?
    } else {
        ""
    };
    let pulled = [
        parts[0].as_str().context("mesh: missing pulling header")?,
        text(req, "fetch")?,
        wide,
        parts[2].as_str().context("mesh: missing pulling body")?,
    ]
    .concat();
    let outputs = geometry::output_words(&pulled)?;
    let capture = Capture::new(&reads, &outputs, has_z)?;
    let mut pulled = pulled.replace(" [[point_size]];", ";");
    let p = prims_for(out_bytes(&pulled)?)?;
    let vertex = vertex(&mut pulled, has_z)?;
    let (kernel, args) = kernel(text(req, "kernel")?)?;
    let mut out = combined_head(&pulled, &kernel)?;
    capture.emit(&mut out, p, &vertex, &args);
    Ok(out)
}

pub(crate) fn run(action: &str, req: &Value) -> Result<Value> {
    match action {
        "out_bytes" => Ok(out_bytes(text(req, "msl")?)?.into()),
        "prims_for" => Ok(prims_for(
            req["vbytes"]
                .as_i64()
                .context("mesh: missing vertex size")?,
        )?
        .into()),
        "params" => Ok(json!(params(text(req, "msl")?))),
        "guards" => Ok(json!(guards(text(req, "msl")?))),
        "compose" => Ok(Value::String(compose(req)?)),
        _ => bail!("Unknown mesh operation {action}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_output_limits() -> Result<()> {
        assert_eq!(
            out_bytes("struct main0_out { half3 h; float4 c [2]; ushort u; };")?,
            40
        );
        for p in [1, 2, 4, 8, 16, 32] {
            let limit = (MESH_BYTES / p - 4) / 3;
            assert_eq!(prims_for(limit)?, p as usize);
            if p > 1 {
                assert_eq!(prims_for(limit + 1)?, (p / 2) as usize);
            } else {
                assert!(prims_for(limit + 1).is_err());
            }
        }
        Ok(())
    }

    #[test]
    fn nested_identity_map_and_draw_wide_id() -> Result<()> {
        let src = "\nkernel void main0(uint3 gid [[thread_position_in_grid]])\n{\n    auto p = spvDescriptorSet0.trb_data[a[spvDescriptorSet0.trb_data[gid.x]]];\n    (*spvDescriptorSet0.geometry_vb_output)._m0[x] = mask;\n}";
        let (body, args) = kernel(src)?;
        assert!(body.contains("uint(a[uint(gid.x)])"));
        assert!(body.contains("dm_mask = as_type<uint>(mask)"));
        assert_eq!(args, "uint3(dm_p0 + dm_t, 0u, 0u)");
        Ok(())
    }
}
