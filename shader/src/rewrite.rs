//! Early SPIRV-Cross rewrites. The pinned ABI supplies the buffer layout
//! and Metal helper text. Return null for unchanged text so the caller can
//! keep its original string, even on a shader with many entry points.
use anyhow::{Context, Result, bail, ensure};
use regex::{Captures, Regex};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fmt::Write,
    sync::LazyLock,
};

macro_rules! pattern {
    ($re:expr) => {{
        static PAT: LazyLock<Regex> = LazyLock::new(|| Regex::new($re).unwrap());
        &*PAT
    }};
}

fn field<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args[key]
        .as_str()
        .with_context(|| format!("Missing shader {key}"))
}

fn insert_helper(mut out: String, helper: &str, pass: &str, name: &str) -> Result<String> {
    let head = pattern!(r"(?m)^using namespace metal;\n")
        .find(&out)
        .with_context(|| format!(r#"{pass}: no "using namespace metal;" to put {name} after"#))?;
    out.insert_str(head.end(), helper);
    Ok(out)
}

const VERTICES: [&str; 3] = ["first", "second", "third"];

// Each Ampere per-vertex attribute occupies three flat slots. Locations in
// the pixel input must agree with the translator before merging anything.
fn per_vertex(src: &str, base: u64, locations_only: bool) -> Result<Value> {
    let mut locs = BTreeSet::new();
    let mut spans = Vec::new();
    for cap in pattern!(r"\n    float4 dm_pv(\d+)_([012]) \[\[user\(locn(\d+)\)(?:, flat)?\]\];")
        .captures_iter(src)
    {
        let loc = cap[1].parse::<u64>()?;
        let index = cap[2].parse::<u64>()?;
        ensure!(
            u128::from(base) + 3 * u128::from(loc) + u128::from(index) == cap[3].parse::<u128>()?,
            "per-vertex input dm_pv{}_{} at user(locn{}), not at the translator's location",
            &cap[1],
            &cap[2],
            &cap[3]
        );
        locs.insert(loc);
        spans.push(cap.get(0).unwrap().range());
    }
    if locations_only {
        return Ok(json!(locs));
    }
    let Some(first) = spans.first() else {
        return Ok(Value::Null);
    };
    let input = pattern!(r"(?s)\nstruct main0_in\n\{(\n.*?)\n\};")
        .captures(src)
        .and_then(|m| m.get(1))
        .context("per-vertex inputs outside main0_in")?;
    ensure!(
        spans.iter().all(|r| input.range().contains(&r.start)),
        "per-vertex inputs outside main0_in"
    );
    let mut out = src[..first.start].to_owned();
    for loc in locs {
        ensure!(
            !input.as_str().contains(&format!("[[user(locn{loc})")),
            "attribute {loc} read both per vertex and as an ordinary input"
        );
        write!(
            out,
            "\n    vertex_value<float4> dm_pv{loc} [[user(locn{loc})]];"
        )?;
    }
    let mut pos = first.start;
    for span in spans {
        out.push_str(&src[pos..span.start]);
        pos = span.end;
    }
    out.push_str(&src[pos..]);
    let out = pattern!(r"\.dm_pv(\d+)_([012])\b").replace_all(&out, |m: &Captures| {
        let tag = VERTICES[usize::from(m[2].as_bytes()[0] - b'0')];
        format!(".dm_pv{}.get(vertex_index::{tag})", &m[1])
    });
    Ok(Value::String(out.into_owned()))
}

fn per_vertex_prim(src: &str, base: u64) -> Result<Value> {
    let mut locs = BTreeSet::new();
    let mut out = String::new();
    let mut pos = 0;
    for cap in pattern!(r"\n    vertex_value<float4> dm_pv(\d+) \[\[user\(locn(\d+)\)\]\];")
        .captures_iter(src)
    {
        let loc = cap[1].parse::<u64>()?;
        ensure!(
            cap[2].parse::<u64>()? == loc,
            "per-vertex vertex_value dm_pv{loc} at user(locn{})",
            &cap[2]
        );
        locs.insert(loc);
        let span = cap.get(0).unwrap();
        out.push_str(&src[pos..span.start()]);
        pos = span.end();
        for v in 0..3 {
            let slot = u128::from(base) + 3 * u128::from(loc) + v;
            write!(
                out,
                "\n    float4 dm_pv{loc}_{v} [[user(locn{slot}), flat]];"
            )?;
        }
    }
    if locs.is_empty() {
        return Ok(json!([null, []]));
    }
    out.push_str(&src[pos..]);
    let out = pattern!(r"\.dm_pv(\d+)\.get\(vertex_index::(first|second|third)\)").replace_all(
        &out,
        |m: &Captures| {
            let index = VERTICES.iter().position(|v| *v == &m[2]).unwrap();
            format!(".dm_pv{}_{index}", &m[1])
        },
    );
    ensure!(
        !out.contains("vertex_value<"),
        "per_vertex_prim left vertex_value behind"
    );
    Ok(json!([out, locs]))
}

fn bit0_operand(expr: &str) -> bool {
    // Remove complete parenthesized terms before checking operator precedence.
    let mut expr = Cow::Borrowed(expr);
    while let Cow::Owned(reduced) = pattern!(r"\([^()]*\)").replace_all(&expr, "") {
        expr = Cow::Owned(reduced);
    }
    !pattern!(r"&&|[|^?,]").is_match(&expr)
}

pub(crate) fn body_pattern() -> &'static Regex {
    pattern!(r"(?ms)^\{\n.*?^\}$")
}

fn bit0_mask(src: &str) -> Cow<'_, str> {
    // Temporary numbers are local to each function. A mask is safe to
    // replace only if neither the bit nor the predicate can change later.
    body_pattern().replace_all(src, |body: &Captures| {
        let src = &body[0];
        if !src.contains(" ? (-1) : 0;") {
            return src.to_owned();
        }
        let bits: HashMap<_, _> = pattern!(r"(?m)^[ \t]*(u?int) (_\d+) = ([^;\n]+) & 1u?;$")
            .captures_iter(src)
            .filter(|m| bit0_operand(&m[3]))
            .map(|m| (m.get(2).unwrap().as_str(), &m[1] == "uint"))
            .collect();
        if bits.is_empty() {
            return src.to_owned();
        }
        let mut writes = HashMap::new();
        for m in pattern!(r"\b(_\d+)\b[ \t]*(?:<<|>>|[-+*/%&|^])?=").captures_iter(src) {
            if !src[m.get(0).unwrap().end()..].starts_with('=') {
                *writes.entry(m.get(1).unwrap().as_str()).or_insert(0usize) += 1;
            }
        }
        for m in pattern!(r"(?:\+\+|--)[ \t]*(_\d+)\b|\b(_\d+)[ \t]*(?:\+\+|--)|&(_\d+)\b")
            .captures_iter(src)
        {
            writes.remove(m.iter().skip(1).flatten().next().unwrap().as_str());
        }
        let tests: HashMap<_, _> = pattern!(r"(?m)^[ \t]*bool (_\d+) = (_\d+) != 0u?;$")
            .captures_iter(src)
            .filter(|m| bits.contains_key(&m[2]))
            .map(|m| (m.get(1).unwrap().as_str(), m.get(2).unwrap().as_str()))
            .collect();
        pattern!(r"= (_\d+) \? \(-1\) : 0;")
            .replace_all(src, |m: &Captures| {
                if let Some(&bit) = tests.get(&m[1])
                    && writes.get(bit) == Some(&1)
                    && writes.get(&m[1]) == Some(&1)
                {
                    let value = if bits[bit] {
                        format!("int({bit})")
                    } else {
                        bit.to_owned()
                    };
                    format!("= -{value};   // bit 0 as a mask (bit0_mask)")
                } else {
                    m[0].to_owned()
                }
            })
            .into_owned()
    })
}

