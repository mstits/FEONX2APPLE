//! Metal 3 mesh fallback for per-vertex attributes on Apple7–9 GPUs.
//! Adapted from nxnative dm/gfx/tools/dmsh_pvm.py (MIT). Each thread
//! shades one corner, then each triangle publishes its three bit patterns.
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::{fmt::Write, ops::Range, sync::LazyLock};

const PRIMS: u64 = 32;
const MESH_BYTES: u64 = 32768;
const MESH_SCALARS: u64 = 124;
const TG_BUDGET: u64 = 16384;
const ENTRIES: [&str; 2] = ["main0", "main0_z"];

static OUTPUT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)\nstruct main0_out\n\{\n(.*?)\n\};").unwrap());
static FIELD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^\s*((float|int|uint|half|short|ushort)([234]?))\s+(\w+)",
        r"(?:\s*\[([0-9]+)\])?\s*((?:\[\[[^\]]+\]\]\s*)+)",
        r"(?:\[([0-9]+)\]\s*)?;\s*$",
    ))
    .unwrap()
});
static LOCATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[\[user\(locn([0-9]+)\)").unwrap());
static ENTRY: LazyLock<[Regex; 2]> = LazyLock::new(|| {
    ENTRIES
        .map(|name| Regex::new(&format!(r"\nvertex main0_out {name}\(([^\n]*)\)\n\{{\n")).unwrap())
});
static PARAM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(.+?) (\w+) \[\[(\w+)(?:\(([0-9]+)\))?\]\]$").unwrap());

struct Member<'a> {
    ty: &'a str,
    base: &'a str,
    width: u64,
    name: &'a str,
    attrs: &'a str,
    array: u64,
    loc: Option<i64>,
}

impl<'a> Member<'a> {
    fn parse(line: &'a str) -> Result<Self> {
        let cap = FIELD
            .captures(line)
            .with_context(|| format!("pvm: output member not understood: {}", line.trim()))?;
        let field = |i| cap.get(i).unwrap().as_str();
        let attrs = field(6).trim();
        // SPIRV-Cross emits clip_distance with the array size after its
        // attributes. Other arrays put it immediately after the name.
        let array = cap
            .get(5)
            .or_else(|| cap.get(7))
            .map(|m| m.as_str().parse())
            .transpose()?
            .unwrap_or(0);
        let loc = LOCATION.captures(attrs).map(|m| m[1].parse()).transpose()?;
        Ok(Self {
            ty: field(1),
            base: field(2),
            width: field(3).parse().unwrap_or(1),
            name: field(4),
            attrs,
            array,
            loc,
        })
    }

    fn layer(&self) -> bool {
        self.attrs.contains("[[render_target_array_index]]")
    }

    fn viewport(&self) -> bool {
        self.attrs.contains("[[viewport_array_index]]")
    }

    fn vertex(&self) -> bool {
        !self.layer() && !self.viewport() && !self.attrs.contains("[[point_size]]")
    }

    fn scalars(&self) -> u128 {
        u128::from(self.width) * u128::from(self.array.max(1))
    }

    fn bytes(&self) -> u64 {
        let size = match self.base {
            "half" | "short" | "ushort" => 2,
            _ => 4,
        };
        // Called only after all vertex outputs pass the 124-scalar check.
        self.scalars() as u64 * size
    }

    fn packed(&self, loc: i64) -> Option<String> {
        let index = u64::try_from(loc - self.loc?).ok()?;
        if index >= self.array.max(1) {
            return None;
        }
        let mut expr = format!("dm_o.{}", self.name);
        if self.array != 0 {
            write!(expr, "[{index}]").unwrap();
        }
        Some(pack(&expr, self.base, self.width))
    }
}

fn output(src: &str) -> Result<(Range<usize>, Vec<Member<'_>>)> {
    let m = OUTPUT.captures(src).context("pvm: no main0_out")?;
    let members = m
        .get(1)
        .unwrap()
        .as_str()
        .split('\n')
        .filter(|line| !line.trim().is_empty())
        .map(Member::parse)
        .collect::<Result<_>>()?;
    Ok((m.get(0).unwrap().range(), members))
}

// Preserve 32-bit values exactly through threadgroup memory. A narrow
// value is promoted first, and missing components read as (0, 0, 0, 1).
fn pack(expr: &str, base: &str, width: u64) -> String {
    let n = match width {
        2 => "2",
        3 => "3",
        4 => "4",
        _ => "",
    };
    let lanes = match base {
        "float" | "int" | "uint" => format!("as_type<uint{n}>({expr})"),
        "half" => format!("as_type<uint{n}>(float{n}({expr}))"),
        _ => format!("uint{n}({expr})"),
    };
    match width {
        4 => lanes,
        3 => format!("uint4({lanes}, 0x3f800000u)"),
        2 => format!("uint4({lanes}, 0u, 0x3f800000u)"),
        _ => format!("uint4({lanes}, 0u, 0u, 0x3f800000u)"),
    }
}

fn prims_for(vbytes: u64, pbytes: u64, nlocs: u64, extra: u64) -> Result<u64> {
    let staging = 16 * u128::from(nlocs) + 1 + 4 * u128::from(extra);
    let output = 3 * u128::from(vbytes) + u128::from(pbytes);
    let mut p = PRIMS;
    while p > 0 {
        if u128::from(p) * output <= u128::from(MESH_BYTES)
            && 3 * u128::from(p) * staging <= u128::from(TG_BUDGET)
        {
            return Ok(p);
        }
        p /= 2;
    }
    bail!("pvm: one triangle ({vbytes}B vert, {pbytes}B prim) exceeds Metal mesh limits")
}

fn locations(value: &Value) -> Result<Vec<i64>> {
    let mut locs = value
        .as_array()
        .context("Missing per-vertex locations")?
        .iter()
        .map(|n| n.as_i64().context("Invalid per-vertex location"))
        .collect::<Result<Vec<_>>>()?;
    locs.sort_unstable();
    locs.dedup();
    Ok(locs)
}

fn select(msl: &str, mut game: Vec<i64>, pair: Vec<i64>) -> Result<Vec<i64>> {
    if game.is_empty() {
        return Ok(game);
    }
    let (_, members) = output(msl)?;
    let vertex: u128 = members
        .iter()
        .filter(|m| m.vertex())
        .map(Member::scalars)
        .sum();
    let extra = members.iter().filter(|m| m.layer() || m.viewport()).count();
    let budget = (u128::from(MESH_SCALARS).saturating_sub(vertex + extra as u128) / 12) as usize;
    if budget == 0 {
        return Ok(Vec::new());
    }
    if game.len() <= budget {
        return Ok(game);
    }
    if !pair.is_empty() && pair.len() <= budget {
        return Ok(pair);
    }
    // Prefer written scalar/vector locations over unwritten attributes.
    // Arrays are expanded only when generating the actual staging stores.
    let mut written: Vec<_> = members
        .iter()
        .filter(|m| m.array == 0)
        .filter_map(|m| m.loc)
        .filter(|loc| game.binary_search(loc).is_ok())
        .collect();
    written.sort_unstable();
    written.dedup();
    if !written.is_empty() {
        game = written;
    }
    game.truncate(budget);
    Ok(game)
}

fn params(text: &str) -> Vec<&str> {
    let mut depth = 0;
    let mut fields: Vec<_> = text
        .split(|ch| {
            match ch {
                '<' | '(' | '[' => depth += 1,
                '>' | ')' | ']' => depth -= 1,
                _ => (),
            }
            depth == 0 && ch == ','
        })
        .map(str::trim)
        .collect();
    if fields.last() == Some(&"") {
        fields.pop();
    }
    fields
}

struct Entry {
    name: &'static str,
    arguments: String,
    resources: Vec<String>,
}

/// Make the vertex body callable by each mesh thread. Buffer, texture and
/// sampler parameters stay on the mesh entry, shared by both depth modes.
fn entries(src: &mut String, want: [bool; 2], slot: u64) -> Result<Vec<Entry>> {
    let mut entries = Vec::<Entry>::new();
    for (i, name) in ENTRIES.into_iter().enumerate() {
        if !want[i] {
            continue;
        }
        let Some(entry) = ENTRY[i].captures(src) else {
            ensure!(i != 0, "main0 signature not recognized");
            continue;
        };
        let mut args = Vec::new();
        let mut resources = Vec::new();
        let mut decls = Vec::new();
        for param in params(&entry[1]) {
            let cap = PARAM
                .captures(param)
                .with_context(|| format!("vertex parameter not recognized: {param}"))?;
            decls.push(format!("{} {}", &cap[1], &cap[2]));
            args.push(match &cap[3] {
                "vertex_id" => "dm_vid",
                "instance_id" => "dm_iid",
                "base_instance" => "dm_bi",
                "base_vertex" => "dm_bv",
                attr @ ("buffer" | "texture" | "sampler") => {
                    if attr == "buffer" {
                        let number = cap.get(4).context("Missing buffer index")?.as_str();
                        ensure!(number.parse::<u64>() != Ok(slot), "buffer {slot} is taken");
                    }
                    resources.push(param.to_owned());
                    cap.get(2).unwrap().as_str()
                }
                _ => bail!("unsupported vertex parameter: {param}"),
            });
        }
        if let Some(prior) = entries.last() {
            ensure!(
                prior.resources == resources,
                "main0 and main0_z differ in resource parameters"
            );
        }
        let header = format!(
            "\nstatic inline main0_out dm_vs_{name}({})\n{{\n",
            decls.join(", ")
        );
        let arguments = args.join(", ");
        src.replace_range(entry.get(0).unwrap().range(), &header);
        entries.push(Entry {
            name,
            arguments,
            resources,
        });
    }
    ensure!(!entries.is_empty(), "no vertex entries");
    Ok(entries)
}

struct Mesh {
    structs: String,
    copies: String,
    staging: String,
    stores: String,
    initializers: String,
    prims: u64,
}

impl Mesh {
    fn plan(members: &[Member<'_>], locs: &[i64], base: u64) -> Result<Self> {
        let layer = members.iter().find(|m| m.layer());
        let viewport = members.iter().find(|m| m.viewport());
        let extra = u64::from(layer.is_some()) + u64::from(viewport.is_some());
        let vertices = members.iter().filter(|m| m.vertex());
        let n = locs.len() as u64;
        let scalars =
            vertices.clone().map(Member::scalars).sum::<u128>() + u128::from(12 * n + extra);
        ensure!(
            scalars <= u128::from(MESH_SCALARS),
            "mesh scalar count {scalars} exceeds Metal limit {MESH_SCALARS}"
        );
        let vbytes = vertices.map(Member::bytes).sum();
        let prims = prims_for(vbytes, 4 + 4 * extra + 48 * n, n, extra)?;
        let threads = 3 * prims;

        let mut plain = Vec::new();
        let mut vout = Vec::new();
        let mut copies = Vec::new();
        for m in members {
            let (ty, name, attrs, size) = (m.ty, m.name, m.attrs, m.array);
            let bound = if size > 0 {
                format!("[{size}]")
            } else {
                String::new()
            };
            plain.push(format!("    {ty} {name}{bound};"));
            if !m.vertex() {
                continue;
            }
            if size > 0 {
                vout.push(format!("    {ty} {name} {attrs} {bound};"));
                copies.push(format!("        for (uint dm_k = 0u; dm_k < {size}u; dm_k++) dm_vo.{name}[dm_k] = dm_o.{name}[dm_k];"));
            } else {
                vout.push(format!("    {ty} {name} {attrs};"));
                copies.push(format!("        dm_vo.{name} = dm_o.{name};"));
            }
        }

        let mut primitive = vec!["    bool dm_culled [[primitive_culled]];".to_owned()];
        let mut initializers = vec!["dm_c0".to_owned()];
        let mut staging = Vec::new();
        let mut stores = Vec::new();
        for &loc in locs {
            staging.push(format!("    threadgroup uint4 dm_s{loc}[{threads}];"));
            let value = members
                .iter()
                .rev()
                .find_map(|m| m.packed(loc))
                .unwrap_or_else(|| "uint4(0u, 0u, 0u, 0x3f800000u)".to_owned());
            stores.push(format!("        dm_s{loc}[dm_t] = {value};"));
        }
        for (member, field, attr) in [
            (layer, "layer", "render_target_array_index"),
            (viewport, "vp", "viewport_array_index"),
        ] {
            if let Some(m) = member {
                primitive.push(format!("    uint dm_{field} [[{attr}]];"));
                initializers.push(format!("dm_s{field}[dm_b]"));
                staging.push(format!("    threadgroup uint dm_s{field}[{threads}];"));
                stores.push(format!(
                    "        dm_s{field}[dm_t] = uint(dm_o.{});",
                    m.name
                ));
            }
        }
        for &loc in locs {
            for (corner, offset) in ["", " + 1u", " + 2u"].iter().enumerate() {
                let user = base
                    .checked_add(3 * loc as u64 + corner as u64)
                    .context("Invalid per-vertex attribute base")?;
                primitive.push(format!(
                    "    float4 dm_pv{loc}_{corner} [[user(locn{user})]];"
                ));
                initializers.push(format!("as_type<float4>(dm_s{loc}[dm_b{offset}])"));
            }
        }

        // main0_out is now a plain return value. Only dm_pv_vout and
        // dm_pv_prim carry rasterizer attributes.
        let structs = format!(
            r#"
struct main0_out
{{
{}
}};
struct dm_pv_vout
{{
{}
}};
struct dm_pv_prim
{{
{}
}};
struct dm_pv_draw
{{
    device const uchar* ib;
    device const uint* ind;
    uint itype;
    uint prim;
    uint first;
    uint count;
    int base_vertex;
    uint base_instance;
    uint restart;
    uint ri;
}};"#,
            plain.join("\n"),
            vout.join("\n"),
            primitive.join("\n")
        );
        Ok(Self {
            structs,
            copies: copies.join("\n"),
            staging: staging.join("\n"),
            stores: stores.join("\n"),
            initializers: initializers.join(", "),
            prims,
        })
    }

    fn emit(&self, dest: &mut String, entry: &Entry, slot: u64) -> Result<()> {
        let Entry {
            name,
            arguments,
            resources,
        } = entry;
        let mesh = if *name == "main0" {
            "dm_pvm"
        } else {
            "dm_pvm_z"
        };
        let resources = if resources.is_empty() {
            String::new()
        } else {
            format!(", {}", resources.join(", "))
        };
        let Self {
            copies,
            staging,
            stores,
            initializers,
            prims,
            ..
        } = self;
        let threads = 3 * prims;
        // Each lane works out its corner for a list, strip, fan or quad.
        // Restart indices mark the triangle culled. Every lane reaches the
        // barrier, including inactive lanes in the final partial group.
        writeln!(
            dest,
            r#"
[[mesh]] void {mesh}(metal::mesh<dm_pv_vout, dm_pv_prim, {threads}, {prims}, metal::topology::triangle> dm_m{resources},
    constant dm_pv_draw& dm_d [[buffer({slot})]],
    uint dm_t [[thread_index_in_threadgroup]], uint3 dm_tg [[threadgroup_position_in_grid]])
{{
{staging}
    threadgroup uchar dm_cut[{threads}];
    uint dm_cnt = dm_d.ind ? dm_d.ind[0] : dm_d.count;
    uint dm_first = dm_d.ind ? dm_d.ind[2] : dm_d.first;
    int dm_bv_i = dm_d.ind ? (dm_d.itype != 0u ? int(dm_d.ind[3]) : 0) : dm_d.base_vertex;
    uint dm_bi = dm_d.ind ? (dm_d.itype != 0u ? dm_d.ind[4] : dm_d.ind[3]) : dm_d.base_instance;
    uint dm_nprims = dm_d.prim == 4u ? dm_cnt / 3u
                   : (dm_d.prim == 5u || dm_d.prim == 6u) ? (dm_cnt >= 2u ? dm_cnt - 2u : 0u)
                   : (dm_cnt / 4u) * 2u;
    uint dm_p0 = dm_tg.x * {prims}u;
    uint dm_np = dm_p0 < dm_nprims ? min({prims}u, dm_nprims - dm_p0) : 0u;
    if (dm_t < dm_np * 3u)
    {{
        uint dm_tri = dm_p0 + dm_t / 3u;
        uint dm_c = dm_t - (dm_t / 3u) * 3u;
        uint dm_pos = dm_d.prim == 4u ? (dm_tri * 3u + dm_c)
                    : dm_d.prim == 5u ? ((dm_tri & 1u) != 0u ? (dm_tri + (dm_c == 0u ? 1u : dm_c == 1u ? 0u : 2u)) : (dm_tri + dm_c))
                    : dm_d.prim == 6u ? (dm_c == 0u ? 0u : dm_tri + dm_c)
                    : ((dm_tri >> 1u) * 4u + (dm_c == 0u ? 0u : (dm_tri & 1u) + dm_c));
        uint dm_i = dm_first + dm_pos;
        uint dm_raw = dm_d.itype == 0u ? dm_i
                    : dm_d.itype == 1u ? uint(dm_d.ib[dm_i])
                    : dm_d.itype == 2u ? uint(((device const ushort*)dm_d.ib)[dm_i])
                    : ((device const uint*)dm_d.ib)[dm_i];
        bool dm_r = dm_d.itype != 0u && dm_d.restart != 0u && dm_raw == dm_d.ri;
        dm_cut[dm_t] = uchar(dm_r);
        uint dm_vid = dm_r ? 0u : (dm_raw + uint(dm_bv_i));
        uint dm_bv = dm_d.itype != 0u ? uint(dm_bv_i) : dm_first;
        uint dm_iid = dm_bi + dm_tg.y;
        (void)dm_vid; (void)dm_bv; (void)dm_iid;
        main0_out dm_o = dm_r ? main0_out{{}} : dm_vs_{name}({arguments});
        dm_pv_vout dm_vo{{}};
{copies}
        dm_m.set_vertex(dm_t, dm_vo);
{stores}
    }}
    if (dm_t == 0u) dm_m.set_primitive_count(dm_np);
    threadgroup_barrier(mem_flags::mem_threadgroup);
    if (dm_t < dm_np)
    {{
        uint dm_b = dm_t * 3u;
        bool dm_c0 = (dm_cut[dm_b] | dm_cut[dm_b + 1u] | dm_cut[dm_b + 2u]) != 0u;
        dm_m.set_index(dm_b, dm_b);
        dm_m.set_index(dm_b + 1u, dm_b + 1u);
        dm_m.set_index(dm_b + 2u, dm_b + 2u);
        dm_m.set_primitive(dm_t, dm_pv_prim{{{initializers}}});
    }}
}}"#
        )?;
        Ok(())
    }
}

struct Vertex {
    src: String,
    entries: [bool; 2],
    wide: Option<bool>,
}

// Pulling already runs in this library. Reuse both its entry filter and
// its decision to include wide-line helpers, without a Python round trip.
fn vertex(req: &Value) -> Result<Vertex> {
    let mut result = crate::pull::run("variant", req)?;
    if result[0].is_null() {
        let reason = result[1].as_str().context("Invalid pulling result")?;
        ensure!(reason == "no stage input", "no pulling entry: {reason}");
        let filtered = crate::pull::run("drop_entries", &json!({"msl":req["msl"],"keep":ENTRIES}))?;
        let Value::String(src) = filtered else {
            bail!("Invalid vertex entry filter result")
        };
        let entries = [ENTRY[0].is_match(&src), ENTRY[1].is_match(&src)];
        ensure!(entries.contains(&true), "no main0 entry");
        return Ok(Vertex {
            src,
            entries,
            wide: None,
        });
    }
    let Value::String(mut src) = result[0][0].take() else {
        bail!("Missing pulling prefix")
    };
    let wide = result[0][1].as_bool().context("Missing wide-line flag")?;
    src.push_str(result[0][2].as_str().context("Missing pulling body")?);
    let has_z = result[1]
        .as_array()
        .context("Missing pulling metadata")?
        .iter()
        .any(|pair| pair[0] == "entry_z" && pair[1] == "main0_z");
    Ok(Vertex {
        src,
        entries: [true, has_z],
        wide: Some(wide),
    })
}

fn variant(req: &Value, locs: Vec<i64>, slot: u64, base: u64) -> Result<Value> {
    ensure!(!locs.is_empty(), "no per-vertex locations");
    ensure!(
        locs.iter().all(|l| (0..32).contains(l)),
        "per-vertex location out of 0..31 range"
    );
    let Vertex {
        mut src,
        entries: want,
        wide,
    } = vertex(req)?;
    ensure!(
        !src.contains(&format!("[[buffer({slot})]]")),
        "buffer {slot} is taken"
    );
    let (span, members) = output(&src)?;
    let mesh = Mesh::plan(&members, &locs, base)?;
    if let Some(cut) = src.find("\nstatic inline main0_in dm_wl_in(") {
        src.truncate(cut + 1);
    }
    ensure!(span.end <= src.len(), "pvm: no main0_out");
    src.replace_range(span, &mesh.structs);
    let entries = entries(&mut src, want, slot)?;
    src.push('\n');
    for entry in &entries {
        mesh.emit(&mut src, entry, slot)?;
    }

    // Keep the shared decoder out of JSON, as in the pulling pass. The
    // ordered pairs preserve the pinned reflection order in worker output.
    let prefix = if wide.is_some() {
        let anchor = "using namespace metal;\n\n";
        let at = src
            .find(anchor)
            .context("Missing vertex pulling insertion point")?
            + anchor.len();
        let after = src.split_off(at);
        std::mem::replace(&mut src, after)
    } else {
        String::new()
    };
    let has_z = entries.iter().any(|e| e.name == "main0_z");
    let info = json!([
        ["entry", "dm_pvm"],
        ["entry_z", has_z.then_some("dm_pvm_z")],
        ["prims", mesh.prims],
        ["locs", locs],
        ["pull", wide.is_some()],
        ["slot", slot],
    ]);
    let parts = Value::Array(vec![Value::String(prefix), json!(wide), Value::String(src)]);
    Ok(Value::Array(vec![parts, info]))
}

pub(crate) fn run(action: &str, req: &Value) -> Result<Value> {
    let text = |key: &str| {
        req[key]
            .as_str()
            .with_context(|| format!("Missing PVM {key}"))
    };
    let number = |key: &str| {
        req[key]
            .as_u64()
            .with_context(|| format!("Invalid PVM {key}"))
    };
    match action {
        "limits" => Ok(json!([PRIMS, MESH_BYTES, MESH_SCALARS, TG_BUDGET])),
        "params" => Ok(json!(params(text("source")?))),
        "pack" => Ok(json!(pack(text("expr")?, text("base")?, number("width")?))),
        "prims" => Ok(json!(prims_for(
            number("vertex")?,
            number("primitive")?,
            number("count")?,
            number("extra")?
        )?)),
        "select" => Ok(json!(select(
            text("msl")?,
            locations(&req["game"])?,
            locations(&req["pair"])?
        )?)),
        "variant" => {
            let locs = locations(&req["locs"])?;
            let slot = number("slot")?;
            let base = number("base")?;
            match variant(req, locs, slot, base) {
                Ok(out) => Ok(out),
                Err(reason) => Ok(json!([null, reason.to_string()])),
            }
        }
        _ => bail!("Unknown per-vertex mesh operation {action}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_budgets_limit_triangle_count() -> Result<()> {
        assert_eq!(prims_for(340, 4, 1, 0)?, 32);
        assert_eq!(prims_for(341, 4, 1, 0)?, 16);
        assert_eq!(prims_for(16, 4, 10, 2)?, 32);
        assert_eq!(prims_for(16, 4, 11, 0)?, 16);
        assert_eq!(prims_for(10922, 2, 1, 1)?, 1);
        assert!(prims_for(10922, 3, 1, 1).is_err());
        assert!(prims_for(u64::MAX, 2, 1, 0).is_err());
        Ok(())
    }

    #[test]
    fn location_priority_and_scalar_budget() -> Result<()> {
        // 92 scalars in use, room for two per-vertex locations.
        let src = concat!(
            "\nstruct main0_out\n{\n",
            "    float4 pos [[position]];\n",
            "    float4 arr[21] [[user(locn0)]];\n",
            "    float3 color [[user(locn28)]];\n",
            "    uint layer [[render_target_array_index]];\n};\n",
        );
        let choose = |game: &[i64], pair: &[i64]| {
            run("select", &json!({"msl":src, "game":game, "pair":pair}))
        };
        assert_eq!(choose(&[4, 1, 4], &[2])?, json!([1, 4]));
        assert_eq!(choose(&[4, 1, 28], &[2])?, json!([2]));
        assert_eq!(choose(&[4, 1, 28], &[])?, json!([28]));
        assert_eq!(choose(&[4, 1, 3], &[])?, json!([1, 3]));
        assert!(select("", vec![], vec![])?.is_empty());
        assert!(select("", vec![2], vec![]).is_err());
        Ok(())
    }

    #[test]
    fn packed_array_preserves_lane_bits_and_missing_components() -> Result<()> {
        let item = Member::parse("    half2 h [[user(locn3)]] [2];")?;
        assert_eq!(
            item.packed(4).as_deref(),
            Some("uint4(as_type<uint2>(float2(dm_o.h[1])), 0u, 0x3f800000u)")
        );
        assert!(item.packed(5).is_none());
        assert_eq!(pack("c", "uint", 4), "as_type<uint4>(c)");
        assert_eq!(pack("c", "short", 3), "uint4(uint3(c), 0x3f800000u)");
        Ok(())
    }

    #[test]
    fn draw_slot_and_per_vertex_base_come_from_the_host() -> Result<()> {
        let src = concat!(
            "using namespace metal;\nstruct main0_out\n{\n",
            "    float4 p [[position]];\n};\n",
            "vertex main0_out main0(constant float& x [[buffer(7)]], uint v [[vertex_id]])\n",
            "{\n    return {};\n}\n",
        );
        let mut req = json!({"msl":src, "locs":[2], "slot":7, "base":100});
        assert_eq!(run("variant", &req)?, json!([null, "buffer 7 is taken"]));
        req["slot"] = json!(6);
        let result = run("variant", &req)?;
        let text = result[0][2].as_str().unwrap();
        assert!(text.contains("dm_d [[buffer(6)]]"));
        assert!(text.contains("dm_pv2_2 [[user(locn108)]]"));
        assert!(text.contains("dm_vs_main0(x, dm_vid)"));
        assert!(text.contains("dm_s2[dm_t] = uint4(0u, 0u, 0u, 0x3f800000u);"));
        Ok(())
    }
}
