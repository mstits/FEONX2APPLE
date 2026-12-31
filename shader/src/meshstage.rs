//! Lower a translated kernel into Metal object and mesh entry points. The
//! translator and stage emitter share one byte layout. Only the primitive
//! indices are addressed in bytes in the generated code.
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::{collections::BTreeMap, fmt::Write, sync::LazyLock};

const BLOCK: usize = 32;
const INPUT: usize = 16;
const FENCE: &str =
    "    atomic_thread_fence(mem_flags::mem_device, memory_order_seq_cst, thread_scope_device);\n";
const DEVICE_BARRIER: &str = "mem_flags::mem_device | mem_flags::mem_threadgroup";
const STAGE_INPUT: &str = "struct dm_in_t { const device uint* p; uint w0; uint operator[](int k) const { return k ? p[k] : w0; } uint operator[](uint k) const { return k ? p[k] : w0; } };\n";

macro_rules! pattern {
    ($expr:literal) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($expr).unwrap());
        &*RE
    }};
}

fn number(values: &Value, key: &str) -> Result<usize> {
    let n = values[key]
        .as_u64()
        .with_context(|| format!("Missing mesh field {key}"))?;
    Ok(u32::try_from(n)? as usize)
}

fn optional(values: &Value, key: &str, default: usize) -> Result<usize> {
    if values.get(key).is_some() {
        number(values, key)
    } else {
        Ok(default)
    }
}

fn rows<'a>(data: &'a Value, key: &str) -> Result<&'a [Value]> {
    Ok(data[key]
        .as_array()
        .with_context(|| format!("Missing mesh {key} components"))?)
}

fn blocks(count: usize) -> usize {
    count.max(1).div_ceil(BLOCK)
}

pub(crate) fn layout(info: &Value, limit: usize) -> Result<([usize; 4], usize)> {
    let payload = number(info, "payload")?;
    if info["kind"] == "ts" {
        return Ok((
            [0, INPUT, INPUT, INPUT + payload],
            INPUT + payload.next_multiple_of(4),
        ));
    }
    ensure!(info["kind"] == "ms", "Invalid task or mesh stage");
    // A spilled task payload lives outside stage memory. Vertex blocks come
    // first, then the primitive blocks, non-skew scratch and index bytes.
    let out = if info["task"] == true && payload > limit {
        INPUT
    } else {
        INPUT + payload.next_multiple_of(16)
    };
    let vb = blocks(number(info, "max_v")?);
    let pb = blocks(number(info, "max_p")?);
    let vertex = rows(info, "vertex")?.len();
    let primitive = rows(info, "primitive")?.len() + optional(info, "primitive_system", 0)?;
    let verts = optional(info, "verts", 3)?;
    ensure!(
        vertex <= 133 && primitive <= 140 && verts <= 255,
        "Invalid mesh component count"
    );
    let header = out
        + (vb * vertex + pb * primitive).max(1) * BLOCK * 4
        + optional(info, "shared", 0)?.next_multiple_of(4);
    // The last block can write all 32 lanes, including when count wraps.
    Ok(([0, INPUT, out, header], header + 4 + verts * pb * BLOCK))
}

fn device(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    for (n, line) in src.split('\n').enumerate() {
        if n > 0 {
            out.push('\n');
        }
        if line.contains("operator [] (size_t pos)") {
            out.push_str(line);
            continue;
        }
        let line = pattern!(r"\bthreadgroup(\s)").replace_all(line, "device$1");
        let mut prev = 0;
        for token in pattern!(r"mem_flags::mem_threadgroup\b").find_iter(&line) {
            if line[..token.start()].ends_with("mem_device | ") {
                continue;
            }
            out.push_str(&line[prev..token.start()]);
            out.push_str(DEVICE_BARRIER);
            prev = token.end();
        }
        out.push_str(&line[prev..]);
    }
    out
}

fn params(text: &str) -> Vec<&str> {
    let (mut start, mut depth) = (0, 0);
    let mut parts = Vec::new();
    for (i, b) in text.bytes().enumerate() {
        match b {
            b',' if depth == 0 => {
                parts.push(text[start..i].trim());
                start = i + 1;
            }
            b'(' | b'[' | b'<' => depth += 1,
            b')' | b']' | b'>' => depth -= 1,
            _ => (),
        }
    }
    if !text[start..].trim().is_empty() {
        parts.push(text[start..].trim());
    }
    parts
}