fn tg_fence<'a>(src: &'a str, fence: &str) -> Result<Cow<'a, str>> {
    let Some(m) = pattern!(r"\bvoid dmsh_tg_fence\(\)\s*\{").find(src) else {
        return Ok(src.into());
    };
    let mut depth = 1usize;
    for (pos, brace) in src[m.end()..].match_indices(['{', '}']) {
        if brace == "{" {
            depth += 1;
        } else {
            depth -= 1;
        }
        if depth == 0 {
            return Ok(format!(
                "{}\n    {fence}\n{}",
                &src[..m.end()],
                &src[m.end() + pos..]
            )
            .into());
        }
    }
    bail!("dmsh_hmma16816_f16: block not closed")
}

fn mul_extended(src: &str) -> Result<Cow<'_, str>> {
    let mut hits = pattern!(concat!(r"template<typename T, typename U, typename V>\s*\[\[clang::optnone\]\] T spvMulExtended\(V l, V r\)\s*",
        r"\{\s*return T\{U\(l \* r\), U\(mulhi\(l, r\)\)\};\s*\}\n")).find_iter(src);
    let Some(m) = hits.next() else {
        return Ok(src.into());
    };
    if hits.next().is_some() || src.contains("spvMulExtended(uint l, uint r)") {
        return Ok(src.into());
    }
    let mut out = src[..m.end()].to_owned();
    for (t, w) in [("uint", "ulong"), ("int", "long")] {
        writeln!(
            out,
            "template<typename T, typename U> static inline __attribute__((always_inline)) T spvMulExtended({t} l, {t} r) {{ {w} p = {w}(l) * {w}(r); return T{{U(p), U(p >> 32)}}; }}"
        )?;
    }
    out.push_str(&src[m.end()..]);
    Ok(out.into())
}

