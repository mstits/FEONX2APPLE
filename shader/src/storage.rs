//! Lower SPIRV-Cross memory and subgroup helpers for Metal. The installer
//! supplies the active host ABI's spill binding, limit and function constants.
use anyhow::{Context, Result, bail, ensure};
use regex::{Captures, Regex};
use serde_json::{Value, json};
use std::{collections::HashMap, fmt::Write, sync::LazyLock};

const NAMESPACE: &str = "using namespace metal;\n";

fn insert_after_namespace(source: &mut String, declarations: &str) -> Result<()> {
    let start = source
        .find(NAMESPACE.trim_end())
        .context("substring not found")?;
    let end = source[start..].find('\n').context("substring not found")?;
    source.insert_str(start + end + 1, declarations);
    Ok(())
}

fn brace_end(src: &str, open: usize) -> Result<usize> {
    let mut depth = 0;
    for (i, byte) in src.bytes().enumerate().skip(open) {
        match byte {
            b'{' => depth += 1,
            b'}' if depth == 1 => return Ok(i),
            b'}' => depth -= 1,
            _ => {}
        }
    }
    bail!("dmsh_hmma16816_f16: block not closed")
}

// Arguments may contain commas inside nested constructors.
fn args(src: &str, mut start: usize) -> Option<(Vec<&str>, usize)> {
    let mut params = Vec::new();
    let mut depth = 0;
    for (i, byte) in src.bytes().enumerate().skip(start) {
        match byte {
            b'(' => depth += 1,
            b',' | b')' if depth == 0 => {
                params.push(src[start..i].trim());
                if byte == b')' {
                    return Some((params, i + 1));
                }
                start = i + 1;
            }
            b')' => depth -= 1,
            _ => {}
        }
    }
    None
}

// Shared byte stores are naturally addressable in Metal. A half-word must
// alias the enclosing array's words, including after device spill.
fn shared_store(src: &str) -> Result<String> {
    static DEF: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\nvoid dmsh_shared_store(8|16)_\d+\(([^)]*)\)\n\{").unwrap());
    static PARAMS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^\s*thread const u?int& (\w+)\s*,\s*thread const u?int& (\w+)\s*,\s*",
            r"(threadgroup|device) spvUnsafeArray<uint, \d+>& (\w+)\s*$"
        ))
        .unwrap()
    });
    const ALIAS: &str = "typedef ushort __attribute__((may_alias)) dm_ushort_alias;   // a half-word that may alias the shared memory's words (see shared_store_msl)\n";
    let mut out = String::with_capacity(src.len());
    let mut pos = 0;
    let mut alias = false;
    for cap in DEF.captures_iter(src) {
        let param = PARAMS.captures(&cap[2]).with_context(|| {
            format!(
                "dmsh_shared_store: unexpected parameters {}",
                cap[2].chars().take(160).collect::<String>()
            )
        })?;
        let [off, val, space, mem] = param.extract().1;
        let end = cap.get(0).unwrap().end();
        out.push_str(src.get(pos..end).unwrap_or_default());
        if &cap[1] == "8" {
            write!(
                out,
                "\n    (({space} uchar*)&{mem}[0])[uint({off})] = uchar(uint({val}));\n"
            )?;
        } else {
            alias = true;
            write!(
                out,
                "\n    (({space} dm_ushort_alias*)&{mem}[0])[uint({off}) >> 1u] = ushort(uint({val}));\n"
            )?;
        }
        pos = brace_end(src, end - 1)?;
    }
    ensure!(
        pos > 0 || !src.contains("dmsh_shared_store"),
        "dmsh_shared_store: no definition of the expected form"
    );
    out.push_str(&src[pos..]);
    if alias {
        let ns = out
            .find(NAMESPACE)
            .context("dmsh_shared_store: no using namespace metal")?;
        out.insert_str(ns + NAMESPACE.len(), ALIAS);
    }
    Ok(out)
}