struct Kernel<'a> {
    prefix: &'a str,
    rest: &'a str,
    locals: &'a str,
    words: usize,
    mem: &'a str,
    params: Vec<&'a str>,
    names: Vec<&'a str>,
    input: Option<&'a str>,
}

fn kernel<'a>(msl: &'a str, kind: &str, spill_input: Option<usize>) -> Result<Kernel<'a>> {
    // The translator can place declarations before the stage memory. Stop
    // at the first threadgroup variable even if a later one looks suitable.
    for head in pattern!(r"kernel\s+void\s+main0\s*\(((?:[^()]|\([^()]*\))*)\)\s*\{[ \t]*\n")
        .captures_iter(msl)
    {
        let top = &msl[head.get(0).unwrap().end()..];
        let mut rest = top;
        while !pattern!(r"^[ \t]*threadgroup\b").is_match(rest) {
            let Some(decl) = pattern!(r"^[ \t]+[^\n{}]*;[ \t]*\n").find(rest) else {
                break;
            };
            rest = &rest[decl.end()..];
        }
        let array = pattern!(r"^[ \t]*threadgroup\s+spvUnsafeArray<uint,\s*(\d+)>\s+(\w+);\n");
        let Some(stage) = array.captures(rest) else {
            continue;
        };
        let locals = top[..top.len() - rest.len()].trim();
        rest = &rest[stage.get(0).unwrap().end()..];
        let params = params(head.get(1).unwrap().as_str());
        let mut names = Vec::new();
        for p in &params {
            let name = pattern!(r"(\w+)\s*(?:\[\[.*\]\])?$")
                .captures(p)
                .with_context(|| format!("no name in the kernel parameter {p}"))?;
            names.push(name.get(1).unwrap().as_str());
        }
        let mut input = None;
        if let Some(expected) = spill_input
            && let Some(row) = array.captures(rest)
        {
            ensure!(
                row[1].parse::<usize>()? == expected,
                "ms: dm_stage_in has {} words, expected {expected}",
                &row[1]
            );
            let name = row.get(2).unwrap().as_str();
            rest = &rest[row.get(0).unwrap().end()..];
            for (start, _) in rest.match_indices(name) {
                let previous = rest[..start].chars().next_back();
                let after = rest[start + name.len()..].trim_start();
                ensure!(
                    previous.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.')
                        || !after.starts_with([',', ')']),
                    "ms: dm_stage_in is passed to a helper function"
                );
            }
            input = Some(name);
        }
        return Ok(Kernel {
            prefix: &msl[..head.get(0).unwrap().start()],
            mem: stage.get(2).unwrap().as_str(),
            words: stage[1].parse::<u32>()? as usize,
            locals,
            rest,
            params,
            names,
            input,
        });
    }
    bail!("{kind}: no kernel main0 starting with its stage memory")
}

struct Wrapper {
    source: String,
    call: String,
    sig: String,
    lid: String,
    tg: String,
}