// Match the translator's RED.F32 loops exactly. Check repeated temporary
// names as we consume them, including both guarded paths and their indices.
// An unfamiliar shape simply keeps the original compare/exchange.
struct Loop<'a>(&'a str);

impl<'a> Loop<'a> {
    fn eat(&mut self, parts: &[&str]) -> Option<()> {
        for p in parts {
            self.0 = self.0.strip_prefix(p)?;
        }
        Some(())
    }

    fn take(&mut self, re: &Regex) -> Option<&'a str> {
        let m = re.find(self.0)?;
        self.0 = &self.0[m.end()..];
        Some(m.as_str())
    }

    fn temp(&mut self, prefix: &[&str]) -> Option<&'a str> {
        self.eat(prefix)?;
        self.take(pattern!(r"^_\d+"))
    }

    fn statement(&mut self) -> Option<&'a str> {
        let value = self.take(pattern!(r"^[^;\n]+"))?;
        self.eat(&[";\n"])?;
        Some(value)
    }

    // The sparse fallback allows arbitrary whitespace inside the if/else.
    fn gap(&mut self, indent: &str, sparse: bool) -> Option<()> {
        if sparse {
            self.0 = self.0.trim_start();
            Some(())
        } else {
            self.eat(&["\n", indent])
        }
    }

    fn guarded_address(&mut self, guard: &str, select: bool) -> Option<String> {
        let buffer = self.take(pattern!(r"^\(\*\w+\.\w+\)\._m0\["))?;
        let idx = if !select && self.0.starts_with("int(") {
            self.eat(&["int(", guard, ")]"])?;
            "1"
        } else {
            self.eat(&[guard, " ? "])?;
            let raw = self.take(pattern!(r"^[^:\n]+"))?;
            self.eat(&[": 0]"])?;
            raw.strip_suffix(' ').filter(|idx| !idx.is_empty())?
        };
        Some(format!("{buffer}{idx}]"))
    }

    fn exchange(
        &mut self,
        indent: &str,
        sparse: bool,
        guard: Option<&str>,
        address: &str,
        want: &str,
        new: &str,
    ) -> Option<&'a str> {
        let seen = self.temp(&["uint "])?;
        self.eat(&[";"])?;
        self.gap(indent, sparse)?;
        self.eat(&["do"])?;
        self.gap(indent, sparse)?;
        self.eat(&["{"])?;
        self.gap(indent, sparse)?;
        if !sparse {
            self.eat(&["    "])?;
        }
        self.eat(&[seen, " = ", want, ";"])?;
        self.gap(indent, sparse)?;
        self.eat(&["} while (!atomic_compare_exchange_weak_explicit((device atomic_uint*)"])?;
        if let Some(guard) = guard {
            self.eat(&["&"])?;
            if self.guarded_address(guard, false)? != address {
                return None;
            }
        } else {
            self.eat(&[address])?;
        }
        self.eat(&[
            ", &",
            seen,
            ", ",
            new,
            ", memory_order_relaxed, memory_order_relaxed) && ",
            seen,
            " == ",
            want,
            ");",
        ])?;
        Some(seen)
    }

    fn fallback(&mut self, page: &str, want: &str, new: &str, result: &str) -> Option<&'a str> {
        let addr = self.temp(&["ulong "])?;
        self.eat(&[" = dmsh_sparse_storage_address(", page, ");"])?;
        self.0 = self.0.trim_start();
        let temp = self.temp(&["uint "])?;
        self.eat(&[";"])?;
        self.0 = self.0.trim_start();
        self.eat(&["if (", addr, " != 0ul)"])?;
        self.take(pattern!(r"^\s*\{\s*"))?;
        let pointer = format!("(reinterpret_cast<device uint*>({addr}))");
        let seen = self.exchange("", true, None, &pointer, want, new)?;
        self.0 = self.0.trim_start();
        self.eat(&[temp, " = ", seen, ";"])?;
        self.take(pattern!(r"^\s*\}\s*else\s*\{\s*"))?;
        self.eat(&[temp, " = 0u;"])?;
        self.take(pattern!(r"^\s*\}\s*"))?;
        self.eat(&[result, " = ", temp, ";"])?;
        Some(addr)
    }

    fn rewrite(&mut self, indent: &str, again: &str) -> Option<String> {
        let i = indent;
        let inner = format!("{i}    ");
        let body = format!("{inner}    ");
        self.eat(&[i, "do\n", i, "{\n", &inner])?;
        let bound = self.0.starts_with("bool ");
        let (guard, cond) = if bound {
            let guard = self.temp(&["bool "])?;
            self.eat(&[" = "])?;
            let cond = self.statement()?;
            self.eat(&[&inner])?;
            (guard, cond)
        } else {
            ("", "")
        };
        let old = self.temp(&["float "])?;
        self.eat(&[" = as_type<float>("])?;
        let sparse = bound && self.0.starts_with("dmsh_sparse_storage_load(");
        let mut page = "";
        let address = if bound {
            if sparse {
                self.eat(&["dmsh_sparse_storage_load(", guard, ", "])?;
                page = self.take(pattern!(r"^[^,\n]+, [^,\n]+"))?;
                self.eat(&[", "])?;
            }
            let select = sparse && self.0.starts_with("select(");
            if select {
                self.eat(&["select(0u, "])?;
            } else {
                self.eat(&[guard, " ? "])?;
            }
            let address = self.guarded_address(guard, select)?;
            if select {
                self.eat(&[", ", guard, ")"])?;
            } else {
                self.eat(&[" : 0u"])?;
            }
            if sparse {
                self.eat(&[")"])?;
            }
            self.eat(&[");\n"])?;
            address
        } else {
            let (line, tail) = self.0.split_once('\n')?;
            self.0 = tail;
            line.strip_suffix(");")?.to_owned()
        };
        let sum = self.temp(&[&inner, "float "])?;
        self.eat(&[" = "])?;
        let value = if self.0.starts_with("spvFAdd(") {
            self.eat(&["spvFAdd(", old, ", "])?;
            self.statement()?
                .strip_suffix(')')
                .filter(|s| !s.is_empty())?
        } else {
            self.eat(&[old, " + "])?;
            self.statement()?
        };
        let condition = if bound {
            let g = self.temp(&[&inner, "bool "])?;
            self.eat(&[" = ", cond, ";\n"])?;
            g
        } else {
            ""
        };
        let want = self.temp(&[&inner, "uint "])?;
        self.eat(&[" = as_type<uint>(", old, ");\n"])?;
        let new = if sparse {
            let temp = self.temp(&[&inner, "uint "])?;
            self.eat(&[" = as_type<uint>(", sum, ");\n"])?;
            temp.to_owned()
        } else {
            format!("as_type<uint>({sum})")
        };
        let add = format!("dm_atomic_add_f32((device atomic_float*)&{address}, {value});\n");
        let mut out = String::new();
        let result = if bound {
            let result = self.temp(&[&inner, "uint "])?;
            self.eat(&[";\n", &inner, "if (", condition, ")"])?;
            self.gap(&inner, sparse)?;
            self.eat(&["{"])?;
            self.gap(&body, sparse)?;
            let seen = self.exchange(&body, sparse, Some(condition), &address, want, &new)?;
            self.gap(&body, sparse)?;
            self.eat(&[result, " = ", seen, ";"])?;
            self.gap(&inner, sparse)?;
            self.eat(&["}"])?;
            self.gap(&inner, sparse)?;
            self.eat(&["else"])?;
            self.gap(&inner, sparse)?;
            self.eat(&["{"])?;
            self.gap(&body, sparse)?;
            out.push_str(&format!("{i}if ({cond})\n{i}{{\n{inner}{add}{i}}}\n"));
            if sparse {
                let addr = self.fallback(page, want, &new, result)?;
                out.push_str(&format!("{i}else\n{i}{{\n{inner}ulong {addr} = dmsh_sparse_storage_address({page});\n{inner}if ({addr} != 0ul) dm_atomic_add_f32(reinterpret_cast<device atomic_float*>({addr}), {value});\n{i}}}\n"));
            } else {
                self.eat(&[result, " = 0u;"])?;
            }
            self.gap(&inner, sparse)?;
            self.eat(&["}"])?;
            result
        } else {
            self.eat(&[&inner])?;
            out.push_str(i);
            out.push_str(&add);
            self.exchange(&inner, false, None, &format!("&{address}"), want, &new)?
        };
        let found = self.temp(&["\n", &inner, "uint "])?;
        self.eat(&[
            " = ",
            result,
            ";\n",
            &inner,
            again,
            " = int(",
            found,
            ") != as_type<int>(",
            old,
            ");\n",
            i,
            "} while (",
            again,
            ");\n",
        ])?;
        out.push_str(&format!("{i}bool {again} = false;\n"));
        Some(out)
    }
}