// On older GPUs groups above 384 threads can exceed the compiler's
// register budget. Let it see the actual dispatch size before allocation.
fn max_threads(src: &str, local: &Value) -> String {
    static KERNEL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^kernel void main0\(").unwrap());
    let Some(axes) = local.as_array().filter(|v| v.len() == 3) else {
        return src.to_owned();
    };
    let mut size = 1;
    for axis in axes {
        let Some(n) = axis
            .as_u64()
            .or_else(|| axis.as_bool().map(u64::from))
            .filter(|n| (1..=1024).contains(n))
        else {
            return src.to_owned();
        };
        size *= n;
    }
    let mut out = src.to_owned();
    if (385..=1024).contains(&size)
        && !src.contains("[[max_total_threads_per_threadgroup(")
        && let Some(kernel) = KERNEL.find(src)
    {
        out.insert_str(
            kernel.start(),
            &format!("[[max_total_threads_per_threadgroup({size})]]\n"),
        );
    }
    out
}

fn elem_size(ty: &str) -> Result<u64> {
    Ok(match ty {
        "uint3" | "int3" | "float3" | "uint4" | "int4" | "float4" => 16,
        "uint2" | "int2" | "float2" | "half4" => 8,
        "uint" | "int" | "float" | "half2" => 4,
        "half" | "short" | "ushort" => 2,
        "char" | "uchar" => 1,
        _ => bail!("threadgroup array of {ty}"),
    })
}

// Keep template overloads intact. A barrier already carrying both flags
// must not acquire another mem_device when passes compose.
fn device_access(src: &str) -> String {
    static TOKENS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\bthreadgroup\b|mem_flags::mem_threadgroup\b").unwrap());
    let mut out = String::with_capacity(src.len());
    for line in src.split_inclusive('\n') {
        let mut pos = 0;
        if !line.contains("operator [] (size_t pos)") {
            for m in TOKENS.find_iter(line) {
                out.push_str(&line[pos..m.start()]);
                match m.as_str() {
                    "threadgroup"
                        if line[m.end()..]
                            .trim_end_matches('\n')
                            .starts_with(char::is_whitespace) =>
                    {
                        out.push_str("device")
                    }
                    "mem_flags::mem_threadgroup"
                        if !line[..m.start()].ends_with("mem_device | ") =>
                    {
                        out.push_str("mem_flags::mem_device | mem_flags::mem_threadgroup")
                    }
                    token => out.push_str(token),
                }
                pos = m.end();
            }
        }
        out.push_str(&line[pos..]);
    }
    out
}

fn tg_spill(src: &str, limit: u64, slot: u64) -> Result<(String, u64)> {
    static KERNEL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\bkernel\s+void\s+main0\s*\(").unwrap());
    static DECL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)^([ \t]*)threadgroup (spvUnsafeArray<(\w+), (\d+)>|\w+) ",
            r"(\w+)(?:\[(\d+)\])?;[ \t]*$"
        ))
        .unwrap()
    });
    static GID: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"uint3 (\w+) \[\[threadgroup_position_in_grid\]\]").unwrap());
    let Some(kernel) = KERNEL.find(src) else {
        return Ok((src.into(), 0));
    };
    let mut decls = Vec::new();
    let mut bytes = 0u64;
    for d in DECL.captures_iter(src) {
        if d.get(0).unwrap().start() < kernel.end() {
            continue;
        }
        let ty = d.get(3).unwrap_or_else(|| d.get(2).unwrap()).as_str();
        let count = d
            .get(4)
            .or_else(|| d.get(6))
            .map_or("1", |n| n.as_str())
            .parse::<u64>()?;
        let aligned = elem_size(ty)?
            .checked_mul(count)
            .and_then(|n| n.checked_next_multiple_of(16))
            .context("threadgroup size overflow")?;
        decls.push((d, bytes));
        bytes = bytes
            .checked_add(aligned)
            .context("threadgroup size overflow")?;
    }
    if bytes <= limit {
        return Ok((src.into(), 0));
    }
    let (_, end) = args(src, kernel.end()).context("string index out of range")?;
    let params = &src[kernel.end()..end - 1];
    let id = GID.captures(params);
    let mut out = String::with_capacity(src.len() + 256);
    // Match the source tool's insertion site even for an empty signature.
    let mut pos = kernel.start()
        + src[kernel.start()..]
            .find(params)
            .context("substring not found")?
        + params.len();
    out.push_str(&src[..pos]);
    let gid = if let Some(group) = &id {
        &group[1]
    } else {
        out.push_str(", uint3 dm_tgid [[threadgroup_position_in_grid]]");
        "dm_tgid"
    };
    write!(
        out,
        ", uint3 dm_ntg [[threadgroups_per_grid]], device uchar* dm_tg [[buffer({slot})]]"
    )?;
    for (k, (d, offset)) in decls.iter().enumerate() {
        let m = d.get(0).unwrap();
        out.push_str(
            src.get(pos..m.start())
                .context("invalid kernel signature")?,
        );
        let (indent, ty, name) = (&d[1], &d[2], &d[5]);
        if k == 0 {
            // A separate slice per group, computed in ulong even on large grids.
            writeln!(
                out,
                "{indent}ulong dm_tgbase = ((ulong({gid}.z) * dm_ntg.y + {gid}.y) * dm_ntg.x + {gid}.x) * {bytes}ul;"
            )?;
        }
        if let Some(count) = d.get(6) {
            let n = count.as_str();
            write!(
                out,
                "{indent}device {ty} (&{name})[{n}] = *(device {ty} (*)[{n}])(dm_tg + dm_tgbase + {offset});"
            )?;
        } else {
            write!(
                out,
                "{indent}device {ty}& {name} = *(device {ty}*)(dm_tg + dm_tgbase + {offset});"
            )?;
        }
        pos = m.end();
    }
    out.push_str(&src[pos..]);
    Ok((device_access(&out), bytes))
}