fn wrapper(k: &Kernel<'_>, spill: bool, payload: bool, task: bool, abi: &Value) -> Result<Wrapper> {
    let mut outer = k.params.iter().map(|p| p.to_string()).collect::<Vec<_>>();
    let mut inner = Vec::new();
    let mut names = k.names.clone();
    let mut own = BTreeMap::new();
    for p in &k.params {
        inner.push(pattern!(r"\s*\[\[.*\]\]$").replace(p, "").into_owned());
        if let Some(m) = pattern!(r"^(uint3?)\s+(\w+)\s*\[\[(thread_position_in_threadgroup|threadgroup_position_in_grid)\]\]$").captures(p) {
            let suffix = if &m[1]=="uint3" { ".x" } else { "" };
            own.insert(m.get(3).unwrap().as_str(),format!("{}{suffix}", &m[2]));
        }
    }
    let mut attr = |name: &str, fallback: &str| {
        own.remove(name).unwrap_or_else(|| {
            outer.push(format!("uint {fallback} [[{name}]]"));
            fallback.to_owned()
        })
    };
    let lid = attr("thread_position_in_threadgroup", "dm_lid");
    let tg = attr("threadgroup_position_in_grid", "dm_tg");
    if payload && (task || k.input.is_some()) {
        let mode = if task { "device" } else { "const device" };
        outer.push(format!(
            "{mode} uint* dm_spill [[buffer({})]]",
            number(abi, "MESH_SPILL_SLOT")?
        ));
    }
    inner.push(format!(
        "threadgroup spvUnsafeArray<uint, {}>& {}",
        k.words, k.mem
    ));
    names.push(k.mem);
    let mut source = k.prefix.to_owned();
    if let Some(input) = k.input {
        source.push_str(STAGE_INPUT);
        inner.push(format!("dm_in_t {input}"));
        names.push("dm_in");
    }
    writeln!(
        source,
        "static inline __attribute__((always_inline)) void dm_stage_body({})\n{{",
        inner.join(", ")
    )?;
    if !k.locals.is_empty() {
        writeln!(source, "    {}", k.locals)?;
    }
    source.push_str(k.rest);
    if spill {
        source = device(&source);
    }
    let call = format!("dm_stage_body({});", names.join(", "));
    Ok(Wrapper {
        source,
        call,
        sig: outer.join(", "),
        lid,
        tg,
    })
}

// For one SIMD group per mesh workgroup, lane zero claims a tagged scratch
// slice. Publish its release only after the other lanes' final reads.
fn scratch(abi: &Value, k: &Kernel<'_>, lid: &str) -> Result<(String, String)> {
    let h = "(device atomic_uint*)dm_scr";
    let mask = number(abi, "MESH_SCRATCH_MASK")?;
    let tag = number(abi, "MESH_SCRATCH_TAG")?;
    let done = number(abi, "MESH_SCRATCH_DONE")?;
    let tries = number(abi, "MESH_SCRATCH_TRIES")?;
    let ticket = number(abi, "MESH_SCRATCH_TICKET")?;
    let flags = number(abi, "MESH_SCRATCH_FLAGS")? / 4;
    let over = number(abi, "MESH_SCRATCH_OVER")?;
    let head = number(abi, "MESH_SCRATCH_HEAD")?;
    let stride = number(abi, "MESH_SCRATCH_STRIDE")?;
    let (words, mem) = (k.words, k.mem);
    let start = format!(
        r#"    uint dm_t = ~0u;
    if ({lid} == 0u)
    {{
        uint dm_m = atomic_load_explicit({h} + {mask}, memory_order_relaxed), dm_tag = atomic_load_explicit({h} + {tag}, memory_order_relaxed);
        uint dm_done = atomic_load_explicit({h} + {done}, memory_order_relaxed);
        for (uint dm_k = 0u; dm_k < {tries}u; dm_k++)
        {{
            uint dm_s = atomic_fetch_add_explicit({h} + {ticket}, 1u, memory_order_relaxed) & dm_m;
            device atomic_uint* dm_f = {h} + {flags}u + dm_s;
            uint dm_v = atomic_load_explicit(dm_f, memory_order_relaxed);
            if ((dm_v == 0u || int(dm_done - dm_v) >= 0) && atomic_compare_exchange_weak_explicit(dm_f, &dm_v, dm_tag, memory_order_relaxed, memory_order_relaxed)) {{ dm_t = dm_s; break; }}
        }}
        if (dm_t == ~0u) atomic_fetch_add_explicit({h} + {over}, 1u, memory_order_relaxed);
    }}
    dm_t = simd_broadcast_first(dm_t);
    if (dm_t == ~0u)
    {{
        if ({lid} == 0u) dm_out.set_primitive_count(0u);
        return;
    }}
{FENCE}    device spvUnsafeArray<uint, {words}>& {mem} = *(device spvUnsafeArray<uint, {words}>*)(dm_scr + {head}ul + ulong(dm_t) * {stride}ul);
"#
    );
    let release = format!(
        "    threadgroup_barrier({DEVICE_BARRIER});\n{FENCE}    if ({lid} == 0u) atomic_store_explicit({h} + {flags}u + dm_t, 0u, memory_order_relaxed);\n"
    );
    Ok((start, release))
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Slot {
    Position,
    Point,
    User(usize),
}
type Components = [Option<usize>; 4];

fn members(data: &[Value], base: usize) -> Result<Vec<(Slot, Components)>> {
    let mut fields: Vec<(Slot, Components)> = Vec::new();
    for (index, pair) in data.iter().enumerate() {
        let slot = match &pair[0] {
            Value::Null => Slot::Position,
            n if n == "psiz" => Slot::Point,
            n => Slot::User(n.as_u64().context("Invalid mesh output location")? as usize),
        };
        let component = pair[1]
            .as_u64()
            .filter(|&v| v < 4)
            .context("Invalid mesh component")? as usize;
        let at = fields
            .iter()
            .position(|&(s, _)| s == slot)
            .unwrap_or_else(|| {
                fields.push((slot, [None; 4]));
                fields.len() - 1
            });
        fields[at].1[component].get_or_insert(index + base);
    }
    Ok(fields)
}

fn value(mem: &str, words: &Components, width: usize) -> String {
    let parts = words[..width]
        .iter()
        .enumerate()
        .map(|(k, word)| match word {
            Some(w) => format!("as_type<float>({mem}[b + {}u])", w * BLOCK),
            None if k == 3 => "1.0".into(),
            None => "0.0".into(),
        })
        .collect::<Vec<_>>()
        .join(", ");
    if width == 1 {
        parts
    } else {
        format!("float{width}({parts})")
    }
}

struct Outputs<'a> {
    mem: &'a str,
    reads: Option<BTreeMap<usize, u64>>,
    head: String,
    vertex: String,
    primitive: String,
}