fn float_add<'a>(src: &'a str, helper: &str) -> Result<Cow<'a, str>> {
    let mut pos = 0;
    let mut out = String::new();
    for cap in pattern!(r"(?m)^( *)bool (_\d+);\n").captures_iter(src) {
        let m = cap.get(0).unwrap();
        if m.start() < pos {
            continue;
        }
        let mut rest = Loop(&src[m.end()..]);
        if let Some(text) = rest.rewrite(&cap[1], &cap[2]) {
            out.push_str(&src[pos..m.start()]);
            out.push_str(&text);
            pos = src.len() - rest.0.len();
        }
    }
    if pos == 0 {
        return Ok(src.into());
    }
    out.push_str(&src[pos..]);
    if !out.contains("#define DM_ATOMIC_ADD_F32") {
        out = insert_helper(out, helper, "float_add_msl", "dm_atomic_add_f32")?;
    }
    Ok(out.into())
}

fn word(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

// Parentheses around the ternary belong to it unless they delimit a call.
// Require both the value and its clamped index to use the same predicate.
fn select_rows<'a>(src: &'a str, re: &Regex, names: &HashSet<&str>) -> Cow<'a, str> {
    if names.is_empty() {
        return src.into();
    }
    let mut pos = 0;
    let mut out = String::new();
    for m in re.captures_iter(src) {
        if !names.contains(&m[1]) || m[1] != m[3] {
            continue;
        }
        let span = m.get(0).unwrap();
        let (mut start, mut end) = (span.start(), span.end());
        if src[..start].ends_with('(')
            && src[end..].starts_with(')')
            && !src[..start - 1].ends_with(|c| word(c) || c == '>')
        {
            start -= 1;
            end += 1;
        } else if src[end..].starts_with(|c| word(c) || c == '.') {
            continue;
        }
        out.push_str(&src[pos..start]);
        write!(out, "select({}, {}, {})", &m[4], &m[2], &m[1]).unwrap();
        pos = end;
    }
    if pos == 0 {
        return src.into();
    }
    out.push_str(&src[pos..]);
    out.into()
}