// Keep the page-table walk behind a function constant. Match the original
// local's definition only in the window just before the branch.
fn wide_gate(src: &str, declarations: &str) -> Result<String> {
    static IF: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^([ \t]+)if \(!(_\d+)\)\n([ \t]+)\{\n").unwrap());
    if !src.contains("= dmsh_raw_find(") || src.contains("dm_gmem_wide_live") {
        return Ok(src.into());
    }
    let mut out = String::new();
    let mut pos = 0;
    for cap in IF.captures_iter(src) {
        let (m, [indent, var, block]) = cap.extract();
        if indent != block {
            continue;
        }
        let start = cap.get(0).unwrap().start();
        let end = brace_end(src, start + m.len() - 2)?;
        let branch = format!("}}\n{indent}else\n{indent}{{\n");
        if !src[end..].starts_with(&branch) {
            continue;
        }
        let open = end + branch.len() - 2;
        let close = brace_end(src, open)?;
        if !src[open..close].contains("= dmsh_raw_find(") {
            continue;
        }
        let prefix = format!("{indent}bool {var} = ");
        let mut window = src[..start]
            .char_indices()
            .rev()
            .nth(599)
            .map_or(0, |(i, _)| i);
        for line in src[window..start].split_inclusive('\n') {
            if let Some(expr) = line
                .strip_prefix(&prefix)
                .and_then(|s| s.strip_suffix(";\n"))
                && !expr.is_empty()
                && !expr.contains(';')
            {
                out.push_str(src.get(pos..window).unwrap_or_default());
                write!(out, "{prefix}dm_gmem_wide_live && ({expr});")?;
                pos = window + line.len() - 1;
                break;
            }
            window += line.len();
        }
    }
    out.push_str(&src[pos..]);
    if pos != 0
        && let Some(ns) = out.find(NAMESPACE)
    {
        out.insert_str(ns + NAMESPACE.len(), declarations);
    }
    Ok(out)
}

pub(super) fn raw_inline(src: &str, declarations: &str) -> Result<String> {
    static SEARCH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\nstatic __attribute__\(\(noinline\)\)\n(\w+ dmsh_raw_find\w*\()").unwrap()
    });
    let inline = SEARCH.replace_all(src, "\nstatic inline __attribute__((always_inline))\n$1");
    wide_gate(&inline, declarations)
}