impl Outputs<'_> {
    fn user(&mut self, slot: usize, c: &Components, pad: bool, primitive: bool) -> Result<()> {
        // Metal links missing xyz lanes as zero. Explicitly supply the
        // default 1 when a fragment stage may read an unwritten w lane.
        let mask = self
            .reads
            .as_ref()
            .map_or(15, |r| *r.get(&slot).unwrap_or(&0));
        let width = if mask & 8 != 0 {
            4
        } else {
            1 + c.iter().rposition(Option::is_some).unwrap_or(0)
        };
        let (target, member, dst) = if primitive {
            ("p", "p", &mut self.primitive)
        } else {
            ("v", if pad { "dm_pad" } else { "a" }, &mut self.vertex)
        };
        let ty = if width == 1 {
            "float".into()
        } else {
            format!("float{width}")
        };
        writeln!(self.head, "    {ty} {member}{slot} [[user(locn{slot})]];")?;
        writeln!(
            dst,
            "            {target}.{member}{slot} = {};",
            value(self.mem, c, width)
        )?;
        Ok(())
    }
}

fn outputs<'a>(mem: &'a str, info: &Value, reads: &Value, prim: &mut bool) -> Result<Outputs<'a>> {
    let vm = members(rows(info, "vertex")?, 0)?;
    let pm = members(
        rows(info, "primitive")?,
        optional(info, "primitive_system", 0)?,
    )?;
    let pb: Vec<_> = info["primitive_builtins"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(k, b)| (b == 8).then_some(k))
        .collect();
    *prim = !pm.is_empty() || !pb.is_empty();
    let mut out = Outputs {
        mem,
        reads: serde_json::from_value(reads.clone())?,
        head: "struct dm_vertex_t {\n    float4 position [[position, invariant]];\n".into(),
        vertex: String::new(),
        primitive: String::new(),
    };
    if vm.iter().any(|(s, _)| *s == Slot::Point) {
        out.head.push_str("    float point_size [[point_size]];\n");
    }
    let mut position = false;
    for &(slot, c) in &vm {
        match slot {
            Slot::Position => {
                writeln!(
                    out.vertex,
                    "            v.position = {};",
                    value(mem, &c, 4)
                )?;
                position = true;
            }
            Slot::Point => writeln!(
                out.vertex,
                "            v.point_size = {};",
                value(mem, &c, 1)
            )?,
            Slot::User(n) => out.user(n, &c, false, false)?,
        }
    }
    ensure!(position, "ms: its SPH enables no position component");
    if let Some(reads) = &out.reads {
        let missing: Vec<_> = reads
            .keys()
            .copied()
            .filter(|n| !vm.iter().chain(&pm).any(|(s, _)| *s == Slot::User(*n)))
            .collect();
        for n in missing {
            out.user(n, &[None; 4], true, false)?;
        }
    }
    out.head.push_str("};\n");
    if *prim {
        out.head.push_str("struct dm_prim_t {\n");
        for k in pb {
            out.head.push_str("    uint dm_pid [[primitive_id]];\n");
            writeln!(
                out.primitive,
                "            p.dm_pid = {mem}[b + {}u];",
                k * BLOCK
            )?;
        }
        for (slot, c) in pm {
            let Slot::User(n) = slot else {
                bail!("Invalid primitive output")
            };
            out.user(n, &c, false, true)?;
        }
        out.head.push_str("};\n");
    }
    Ok(out)
}