// Check the boundary before matching. A rejected "xbool" prefix must
// never consume a subsequent declaration on the same line.
fn guard_names<'a>(src: &'a str, declaration: &Regex, bank: &str) -> HashSet<&'a str> {
    let mut names = HashSet::new();
    let mut pos = 0;
    for (at, _) in src.match_indices("bool ") {
        if at < pos || src[..at].ends_with(word) {
            continue;
        }
        if let Some(m) = declaration.captures(&src[at..])
            && m.iter().skip(2).flatten().all(|b| b.as_str() == bank)
        {
            names.insert(m.get(1).unwrap().as_str());
            pos = at + m.get(0).unwrap().end();
        }
    }
    names
}

fn select_guards<'a>(src: &'a str, cb: &str, sb: &str) -> Result<Cow<'a, str>> {
    let uniform_guard = pattern!(
        r"^bool (_\d+) = [^;\n]* < \(\(\*spvDescriptorSet0\.[a-z]+_c(\d+)\)\._m0\[\d\]\.[xyzw] >> [24]u\);"
    );
    let uniform = guard_names(src, uniform_guard, cb);
    let storage_guard = pattern!(concat!(
        r"^bool (_\d+) = \(uint\(_\d+\) \+ \(\*spvDescriptorSet0\.[a-z]+_c(\d+)\)\._m0\[\d+\]\.[xyzw]\) < ",
        r"\(\*spvDescriptorSet0\.[a-z]+_c(\d+)\)\._m0\[\d+\]\.[xyzw];"
    ));
    let storage = guard_names(src, storage_guard, sb);
    let mut out = select_rows(
        src,
        pattern!(
            r"(_\d+) \? (\(\*spvDescriptorSet0\.[a-z]+_c\d+\)\._m0\[(_\d+) \? [^\]\n]+ : 0\](?:\[[^\]\n]+\]|\.[xyzw])) : (0(?:\.0|u)?)"
        ),
        &uniform,
    );
    if let Cow::Owned(next) = select_rows(
        &out,
        pattern!(
            r"(_\d+) \? (\(\*spvDescriptorSet0\.[a-z]+_s\d+\)\._m0\[(_\d+) \? [^\]\n]+ : 0\]) : (0(?:\.0|u)?)"
        ),
        &storage,
    ) {
        out = Cow::Owned(next);
    }
    let left =
        pattern!(r"\(\(\*spvDescriptorSet0\.[a-z]+_c(\d+)\)\._m0\[\d\]\.[xyzw] >> [24]u\)\) \?")
            .captures_iter(&out)
            .find(|m| &m[1] == cb)
            .or_else(|| {
                if uniform.is_empty() && storage.is_empty() {
                    return None;
                }
                pattern!(r"(_\d+) \?").captures_iter(&out).find(|m| {
                    (uniform.contains(&m[1]) || storage.contains(&m[1]))
                        && !out[..m.get(0).unwrap().start()].ends_with(|c| c == '[' || word(c))
                })
            });
    if let Some(m) = left {
        let span = m.get(0).unwrap();
        let before = out[..span.start()].rsplit('\n').next().unwrap();
        let after: String = out[span.end()..]
            .chars()
            .take(100)
            .take_while(|&c| c != '\n')
            .collect();
        let excerpt = format!("{before}{}{after}", span.as_str())
            .trim()
            .chars()
            .take(160)
            .collect::<String>();
        bail!("a bounded uniform or storage read is not written as a select: {excerpt}");
    }
    Ok(out)
}