// Copy the caller's 10 or 12 cache words to private locals, restoring
// them on every exit. This preserves the translator's two-entry cache.
pub(super) fn raw_cache(src: &str) -> Result<String> {
    static HELPER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)^(int|uint|float|void) (\w+)\(([^)\n]*\b(?:const )?device \w+& \w+",
            r"(?:, (?:const )?device \w+& \w+)*(?:, thread uint& _\d+){10,12}[^)\n]*)\)\n\{\n"
        ))
        .unwrap()
    });
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"thread uint& (_\d+)").unwrap());
    static RETURN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^(\s+)return\b").unwrap());
    let mut out = String::with_capacity(src.len());
    let mut pos = 0;
    for cap in HELPER.captures_iter(src) {
        let head = cap.get(0).unwrap();
        if head.start() < pos || cap[2].starts_with("dmsh_raw_base") {
            continue;
        }
        let end = head.end()
            + src[head.end()..]
                .find("\n}\n")
                .context("substring not found")?
            + 1;
        let body = &src[head.end()..end];
        if !body.contains("dmsh_raw_find(") {
            continue;
        }
        let refs: Vec<_> = WORD
            .captures_iter(&cap[3])
            .map(|m| m.extract::<1>().1[0])
            .collect();
        if !matches!(refs.len(), 10 | 12) {
            continue;
        }
        out.push_str(&src[pos..head.start()]);
        out.push_str(&WORD.replace_all(head.as_str(), "thread uint& p$1"));
        let mut back = String::new();
        for r in refs {
            writeln!(out, "    uint {r} = p{r};")?;
            if !back.is_empty() {
                back.push(' ');
            }
            write!(back, "p{r} = {r};")?;
        }
        let stores = RETURN.replace_all(body, |m: &Captures| {
            format!("{}{back}\n{}return", &m[1], &m[1])
        });
        out.push_str(&stores);
        if &cap[1] == "void"
            && !stores
                .trim_end()
                .lines()
                .next_back()
                .is_some_and(|line| line.trim_start().starts_with("return"))
        {
            writeln!(out, "    {back}")?;
        }
        pos = end;
    }
    out.push_str(&src[pos..]);
    Ok(out)
}

pub(super) fn sparse_inline(src: &str, mesh: bool, declarations: &str) -> Result<String> {
    static HELPER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"\nstatic(?: inline __attribute__\(\(always_inline\)\))?\n",
            r"(\w+ dmsh_sparse_storage_(load|store|address)\(([^)]*)\)\n\{\n)"
        ))
        .unwrap()
    });
    let mut out = String::with_capacity(src.len());
    let mut pos = 0;
    for cap in HELPER.captures_iter(src) {
        let m = cap.get(0).unwrap();
        out.push_str(&src[pos..m.start()]);
        pos = m.end();
        out.push_str(if mesh {
            "\nstatic inline __attribute__((always_inline))\n"
        } else {
            "\nstatic\n"
        });
        out.push_str(&cap[1]);
        let tail = &src[pos..];
        let trimmed = tail.trim_start();
        if trimmed.starts_with("if (!dm_sparse_live)")
            && tail[..tail.len() - trimmed.len()].chars().count() <= 8
        {
            continue;
        }
        let value = match &cap[2] {
            "load" if cap[3].split(',').count() >= 4 => cap[3]
                .rsplit(',')
                .next()
                .unwrap()
                .split_whitespace()
                .next_back()
                .context("list index out of range")?,
            "load" => "0u",
            "store" => "",
            _ => "0ul",
        };
        out.push_str("    if (!dm_sparse_live) return");
        if !value.is_empty() {
            out.push(' ');
            out.push_str(value);
        }
        out.push_str(";\n");
    }
    out.push_str(&src[pos..]);
    if !out.contains("dm_sparse_off") && src.contains("dmsh_sparse_storage_") {
        insert_after_namespace(&mut out, declarations)?;
    }
    Ok(out)
}

fn pure_lane(expr: &str) -> bool {
    static CALLS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b([A-Za-z_]\w*)\s*(?:<[A-Za-z0-9_ ,]+>)?\s*\(").unwrap());
    if expr.contains("++")
        || expr.contains("--")
        || expr.match_indices('=').any(|(i, _)| {
            !expr[..i].ends_with(['=', '!', '<', '>']) && !expr[i + 1..].starts_with('=')
        })
    {
        return false;
    }
    CALLS.captures_iter(expr).all(|m| {
        matches!(
            &m[1],
            "int"
                | "uint"
                | "short"
                | "ushort"
                | "char"
                | "uchar"
                | "long"
                | "ulong"
                | "bool"
                | "as_type"
                | "static_cast"
        )
    })
}

fn subgroup(src: &str) -> String {
    static CALL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\bspvSubgroup(?:Shuffle(?:Xor|Up|Down)?|Broadcast(?:First)?)\(").unwrap()
    });
    static LIT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^(?:\(\s*-(?:0[xX][0-9a-fA-F]+|\d+(?:\.\d*)?(?:[eE][-+]?\d+)?[fhFH]?)(?:[uU][lL]?|[lL][uU]?)?\s*\)",
            r"|-?(?:\d+\.\d*|\.\d+)(?:[eE][-+]?\d+)?[fhFH]?",
            r"|-?\d+[eE][-+]?\d+[fhFH]?",
            r"|-?0[xX](?:[0-9a-fA-F]+\.[0-9a-fA-F]*|\.[0-9a-fA-F]+|[0-9a-fA-F]+)[pP][-+]?\d+[fhFH]?",
            r"|-?(?:0[xX][0-9a-fA-F]+|\d+)(?:[uU][lL]?|[lL][uU]?)?|true|false)$"
        )).unwrap()
    });
    let mut out = String::with_capacity(src.len());
    let mut pos = 0;
    for call in CALL.find_iter(src) {
        if call.start() < pos {
            continue;
        }
        let Some((items, end)) = args(src, call.end()) else {
            continue;
        };
        let unary = call.as_str().ends_with("BroadcastFirst(");
        if items.len() != if unary { 1 } else { 2 }
            || !LIT.is_match(items[0])
            || (!unary && !pure_lane(items[1]))
        {
            continue;
        }
        out.push_str(&src[pos..call.start()]);
        if items[0].starts_with('-') {
            out.push('(');
            out.push_str(items[0]);
            out.push(')');
        } else {
            out.push_str(items[0]);
        }
        pos = end;
    }
    out.push_str(&src[pos..]);
    out
}