#[derive(Default)]
struct Flags {
    spill: bool,
    prim: bool,
}

fn to_stage(
    msl: &str,
    info: &Value,
    reads: &Value,
    abi: &Value,
    flags: &mut Flags,
) -> Result<String> {
    let kind = info["kind"].as_str().context("Missing mesh stage")?;
    let task = kind == "ts";
    let task_input = !task && info["task"] == true;
    let payload = number(info, "payload")?;
    let limit = number(abi, "MESH_PAYLOAD_MAX")?;
    let external = (task || task_input) && payload > limit;
    let slice = payload.next_multiple_of(16) / 4;
    let thr = number(info, "threads")?;
    let k = kernel(msl, kind, (!task && external).then_some(slice))?;
    let (words, mem) = (k.words, k.mem);
    flags.spill =
        !task && thr == 32 && (6000..=number(abi, "MESH_SCRATCH_STRIDE")?).contains(&(words * 4));
    let spill = flags.spill;
    let Wrapper {
        source,
        call,
        sig,
        lid,
        tg,
    } = wrapper(&k, spill, external, task, abi)?;
    let ([wg, input, out, prim], _) = layout(info, limit)?;
    let (wg, inp, out) = (wg / 4, input / 4, out / 4);
    let pay = payload.div_ceil(4);
    let bar = if spill {
        DEVICE_BARRIER
    } else {
        "mem_flags::mem_threadgroup"
    };
    let (mut start, release) = if spill {
        scratch(abi, &k, &lid)?
    } else {
        (
            format!("    alignas(16) threadgroup spvUnsafeArray<uint, {words}> {mem};\n"),
            String::new(),
        )
    };
    // Four words per store. The payload copy initializes the leading words
    // itself, including its alignment padding.
    let offset = if task_input && !external {
        format!("{}u + ", out / 4)
    } else {
        String::new()
    };
    let space = if spill { "device" } else { "threadgroup" };
    writeln!(
        start,
        "    for (uint i = {offset}{lid}; i < {}u; i += {thr}u) (({space} uint4*)&{mem}[0])[i] = uint4(0u);",
        words / 4
    )?;
    if !words.is_multiple_of(4) {
        writeln!(
            start,
            "    for (uint i = {}u + {lid}; i < {words}u; i += {thr}u) {mem}[i] = 0u;",
            words / 4 * 4
        )?;
    }
    let mut head = if external {
        "struct dm_payload_t { ulong off; };\n".to_owned()
    } else {
        format!("struct dm_payload_t {{ uint w[{}]; }};\n", pay.max(1))
    };
    let draw = format!(
        "constant uint* dm_draw [[buffer({})]]",
        number(abi, "MESH_DRAW_SLOT")?
    );
    let grid = number(abi, "MESH_GRID")?;
    let invoke =
        format!("    threadgroup_barrier({bar});\n    {call}\n    threadgroup_barrier({bar});\n");
    if task {
        let store = if external {
            format!(
                r#"    if ({tg} >= dm_spill[0]) {{ if ({lid} == 0u) dm_grid.set_threadgroups_per_grid(uint3(0u, 1u, 1u)); return; }}
    ulong dm_off = 4ul + ulong({tg}) * {slice}ul;
    device uint* dm_slice = dm_spill + dm_off;
    for (uint i = {lid}; i < {pay}u; i += {thr}u) dm_slice[i] = {mem}[{out}u + i];
    threadgroup_barrier(mem_flags::mem_device);
{FENCE}    if ({lid} == 0u) dm_payload.off = dm_off;
"#
            )
        } else {
            format!(
                "    for (uint i = {lid}; i < {pay}u; i += {thr}u) dm_payload.w[i] = {mem}[{out}u + i];\n"
            )
        };
        let count = out + 1;
        return Ok(format!(
            r#"{source}
{head}[[object]] void main0({sig}, object_data dm_payload_t& dm_payload [[payload]], mesh_grid_properties dm_grid, {draw})
{{
{start}    if ({lid} == 0u) {mem}[{wg}] = dm_draw[1] + {tg};
{invoke}{store}    if ({lid} == 0u) dm_grid.set_threadgroups_per_grid(uint3(min({mem}[{count}], {grid}u), 1u, 1u));
}}
"#
        ));
    }

    let verts = optional(info, "verts", 3)?;
    let topology = match verts {
        1 => "point",
        2 => "line",
        3 => "triangle",
        _ => bail!("ms: primitive vertex count {verts} is not 1, 2 or 3"),
    };
    let max_v = number(info, "max_v")?;
    let max_p = number(info, "max_p")?;
    ensure!(
        max_v <= 256 && max_p <= 512,
        "ms: {max_v} vertices and {max_p} primitives exceed a Metal mesh"
    );
    let fields = outputs(mem, info, reads, &mut flags.prim)?;
    head.push_str(&fields.head);
    let primitive_type = if flags.prim { "dm_prim_t" } else { "void" };
    writeln!(
        head,
        "using dm_mesh_t = metal::mesh<dm_vertex_t, {primitive_type}, {max_v}, {max_p}, metal::topology::{topology}>;"
    )?;
    let mut member = if task_input {
        "const object_data dm_payload_t& dm_payload [[payload]]".to_owned()
    } else {
        "const object_data dm_block_t& dm_block [[payload]]".to_owned()
    };
    if spill {
        write!(
            member,
            ", device uchar* dm_scr [[buffer({})]]",
            number(abi, "MESH_SCRATCH_SLOT")?
        )?;
    }
    let mut fill = String::new();
    if !task_input {
        writeln!(
            fill,
            "    if ({lid} == 0u) {mem}[{wg}] = dm_block.first + {tg};"
        )?;
    } else if external {
        if !spill {
            fill.push_str(FENCE);
        }
        if k.input.is_some() {
            writeln!(
                fill,
                "    dm_in_t dm_in = {{ dm_spill + dm_payload.off, {tg} }};"
            )?;
        }
        writeln!(fill, "    if ({lid} == 0u) {mem}[{wg}] = {tg};")?;
    } else {
        writeln!(
            fill,
            "    for (uint i = {lid}; i < {pay}u; i += {thr}u) {mem}[{inp}u + i] = dm_payload.w[i];"
        )?;
        if inp + pay < out {
            writeln!(
                fill,
                "    for (uint i = {}u + {lid}; i < {out}u; i += {thr}u) {mem}[i] = 0u;",
                inp + pay
            )?;
        }
        writeln!(
            fill,
            "    if ({lid} == 0u) {{ {mem}[{wg}] = {tg}; {mem}[1] = 0u; {mem}[2] = 0u; {mem}[3] = 0u; {mem}[{inp}] = {tg}; }}"
        )?;
    }
    let vertex = rows(info, "vertex")?.len();
    let primitive = rows(info, "primitive")?.len() + optional(info, "primitive_system", 0)?;
    let v_stride = vertex.max(1) * BLOCK;
    let p_stride = primitive.max(1) * BLOCK;
    let p_out = out + blocks(max_v) * vertex * BLOCK;
    let primitive_loop = if flags.prim {
        let sets = fields.primitive;
        format!(
            r#"        for (uint n = {lid}; n < np; n += {thr}u)
        {{
            uint b = {p_out}u + (n / {BLOCK}u) * {p_stride}u + n % {BLOCK}u;
            dm_prim_t p;
{sets}            dm_out.set_primitive(n, p);
        }}
"#
        )
    } else {
        String::new()
    };
    let index_start = prim + 4;
    let count_at = prim / 4;
    let sets = fields.vertex;
    let entry = |name: &str, depth: &str| {
        format!(
            r#"[[mesh]] void {name}({sig}, dm_mesh_t dm_out, {member})
{{
{start}{fill}{invoke}    uint np = min({mem}[{count_at}] >> 24, {max_p}u);
    if ({lid} == 0u) dm_out.set_primitive_count(np);
    if (np > 0u)
    {{
        for (uint n = {lid}; n < {max_v}u; n += {thr}u)
        {{
            uint b = {out}u + (n / {BLOCK}u) * {v_stride}u + n % {BLOCK}u;
            dm_vertex_t v;
{sets}{depth}            dm_out.set_vertex(n, v);
        }}
{primitive_loop}        for (uint n = {lid}; n < np * {verts}u; n += {thr}u)
        {{
            uint at = {index_start}u + n;
            dm_out.set_index(n, ({mem}[at >> 2] >> ((at & 3u) * 8u)) & 0xffu);
        }}
    }}
{release}}}
"#
        )
    };
    let obj = if task_input {
        String::new()
    } else {
        head.push_str("struct dm_block_t { uint first; };\n");
        format!(
            r#"
[[object]] void main0_o(object_data dm_block_t& dm_block [[payload]], mesh_grid_properties dm_grid, uint dm_otg [[threadgroup_position_in_grid]], {draw})
{{
    uint b = dm_otg * {grid}u;
    dm_block.first = dm_draw[1] + b;
    dm_grid.set_threadgroups_per_grid(uint3(min(dm_draw[0] - b, {grid}u), 1u, 1u));
}}
"#
        )
    };
    let gl = entry(
        "main0",
        "            v.position.z = fma(v.position.z, 0.5, v.position.w * 0.5);\n",
    );
    let metal = entry("main0_z", "");
    Ok(format!("{source}\n{head}{gl}\n{metal}{obj}"))
}