fn uniform_extent(m: &Captures, proof: &Value) -> Option<(u64, u64)> {
    if m[4] != m[7] || proof[0] != m[5] || proof[1] != m[2] {
        return None;
    }
    let row = proof[2].as_u64()?;
    let component = proof[3].as_str()?;
    let lo = proof[4].as_u64()?;
    let hi = proof[5].as_u64()?;
    if row > 3 || component.len() != 1 || lo > hi || hi >= 4096 {
        return None;
    }
    let bank = 3 + 4 * row + "xyzw".find(component)? as u64;
    (bank <= 16 && m[3].parse::<u64>().ok()? == bank).then_some((bank, 16 * (hi + 1)))
}

// c1_guard supplies signed, overflow-aware intervals from each function's
// definitions. Only the matching stage, bank, index and predicate can use
// that proof. A surviving use of a predicate keeps its declaration alive.
pub(crate) fn bounded_reads(src: &str, facts: &Value) -> Result<Value> {
    let mut facts = facts
        .as_array()
        .context("Missing uniform intervals")?
        .iter();
    let mut extra = BTreeMap::<u64, u64>::new();
    let mut out = String::new();
    let mut pos = 0;
    for body in body_pattern().find_iter(src) {
        let defs = facts
            .next()
            .and_then(Value::as_object)
            .context("Missing function intervals")?;
        if defs.is_empty() {
            continue;
        }
        let mut used = HashSet::new();
        let read = pattern!(
            r"select\(0(?:\.0|u)?, (\(\*spvDescriptorSet0\.([a-z]+)_c(\d+)\)\._m0)\[(_\d+) \? (_\d+) : 0\](\[[^\]\n]+\]|\.[xyzw]), (_\d+)\)"
        );
        let result = read.replace_all(body.as_str(), |m: &Captures| {
            if let Some(p) = defs.get(&m[4])
                && let Some((bank, extent)) = uniform_extent(m, p)
            {
                used.insert(m[4].to_owned());
                let bytes = extra.entry(bank).or_default();
                *bytes = (*bytes).max(extent);
                return format!("{}[{}]{}", &m[1], &m[5], &m[6]);
            }
            m[0].to_owned()
        });
        if used.is_empty() {
            continue;
        }
        let mut counts = HashMap::new();
        for m in pattern!(r"\b_\d+\b").find_iter(&result) {
            *counts.entry(m.as_str()).or_insert(0usize) += 1;
        }
        out.push_str(&src[pos..body.start()]);
        let cleaned = pattern!(r"(?m)^[ \t]*bool (_\d+) = uint\([^\n]+;\n").replace_all(
            &result,
            |m: &Captures| {
                if used.contains(&m[1]) && counts.get(&m[1]) == Some(&1) {
                    String::new()
                } else {
                    m[0].to_owned()
                }
            },
        );
        out.push_str(&cleaned);
        pos = body.end();
    }
    ensure!(facts.next().is_none(), "Unexpected function intervals");
    if pos == 0 {
        return Ok(Value::Null);
    }
    out.push_str(&src[pos..]);
    Ok(json!([out, extra]))
}