// A complete 2x2 footprint is exactly one gather in Metal's w,z,x,y order.
fn quad(offsets: &[&str]) -> Option<(String, String)> {
    static OFFSET: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^int2\(\s*(-?\d+)\s*(?:,\s*(-?\d+)\s*)?\)$").unwrap());
    let mut xy = [(0, 0); 4];
    if offsets.len() != 4 {
        return None;
    }
    for (o, p) in offsets.iter().zip(&mut xy) {
        let cap = OFFSET.captures(o)?;
        let x = cap[1].parse::<i64>().ok()?;
        let y = match cap.get(2) {
            Some(m) => m.as_str().parse().ok()?,
            None => x,
        };
        *p = (x, y);
    }
    let bx = xy.iter().map(|p| p.0).min()?;
    let by = xy.iter().map(|p| p.1).min()?;
    let mut swizzle = String::with_capacity(4);
    for (x, y) in xy {
        let component = match (x.checked_sub(bx)?, y.checked_sub(by)?) {
            (0, 0) => 'w',
            (1, 0) => 'z',
            (0, 1) => 'x',
            (1, 1) => 'y',
            _ => return None,
        };
        if swizzle.contains(component) {
            return None;
        }
        swizzle.push(component);
    }
    Some((format!("int2({bx}, {by})"), swizzle))
}

fn gather(src: &str) -> Result<String> {
    static USE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\bspvGather(?:Compare)?ConstOffsets\(spvDesc|= spvGather(?:Compare)?ConstOffsets\(",
        )
        .unwrap()
    });
    static ARRAY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\bconstant spvUnsafeArray<int2, 4> (\w+) = spvUnsafeArray<int2, 4>\(\{ (.*?) \}\);",
        )
        .unwrap()
    });
    static OFFSET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"int2\([^()]*\)").unwrap());
    static CALL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\bspvGather(Compare)?ConstOffsets\(").unwrap());
    const HELPER: &str = "template<typename T> static inline __attribute__((always_inline)) vec<T, 4> dm_gather4(T a, T b, T c, T d) { return vec<T, 4>(a, b, c, d); }\n";
    if !USE.is_match(src) {
        return Ok(src.into());
    }
    let mut arrays = HashMap::new();
    for cap in ARRAY.captures_iter(src) {
        let (text, [name, data]) = cap.extract();
        let offsets: Vec<_> = OFFSET.find_iter(data).map(|m| m.as_str()).collect();
        ensure!(
            offsets.len() == 4,
            "gather offsets: unexpected array {}",
            text.chars().take(120).collect::<String>()
        );
        arrays.insert(name, offsets);
    }
    let mut out = String::with_capacity(src.len());
    let mut pos = 0;
    for cap in CALL.captures_iter(src) {
        let m = cap.get(0).unwrap();
        let tail = &src[m.end()..];
        if m.start() < pos
            || tail.starts_with("const ")
            || !tail
                .chars()
                .take_while(|&c| c != ')')
                .any(|c| c.is_alphanumeric() || c == '_')
        {
            continue;
        }
        let (args, end) = args(src, m.end()).context("string index out of range")?;
        let cmp = cap.get(1).is_some();
        let base = if cmp { 3 } else { 4 };
        ensure!(
            args.len() > base && arrays.contains_key(args[2]),
            "gather offsets: unexpected call {}",
            src[m.start()..end].chars().take(160).collect::<String>()
        );
        let offsets = &arrays[args[2]];
        let func = if cmp { "gather_compare" } else { "gather" };
        let rest = args[base..].join(", ");
        let tail = if cmp {
            String::new()
        } else {
            format!(", {}", args[3])
        };
        let call = |off: &str| format!("{}.{func}({}, {rest}, {off}{tail})", args[0], args[1]);
        out.push_str(&src[pos..m.start()]);
        if let Some((offset, swizzle)) = quad(offsets) {
            write!(out, "({}.{swizzle})", call(&offset))?;
        } else {
            let calls = offsets
                .iter()
                .map(|off| format!("{}.w", call(off)))
                .collect::<Vec<_>>();
            write!(out, "dm_gather4({})", calls.join(", "))?;
        }
        pos = end;
    }
    out.push_str(&src[pos..]);
    if out.contains("dm_gather4(") {
        insert_after_namespace(&mut out, HELPER)?
    }
    Ok(out)
}