fn bytes(fields: &Value, name: &str) -> Result<Vec<u8>> {
    Ok(serde_json::from_value(fields[name].clone())?)
}

fn inspect(action: &str, fields: &Value) -> Result<Value> {
    use crate::job_plan;
    match action {
        "outputs" => Ok(job_plan::components(&bytes(fields, "header")?, true)?.into()),
        "system" => Ok(job_plan::mesh_system(&bytes(fields, "header")?)?.into()),
        "info" => {
            let other = bytes(fields, "other")?;
            job_plan::mesh_info(&bytes(fields, "ctl")?, &bytes(fields, "vertex")?, |_| {
                Some(&other)
            })
        }
        "shared" => Ok(bytes(fields, "ops")?
            .as_chunks::<2>()
            .0
            .iter()
            .any(|ins| job_plan::shared_opcode(ins))
            .into()),
        _ => bail!("Unknown mesh operation {action}"),
    }
}

pub(crate) fn run(action: &str, fields: &Value) -> Result<Value> {
    let src = || fields["msl"].as_str().context("Missing mesh source");
    let info = &fields["info"];
    let abi = &fields["abi"];
    match action {
        "memory" => Ok(json!(layout(info, number(abi, "MESH_PAYLOAD_MAX")?)?)),
        "device" => Ok(device(src()?).into()),
        "stage" => {
            let mut flags = Flags::default();
            let result = to_stage(src()?, info, &fields["reads"], abi, &mut flags);
            // Preserve reflection updates even for a late refusal.
            let (source, error) = match result {
                Ok(source) => (Some(source), None),
                Err(error) => (None, Some(error.to_string())),
            };
            Ok(json!([source, error, flags.spill, flags.prim]))
        }
        _ => inspect(action, fields),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fences_and_template_address_spaces() {
        let src = "threadgroup uint& operator [] (size_t pos) threadgroup\n\nthreadgroup uint* p;\nthreadgroup_barrier(mem_flags::mem_threadgroup);\n";
        let want = format!(
            "threadgroup uint& operator [] (size_t pos) threadgroup\n\ndevice uint* p;\nthreadgroup_barrier({DEVICE_BARRIER});\n"
        );
        assert_eq!(device(src), want);
        assert_eq!(device(&want), want);
    }

    #[test]
    fn mesh_partial_last_block_and_payload_alignment() {
        let info = json!({"kind":"ms","payload":17,"task":true,"max_v":64,"max_p":126,"vertex":[[null,0]],"primitive":[],"shared":3});
        assert_eq!(layout(&info, 16).unwrap(), ([0, 16, 16, 276], 664));
        assert_eq!(layout(&info, 17).unwrap(), ([0, 16, 48, 308], 696));
    }
}