fn sb_fits<'a>(src: &'a str, sb: &str, helper: &str) -> Result<Cow<'a, str>> {
    if src.contains("dm_sb_fits_mask") {
        return Ok(src.into());
    }
    let tests = pattern!(
        r" < (?:\(\*spvDescriptorSet0\.[a-z]+_c(\d+)\)|\b[a-z]+_c(\d+))\._m0\[\d+\]\.[xyzw]"
    )
    .captures_iter(src)
    .filter(|m| m.get(1).or(m.get(2)).unwrap().as_str() == sb)
    .count();
    if tests == 0 {
        return Ok(src.into());
    }
    let mut seen = 0;
    let test = pattern!(concat!(
        r"(?:\(uint\([^()\n]+\) \+ (?:\(\*spvDescriptorSet0\.[a-z]+_c(\d+)\)|\b[a-z]+_c(\d+))\._m0\[\d+\]\.[xyzw]\)",
        r"|_\d+ \+ (?:\(\*spvDescriptorSet0\.[a-z]+_c(\d+)\)|\b[a-z]+_c(\d+))\._m0\[\d+\]\.[xyzw])",
        r" < (?:\(\*spvDescriptorSet0\.[a-z]+_c(\d+)\)|\b[a-z]+_c(\d+))\._m0\[(\d+)\]\.([yw])"
    ));
    let out = test.replace_all(src, |m: &Captures| {
        if m.iter()
            .skip(1)
            .take(6)
            .flatten()
            .any(|bank| bank.as_str() != sb)
        {
            return m[0].to_owned();
        }
        seen += 1;
        let row = m[7].parse::<u64>().unwrap_or(u64::MAX).min(16);
        let bit = 1u32 << (row * 2 + u64::from(&m[8] == "w")).min(31);
        format!("(((dm_sb_fits_mask & 0x{bit:x}u) != 0u) || {})", &m[0])
    });
    ensure!(
        seen == tests,
        "storage bounds specialization: {} of {tests} length-table tests not in a recognized form",
        tests - seen
    );
    Ok(insert_helper(
        out.into_owned(),
        helper,
        "storage bounds specialization",
        "dm_sb_fits",
    )?
    .into())
}

fn literal_boundary(c: char) -> bool {
    c == '.' || word(c)
}

fn comparison(before: &str, after: &str) -> bool {
    if !before.ends_with(literal_boundary)
        && let Some(m) = pattern!(r"^ [!=]= -?\d+u?").find(after)
        && !after[m.end()..].starts_with(literal_boundary)
    {
        return true;
    }
    if !before.ends_with("== ") && !before.ends_with("!= ") {
        return false;
    }
    // The original scanner looks back up to 16 characters for a left literal.
    let start = before.char_indices().rev().nth(15).map_or(0, |(i, _)| i);
    if let Some(m) = pattern!(r"\d+u? [!=]= $").find(&before[start..]) {
        return !before[..start + m.start()].ends_with(literal_boundary);
    }
    false
}

fn bit_mask(before: &str, after: &str) -> u8 {
    // Bound the left search even for very long shaders.
    if before.ends_with(" & ") {
        let start = before.char_indices().rev().nth(5).map_or(0, |(i, _)| i);
        if let Some(m) = pattern!(r"(5|10)u? & $").captures(&before[start..])
            && !before[..start + m.get(0).unwrap().start()].ends_with(literal_boundary)
        {
            return if &m[1] == "5" { 1 } else { 2 };
        }
    }
    if let Some(m) = pattern!(r"^ & (5|10)u?").captures(after)
        && !after[m.get(0).unwrap().end()..].starts_with(literal_boundary)
    {
        return if &m[1] == "5" { 1 } else { 2 };
    }
    0
}