// Recognize only the translator's complete bounded CAS loop. Each repeated
// operand is consumed literally so a different bound, word, lane, buffer,
// memory order or fallback keeps the original loop.
struct Cursor<'a>(&'a str);
impl<'a> Cursor<'a> {
    fn eat(&mut self, text: &str) -> Option<()> {
        self.0 = self.0.strip_prefix(text)?;
        Some(())
    }

    fn spaced(&mut self, text: &str) -> Option<()> {
        self.0 = self.0.trim_start();
        self.eat(text)
    }

    fn id(&mut self, prefix: &str) -> Option<&'a str> {
        self.eat(prefix)?;
        let tail = self.0.strip_prefix('_')?;
        let len = tail.bytes().take_while(u8::is_ascii_digit).count();
        if len == 0 {
            return None;
        }
        let (id, next) = self.0.split_at(len + 1);
        self.0 = next;
        Some(id)
    }

    fn expr(&mut self, suffix: &str, exclusions: &[char]) -> Option<&'a str> {
        let (value, next) = self.0.split_once(suffix)?;
        if value.is_empty() || value.contains(exclusions) {
            return None;
        }
        self.0 = next;
        Some(value)
    }

    fn cas(
        &mut self,
        target: &str,
        seen: &str,
        want: &str,
        replacement: &str,
        result: &str,
    ) -> Option<()> {
        self.spaced("do")?;
        self.spaced("{")?;
        self.spaced(&format!("{seen} = {want};"))?;
        self.spaced(&format!("}} while (!atomic_compare_exchange_weak_explicit((device atomic_uint*){target}, &{seen}, {replacement}, memory_order_relaxed, memory_order_relaxed) && {seen} == {want});"))?;
        self.spaced(&format!("{result} = {seen};"))?;
        self.spaced("}")
    }
}

fn subword_loop(src: &str, indent: &str, word: &str, offset: &str) -> Option<(String, usize)> {
    static VALUE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(\w+)\), uint\((_\d+)\), (8|16)u\)\);").unwrap());
    let mut p = Cursor(src);
    let i = indent;
    let lane = p.id(&format!("{i}int "))?;
    let shift = p.id(&format!(" = {offset} & 3;\n{i}int "))?;
    let again = p.id(&format!(" = {lane} << 3;\n{i}bool "))?;
    let index = p.id(&format!(";\n{i}do\n{i}{{\n{i}    int "))?;
    let valid = p.id(&format!(" = int({word});\n{i}    bool "))?;
    p.eat(&format!(" = (uint({index}) + "))?;
    let bounds = p.expr(";\n", &[';', '\n'])?;
    let (lower, upper) = bounds.rsplit_once(") < ")?;
    if lower.is_empty() || upper.is_empty() {
        return None;
    }
    let old = p.id(&format!("{i}    float "))?;
    p.eat(&format!(
        " = as_type<float>(dmsh_sparse_storage_load({valid}, uint({index}), "
    ))?;
    let meta = p.expr(&format!(", {valid} ? "), &[',', '\n'])?;
    let buf = p.expr(&format!("[{valid} ? {index} : 0] : 0u));\n"), &['?', '\n'])?;
    let new = p.id(&format!("{i}    int "))?;
    p.eat(&format!(" = int(insert_bits(as_type<uint>({old}), uint("))?;
    let (matched, [value, amount, bits]) = VALUE.captures(p.0)?.extract();
    if amount != shift {
        return None;
    }
    p.eat(matched)?;
    let swap = p.id(&format!("\n{i}    int "))?;
    let ok = p.id(&format!(" = int({word});\n{i}    bool "))?;
    let want = p.id(&format!(
        " = (uint({swap}) + {lower}) < {upper};\n{i}    uint "
    ))?;
    let replacement = p.id(&format!(" = as_type<uint>({old});\n{i}    uint "))?;
    let result = p.id(&format!(" = uint({new});\n{i}    uint "))?;
    p.eat(&format!(";\n{i}    if ({ok})"))?;
    p.spaced("{")?;
    p.spaced("uint ")?;
    let seen = p.id("")?;
    p.eat(";")?;
    p.cas(
        &format!("&{buf}[{ok} ? {swap} : 0]"),
        seen,
        want,
        replacement,
        result,
    )?;
    p.spaced("else")?;
    p.spaced("{")?;
    p.spaced("ulong ")?;
    let address = p.id("")?;
    p.eat(&format!(
        " = dmsh_sparse_storage_address(uint({swap}), {meta});"
    ))?;
    p.spaced("uint ")?;
    let fallback = p.id("")?;
    p.eat(";")?;
    p.spaced(&format!("if ({address} != 0ul)"))?;
    p.spaced("{")?;
    p.spaced("uint ")?;
    let sparse = p.id("")?;
    p.eat(";")?;
    p.cas(
        &format!("(reinterpret_cast<device uint*>({address}))"),
        sparse,
        want,
        replacement,
        fallback,
    )?;
    p.spaced("else")?;
    p.spaced("{")?;
    p.spaced(&format!("{fallback} = 0u;"))?;
    p.spaced("}")?;
    p.spaced(&format!("{result} = {fallback};"))?;
    p.spaced("}\n")?;
    let found = p.id(&format!("{i}    uint "))?;
    p.eat(&format!(" = {result};\n{i}    {again} = int({found}) != as_type<int>({old});\n{i}}} while ({again});"))?;
    if !p.0.starts_with("\n}") {
        return None;
    }
    let ty = if bits == "8" {
        "uchar"
    } else {
        "dm_storage_ushort"
    };
    let out = format!(
        "{i}{{
{i}    uint {word} = uint({offset}) >> 2u;
{i}    ulong {address};
{i}    if ({word} + {lower} < {upper})
{i}        {address} = reinterpret_cast<ulong>(&{buf}[0]) + uint({offset});
{i}    else {{
{i}        {address} = dmsh_sparse_storage_address({word}, {meta});
{i}        if ({address}) {address} += uint({offset}) & 3u;
{i}    }}
{i}    if ({address}) *reinterpret_cast<device {ty}*>({address}) = {ty}({value});
{i}}}"
    );
    Some((out, src.len() - p.0.len()))
}

fn subword(src: &str) -> String {
    static START: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^( *)uint (_\d+) = uint\(int\(uint\((\w+)\) >> uint\(2\)\)\);\n").unwrap()
    });
    let mut out = String::with_capacity(src.len());
    let mut pos = 0;
    for cap in START.captures_iter(src) {
        let head = cap.get(0).unwrap();
        if head.start() >= pos
            && let Some((native, len)) = subword_loop(&src[head.end()..], &cap[1], &cap[2], &cap[3])
        {
            out.push_str(&src[pos..head.start()]);
            out.push_str(&native);
            pos = head.end() + len;
        }
    }
    out.push_str(&src[pos..]);
    if pos > 0
        && out.contains("dm_storage_ushort")
        && let Some(ns) = out.find(NAMESPACE)
    {
        out.insert_str(
            ns + NAMESPACE.len(),
            "typedef ushort __attribute__((may_alias)) dm_storage_ushort;\n",
        );
    }
    out
}