fn uniform_tests<'a>(src: &'a str, helper: &str) -> Result<Cow<'a, str>> {
    // A single scan collects both constant-test chains and the 5/10 masks
    // of a 4-bit reversal. Each selected word is substituted only once.
    let masks = src.contains(" & 5") || src.contains("5 & ");
    let mut stats = HashMap::new();
    let mut reads = Vec::new();
    let casts = pattern!(
        r"as_type<(u?int)>\((\(\*spvDescriptorSet0\.[a-z]+_c(?:[3-9]|\d\d)\)\._m0\[\d+\])\.([xyzw])\)"
    );
    for cap in casts.captures_iter(src) {
        let m = cap.get(0).unwrap();
        let (before, after) = (&src[..m.start()], &src[m.end()..]);
        let test = comparison(before, after);
        let mask = if masks { bit_mask(before, after) } else { 0 };
        if !test && mask == 0 {
            continue;
        }
        let word = (cap.get(2).unwrap().as_str(), cap.get(3).unwrap().as_str());
        let stat = stats.entry(word).or_insert((0usize, 0u8));
        stat.0 += usize::from(test);
        stat.1 |= mask;
        reads.push((m, cap.get(1).unwrap().as_str(), word, test, mask));
    }
    let mut pos = 0;
    let mut out = String::new();
    for (m, ty, word, test, mask) in reads {
        let (count, bits) = stats[&word];
        if (test && count > 1) || (mask != 0 && bits == 3) {
            out.push_str(&src[pos..m.start()]);
            write!(
                out,
                "as_type<{ty}>(dm_uword({}, {}))",
                word.0,
                "xyzw".find(word.1).unwrap()
            )?;
            pos = m.end();
        }
    }
    if pos == 0 {
        return Ok(src.into());
    }
    out.push_str(&src[pos..]);
    if !out.contains("DM_UWORD") {
        out = insert_helper(out, helper, "uniform tests", "dm_uword")?;
    }
    Ok(out.into())
}

pub(crate) fn run(action: &str, args: &Value) -> Result<Value> {
    let src = field(args, "msl")?;
    let base = || args["base"].as_u64().context("Missing vertex base");
    let helper = || field(args, "helper");
    let out = match action {
        "precise" => pattern!(r"\bfast::(min|max|clamp)\(").replace_all(src, "precise::$1("),
        "per_vertex" | "per_vertex_locs" => {
            return per_vertex(src, base()?, action == "per_vertex_locs");
        }
        "per_vertex_prim" => return per_vertex_prim(src, base()?),
        "bit0_operand" => return Ok(Value::Bool(bit0_operand(src))),
        "bit0_mask" => bit0_mask(src),
        "tg_fence" => tg_fence(src, helper()?)?,
        "ldsm_barriers" => src
            .replace("simdgroup_barrier(mem_flags::mem_threadgroup)", helper()?)
            .into(),
        "float_add_msl" => float_add(src, helper()?)?,
        "mul_extended" => mul_extended(src)?,
        "select_guards" => select_guards(src, field(args, "cb")?, field(args, "sb")?)?,
        "bounded_uniform_reads" => return bounded_reads(src, &args["facts"]),
        "sb_fits" => sb_fits(src, field(args, "sb")?, helper()?)?,
        "uniform_tests" => uniform_tests(src, helper()?)?,
        _ => bail!("Unknown shader rewrite {action}"),
    };
    Ok(if out == src {
        Value::Null
    } else {
        Value::String(out.into_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vertex_locations_round_trip() -> Result<()> {
        let src =
            "\nstruct main0_in\n{\n    float4 dm_pv3_2 [[user(locn75), flat]];\n};\nin.dm_pv3_2";
        let direct = per_vertex(src, 64, false)?;
        let direct = direct.as_str().unwrap();
        assert!(direct.ends_with("in.dm_pv3.get(vertex_index::third)"));
        let primitive = per_vertex_prim(direct, 64)?;
        assert_eq!(primitive[1], json!([3]));
        let expanded = primitive[0].as_str().unwrap();
        assert!(expanded.ends_with("in.dm_pv3_2"));
        assert_eq!(per_vertex(expanded, 64, false)?, direct);
        assert!(per_vertex(src, 65, false).is_err());
        Ok(())
    }

    #[test]
    fn bounds_proofs_are_local_to_the_function() -> Result<()> {
        let line = "select(0.0, (*spvDescriptorSet0.cp_c4)._m0[_20 ? _10 : 0].x, _20)";
        let source = format!("{{\n{line}\n}}\n").repeat(4);
        let proofs = json!([
            {"_20":["_10","cp",0,"y",0,4095]},
            {"_20":["_10","cp",0,"y",0,4096]},
            {"_20":["_10","cp",0,"y",-1,1]},
            {"_20":["_10","fp",0,"y",0,4095]}
        ]);
        let out = bounded_reads(&source, &proofs)?;
        assert_eq!(out[1], json!({"4":65536}));
        assert_eq!(out[0].as_str().unwrap().matches(line).count(), 3);
        assert!(bounded_reads(&source, &json!([{}])).is_err());
        Ok(())
    }

    #[test]
    fn unknown_actions_and_unclosed_fences_fail() {
        assert!(run("other", &json!({"msl":""})).is_err());
        assert!(
            run(
                "tg_fence",
                &json!({"msl":"void dmsh_tg_fence() { { }", "helper":"f();"})
            )
            .is_err()
        );
    }
}