pub(crate) fn run(action: &str, fields: &Value) -> Result<Value> {
    if action == "gather_quad" {
        let offsets = fields["offsets"]
            .as_array()
            .context("Missing offsets")?
            .iter()
            .map(|v| v.as_str().context("Invalid offset"))
            .collect::<Result<Vec<_>>>()?;
        ensure!(!offsets.is_empty(), "min() arg is an empty sequence");
        return Ok(json!(quad(&offsets)));
    }
    let src = fields["source"].as_str().context("Missing shader source")?;
    let declarations = || {
        fields["declarations"]
            .as_str()
            .context("Missing function constants")
    };
    let out = match action {
        "shared_store_msl" => shared_store(src)?,
        "storage_subword_msl" => subword(src),
        "max_threads" => max_threads(src, &fields["local"]),
        "tg_spill" => {
            let limit = fields["limit"]
                .as_u64()
                .context("Missing threadgroup limit")?;
            let slot = fields["slot"]
                .as_u64()
                .context("Missing threadgroup slot")?;
            let (text, size) = tg_spill(src, limit, slot)?;
            if size == 0 {
                return Ok(Value::Null);
            }
            return Ok(Value::Array(vec![Value::String(text), Value::from(size)]));
        }
        "_gmem_wide_gate" => wide_gate(src, declarations()?)?,
        "raw_noinline" => raw_inline(src, declarations()?)?,
        "raw_cache_by_value" => raw_cache(src)?,
        "sparse_storage_inline" => sparse_inline(src, fields["mesh"] == true, declarations()?)?,
        "_pure_shuffle_arg" => return Ok(Value::Bool(pure_lane(src))),
        "const_subgroup_shuffle" => subgroup(src),
        "gather_offsets" => gather(src)?,
        _ => bail!("Unknown storage action {action}"),
    };
    // No need to serialize the full shader back to the worker for a no-op.
    Ok(if out == src {
        Value::Null
    } else {
        Value::String(out)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spill_aligns_each_slice_and_reuses_the_grid_index() -> Result<()> {
        let input = "kernel void main0(uint3 g [[threadgroup_position_in_grid]])\n{\n    threadgroup char a[3];\n    threadgroup uint3 b[2];\n    threadgroup_barrier(mem_flags::mem_device | mem_flags::mem_threadgroup);\n}\n";
        assert_eq!(tg_spill(input, 48, 30)?, (input.into(), 0));
        let (output, bytes) = tg_spill(input, 47, 30)?;
        assert_eq!(bytes, 48);
        assert!(output.contains("ulong(g.z)") && output.contains("dm_tgbase + 16"));
        assert_eq!(output.matches("mem_flags::mem_device").count(), 1);
        assert!(tg_spill(&input.replace("char a", "opaque a"), 48, 30).is_err());
        Ok(())
    }

    #[test]
    fn sparse_mesh_specialization_keeps_the_direct_word() -> Result<()> {
        let src = "using namespace metal;\nstatic\nuint dmsh_sparse_storage_load(bool ok, uint i, ulong table, uint direct)\n{\n    return direct;\n}\n";
        let constants = "constant bool dm_sparse_off [[function_constant(219)]];\n";
        let mesh = sparse_inline(src, true, constants)?;
        assert!(
            mesh.contains("always_inline") && mesh.contains("if (!dm_sparse_live) return direct;")
        );
        assert_eq!(sparse_inline(&mesh, true, constants)?, mesh);
        let compute = sparse_inline(&mesh, false, constants)?;
        assert!(!compute.contains("always_inline"));
        assert_eq!(compute.matches("if (!dm_sparse_live)").count(), 1);
        Ok(())
    }

    #[test]
    fn subgroup_keeps_effects_and_parenthesizes_signs() {
        let input = "-spvSubgroupShuffle(-1, uint(x)) + spvSubgroupBroadcast(5, x++)";
        assert_eq!(subgroup(input), "-(-1) + spvSubgroupBroadcast(5, x++)");
        assert!(pure_lane("static_cast<uint>(x == 1)"));
        assert!(!pure_lane("int(side(x))"));
        assert!(!pure_lane("x += 1"));
    }

    #[test]
    fn gather_needs_each_corner_once() {
        let mut values = ["int2(1)", "int2(0)", "int2(1,0)", "int2(0,1)"];
        assert_eq!(quad(&values), Some(("int2(0, 0)".into(), "ywzx".into())));
        values[3] = "int2(1)";
        assert!(quad(&values).is_none());
    }

    #[test]
    fn no_change_omits_source_from_wire_reply() -> Result<()> {
        let req = json!({"source":"kernel void main0() {}", "local":[8,8,6]});
        assert_eq!(run("max_threads", &req)?, Value::Null);
        assert!(run("not_a_pass", &req).is_err());
        Ok(())
    }
}
