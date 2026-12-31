//! Metal compiler workarounds after KosmicKrisp (Mesa, MIT), KK3 and KK9.
//! The MSL is SPIRV-Cross output. Keep the pinned parser's narrow grammar
//! and reject ballots that cannot be covered by its function boundaries.
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::{borrow::Cow, collections::HashMap, fmt::Write, sync::LazyLock};

const MARK: &str = "// dmsh_metalwa:";
const LANE: &str = "gl_SubgroupInvocationID";

macro_rules! pattern {
    ($name:ident, $source:literal) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($source).unwrap());
    };
}
pattern!(
    SUBGROUP,
    r"\b(?:simd_\w+|quad_\w+|spvSubgroup\w+|dm_mwa_ballot)\s*\("
);
pattern!(VERTEX, r"(?m)^(?:\[\[[^\]]*\]\]\s*)*vertex\s");
pattern!(
    ENTRY,
    r"^(?:\[\[[^\]]*\]\]\s*)*(?:kernel|fragment|vertex)\b|^\[\[(?:mesh|object)\]\]\b"
);
pattern!(ATTR, r"__attribute__\s*\(\((?:[^()]|\([^()]*\))*\)\)");
pattern!(LEADING, r"^(?:\[\[[^\]]*\]\]\s*)+");
pattern!(HEAD, r"^(?:template\s*<[^>]*>\s*)?([^()]*?)\b(\w+)\s*\(");
pattern!(LANE_ATTR, r"\b(\w+)\s*\[\[thread_index_in_simdgroup\]\]");
pattern!(LANE_NAME, r"\bgl_SubgroupInvocationID\b");
pattern!(CALL, r"(\w+)\s*\(");
pattern!(BALLOT, r"\bspvSubgroupBallot\s*\(");
pattern!(COMMENT, r"(?s)//[^\n]*|/\*.*?\*/");
pattern!(
    CONTROL,
    r"\b(?:for|while|switch)\s*\(|\bdo\b|[{};]|\bbreak\s*;"
);

fn close(text: &str, open: usize) -> Result<usize> {
    let mut depth = 0usize;
    for (i, &byte) in text.as_bytes().iter().enumerate().skip(open) {
        match byte {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Ok(i);
                }
            }
            _ => (),
        }
    }
    bail!("unbalanced parentheses")
}

fn helper(name: &str) -> bool {
    name.starts_with("spv") || name.starts_with("dm_mwa")
}

struct Function {
    sig: usize,
    end: usize,
    name: String,
    params: String,
    entry: bool,
}

impl Function {
    fn parse(lines: &[&str], sig: usize) -> Option<Self> {
        let line = lines[sig].trim();
        let stripped = ATTR.replace_all(line, " ");
        let text = LEADING.replace(&stripped, "");
        let (head, [qualifiers, name]) = HEAD.captures(&text)?.extract();
        if qualifiers.trim().is_empty()
            || matches!(name, "if" | "for" | "while" | "switch" | "return")
        {
            return None;
        }
        let j = close(&text, head.len() - 1).ok()?;
        if !text[j + 1..].trim().is_empty() {
            return None;
        }
        let end = (sig + 2..lines.len())
            .find(|&k| lines[k] == "}")
            .unwrap_or(lines.len());
        Some(Self {
            sig,
            end,
            name: name.to_owned(),
            params: text[head.len()..j].to_owned(),
            entry: ENTRY.is_match(line) || (sig > 0 && ENTRY.is_match(lines[sig - 1].trim())),
        })
    }

    fn lane(&self) -> Option<&str> {
        if self.entry
            && let Some(m) = LANE_ATTR.captures(&self.params)
        {
            return m.get(1).map(|v| v.as_str());
        }
        LANE_NAME.is_match(&self.params).then_some(LANE)
    }
}

fn functions(lines: &[&str]) -> Vec<Function> {
    let mut out = Vec::new();
    let mut i = 1;
    while i < lines.len() {
        if lines[i] == "{"
            && lines[i - 1].trim_end().ends_with(')')
            && let Some(f) = Function::parse(lines, i - 1)
        {
            i = f.end;
            out.push(f);
        }
        i += 1;
    }
    out
}

fn ballots(body: &str, lane: &str) -> Result<(Option<String>, usize)> {
    let mut output = String::new();
    let mut cursor = 0;
    let mut count = 0;
    while let Some(m) = BALLOT.find_at(body, cursor) {
        let j = close(body, m.end() - 1)?;
        output.push_str(&body[cursor..m.start()]);
        write!(output, "dm_mwa_ballot({}, {lane})", &body[m.end()..j])?;
        cursor = j + 1;
        count += 1;
    }
    if count == 0 {
        return Ok((None, 0));
    }
    output.push_str(&body[cursor..]);
    Ok((Some(output), count))
}

#[derive(Clone, Copy, PartialEq)]
enum Block {
    Loop,
    Switch,
    Other,
}

fn mask_comments(body: &str) -> Cow<'_, str> {
    // Keep byte offsets even when a comment contains multibyte text.
    COMMENT.replace_all(body, |m: &regex::Captures<'_>| {
        m[0].bytes()
            .map(|c| if c == b'\n' { '\n' } else { ' ' })
            .collect::<String>()
    })
}

fn guard_breaks(body: &str) -> Result<(Option<String>, usize)> {
    let masked = mask_comments(body);
    let mut blocks = Vec::new();
    let mut pending = Block::Other;
    let (mut pos, mut copied, mut count) = (0, 0, 0);
    let mut out = String::new();
    while let Some(m) = CONTROL.find_at(&masked, pos) {
        pos = m.end();
        match m.as_str() {
            "do" => {
                if !masked[pos..]
                    .trim_start()
                    .starts_with(|c: char| c == '_' || c.is_alphanumeric())
                {
                    pending = Block::Loop;
                }
            }
            "{" => blocks.push(std::mem::replace(&mut pending, Block::Other)),
            "}" => {
                blocks.pop();
                pending = Block::Other;
            }
            ";" => pending = Block::Other,
            tok if tok.starts_with("break") => {
                let in_loop = pending == Block::Loop
                    || blocks.iter().rev().find(|&&b| b != Block::Other) == Some(&Block::Loop);
                pending = Block::Other;
                if !in_loop {
                    continue;
                }
                let prefix = body[..m.start()].rsplit('\n').next().unwrap_or_default();
                let suffix = masked[pos..].split('\n').next().unwrap_or_default();
                out.push_str(&body[copied..m.start()]);
                out.push_str(if prefix.trim().is_empty() && suffix.trim().is_empty() {
                    "if ((ulong)simd_active_threads_mask()) break;   // KK_WORKAROUND_9"
                } else {
                    "{ if ((ulong)simd_active_threads_mask()) break; }"
                });
                copied = pos;
                count += 1;
            }
            tok => {
                pos = close(&masked, pos - 1)? + 1;
                pending = if tok.starts_with("switch") {
                    Block::Switch
                } else {
                    Block::Loop
                };
            }
        }
    }
    if count == 0 {
        return Ok((None, 0));
    }
    out.push_str(&body[copied..]);
    Ok((Some(out), count))
}

// Build reverse edges once instead of testing every pair of functions with
// a dynamically compiled regex. A subgroup call affects every caller. Lane
// parameters propagate only as far as an existing parameter or entry point.
struct Graph<'a> {
    names: HashMap<&'a str, usize>,
    callers: Vec<Vec<usize>>,
}

impl<'a> Graph<'a> {
    fn new(fns: &'a [Function], bodies: &[String]) -> Result<Self> {
        let mut names = HashMap::new();
        for (i, f) in fns.iter().enumerate() {
            ensure!(
                names.insert(f.name.as_str(), i).is_none() || helper(&f.name),
                "dmsh_metalwa: two functions of one name (overloads are not handled)"
            );
        }
        let mut callers = vec![Vec::new(); fns.len()];
        for (caller, f) in fns.iter().enumerate() {
            // Only SPIRV-Cross helpers can be overloaded. The pinned pass
            // resolves those names to the final definition.
            let body = &bodies[names[f.name.as_str()]];
            for call in CALL.captures_iter(body) {
                if let Some(&k) = names.get(&call[1])
                    && k != caller
                    && callers[k].last() != Some(&caller)
                {
                    callers[k].push(caller);
                }
            }
        }
        Ok(Self { names, callers })
    }

    fn index(&self, f: &Function) -> usize {
        self.names[f.name.as_str()]
    }

    fn propagate(&self, active: &mut [bool], stop: impl Fn(usize) -> bool) {
        let mut todo: Vec<_> = (0..active.len()).filter(|&i| active[i]).collect();
        while let Some(i) = todo.pop() {
            if stop(i) {
                continue;
            }
            for &caller in &self.callers[i] {
                if !active[caller] {
                    active[caller] = true;
                    todo.push(caller);
                }
            }
        }
    }

    // Resolve nested calls iteratively. A helper can be called inside
    // another helper's arguments, including a second call to the same one.
    fn pass_lane(
        &self,
        body: &str,
        lane: &str,
        required: &[bool],
        caller: usize,
    ) -> Result<Option<String>> {
        let mut args = CALL
            .captures_iter(body)
            .filter_map(|m| {
                let &i = self.names.get(&m[1])?;
                (required[i] && i != caller).then(|| m.get(0).unwrap().end() - 1)
            })
            .peekable();
        let Some(&start) = args.peek() else {
            return Ok(None);
        };
        let mut stack = Vec::new();
        let mut copied = 0;
        let mut out = String::with_capacity(body.len());
        for (i, byte) in body.bytes().enumerate().skip(start) {
            if byte == b'(' {
                stack.push(args.next_if_eq(&i));
            } else if byte == b')'
                && let Some(Some(open)) = stack.pop()
            {
                out.push_str(&body[copied..i]);
                if !body[open + 1..i].trim().is_empty() {
                    out.push_str(", ");
                }
                out.push_str(lane);
                copied = i;
            }
        }
        ensure!(!stack.iter().any(Option::is_some), "unbalanced parentheses");
        out.push_str(&body[copied..]);
        Ok(Some(out))
    }
}

fn header(kk3: bool, kk9: bool, gate: &str, fc: u64) -> String {
    let mut out = format!("\n{MARK}");
    if kk3 {
        out.push_str(" KK3");
    }
    if kk9 {
        out.push_str(" KK9");
    }
    out.push_str(" (Metal compiler workarounds after KosmicKrisp, Mesa, MIT: docs/drivers/kosmickrisp/workarounds.rst)\n");
    if !kk3 {
        return out;
    }
    // The GPU backend is selected at run time. Keep the host's opt-in
    // constant and force inlining even when offline compilation uses -O1.
    if gate != "static" {
        writeln!(out, "constant bool dm_mwa3_fc [[function_constant({fc})]];   // opt-in KK3 ballot rewrite (default false; DM_NVN_METALWA=1 enables it)").unwrap();
    }
    out.push_str("// KK_WORKAROUND_3 (KosmicKrisp lower_ballot): a ballot as simd_or of the lane bit, shifted from the predicate (no select feeding the reduction)\n");
    out.push_str("static inline __attribute__((always_inline)) uint4 dm_mwa_ballot(bool value, uint lane)\n{\n");
    if gate == "static" {
        out.push_str("    return uint4(simd_or(uint(value) << lane), 0u, 0u, 0u);\n");
    } else {
        out.push_str("    if (is_function_constant_defined(dm_mwa3_fc) && dm_mwa3_fc) return uint4(simd_or(uint(value) << lane), 0u, 0u, 0u);\n");
        out.push_str("    simd_vote vote = simd_ballot(value);\n");
        out.push_str("    return uint4(as_type<uint2>((simd_vote::vote_t)vote), 0u, 0u);\n");
    }
    out.push_str("}\n");
    out
}

#[derive(Default)]
struct Rewrites {
    source: Option<String>,
    ballots: usize,
    breaks: usize,
}

fn apply(msl: &str, enable: &[Value], gate: &str, fc: u64) -> Result<Rewrites> {
    let mut out = Rewrites::default();
    if enable.is_empty() || msl.contains(MARK) || VERTEX.is_match(msl) || !SUBGROUP.is_match(msl) {
        return Ok(out);
    }
    let lines: Vec<_> = msl.split('\n').collect();
    let fns = functions(&lines);
    let bodies: Vec<_> = fns
        .iter()
        .map(|f| lines[f.sig + 2..f.end].join("\n"))
        .collect();
    let graph = Graph::new(&fns, &bodies)?;
    let kk3 = enable.iter().any(|n| n == 3);
    let kk9 = enable.iter().any(|n| n == 9);
    let mut subgroup: Vec<_> = fns
        .iter()
        .map(|f| {
            kk9 && (f.name.starts_with("spvSubgroup") || SUBGROUP.is_match(&bodies[graph.index(f)]))
        })
        .collect();
    graph.propagate(&mut subgroup, |_| false);

    let lanes: Vec<_> = fns.iter().map(Function::lane).collect();
    let mut needs_lane = vec![false; fns.len()];
    let mut edits = vec![None; fns.len()];
    for (i, f) in fns.iter().enumerate() {
        if helper(&f.name) {
            continue;
        }
        if kk3 {
            let (body, count) = ballots(&bodies[i], lanes[i].unwrap_or(LANE))?;
            if count > 0 {
                edits[i] = body;
                out.ballots += count;
                needs_lane[i] = lanes[i].is_none();
            }
        }
        if subgroup[i] {
            let (body, count) = guard_breaks(edits[i].as_deref().unwrap_or(&bodies[i]))?;
            if count > 0 {
                edits[i] = body;
                out.breaks += count;
            }
        }
    }
    if kk3 {
        // Count literal calls outside the standard ballot declaration and
        // SPIRV-Cross helpers. Fail closed even for unparsed signatures.
        let mut missed = lines
            .iter()
            .filter(|&&l| l != "inline uint4 spvSubgroupBallot(bool value)")
            .map(|l| l.matches("spvSubgroupBallot(").count() as i64)
            .sum::<i64>()
            - out.ballots as i64;
        for f in fns.iter().filter(|f| helper(&f.name)) {
            missed -= bodies[graph.index(f)].matches("spvSubgroupBallot(").count() as i64;
        }
        ensure!(
            missed == 0,
            "dmsh_metalwa: {missed} ballot call(s) outside the functions it parses"
        );
    }
    if out.ballots == 0 && out.breaks == 0 {
        return Ok(out);
    }

    graph.propagate(&mut needs_lane, |i| fns[i].entry || lanes[i].is_some());
    let mut by_value = vec![false; fns.len()];
    let mut signatures = vec![None; fns.len()];
    for (i, f) in fns.iter().enumerate() {
        if !needs_lane[i] || lanes[i].is_some() || graph.index(f) != i {
            continue;
        }
        let name = &f.name;
        ensure!(
            !f.entry || !LANE_NAME.is_match(&bodies[i]),
            "dmsh_metalwa: entry point {name} names {LANE} in its body"
        );
        let sig = lines[f.sig]
            .trim_end()
            .strip_suffix(')')
            .context("Invalid Metal function")?;
        let sep = if f.params.trim().is_empty() { "" } else { ", " };
        let attr = if f.entry {
            " [[thread_index_in_simdgroup]]"
        } else {
            ""
        };
        signatures[i] = Some(format!("{sig}{sep}uint {LANE}{attr})"));
        by_value[i] = !f.entry;
    }
    if by_value.contains(&true) {
        for (i, f) in fns.iter().enumerate() {
            let body = edits[i].as_deref().unwrap_or(&bodies[graph.index(f)]);
            if let Some(updated) = graph.pass_lane(body, lanes[i].unwrap_or(LANE), &by_value, i)? {
                edits[i] = Some(updated);
            }
        }
    }
    let mut merged = Vec::with_capacity(lines.len());
    let mut cursor = 0;
    for (i, f) in fns.iter().enumerate() {
        if let Some(sig) = signatures[i].as_deref() {
            merged.extend_from_slice(&lines[cursor..f.sig]);
            merged.push(sig);
            cursor = f.sig + 1;
        }
        if let Some(body) = edits[i].as_deref() {
            merged.extend_from_slice(&lines[cursor..f.sig + 2]);
            merged.push(body);
            cursor = f.end;
        }
    }
    merged.extend_from_slice(&lines[cursor..]);
    let mut source = merged.join("\n");
    let anchor = "using namespace metal;\n";
    let pos = source
        .match_indices(anchor)
        .find(|&(i, _)| i == 0 || source.as_bytes()[i - 1] == b'\n')
        .context("dmsh_metalwa: no `using namespace metal;`")?
        .0;
    source.insert_str(
        pos + anchor.len(),
        &header(out.ballots > 0, out.breaks > 0, gate, fc),
    );
    out.source = Some(source);
    Ok(out)
}

pub(crate) fn run(action: &str, req: &Value) -> Result<Value> {
    let text = |name: &str| {
        req[name]
            .as_str()
            .with_context(|| format!("Missing Metal workaround field {name}"))
    };
    match action {
        "helper" => Ok(json!(helper(text("name")?))),
        "functions" => {
            let lines: Vec<_> = text("msl")?.split('\n').collect();
            Ok(Value::Array(
                functions(&lines)
                    .iter()
                    .map(|f| json!([f.sig, f.sig + 1, f.end, f.name, f.params, f.entry]))
                    .collect(),
            ))
        }
        "apply" => {
            let enable = req["enable"]
                .as_array()
                .context("Missing Metal workarounds")?;
            let fc = req["fc"]
                .as_u64()
                .context("Invalid Metal function constant")?;
            let result = apply(text("msl")?, enable, text("gate")?, fc)?;
            let counts: Vec<_> = enable
                .iter()
                .map(|n| match n.as_u64() {
                    Some(3) => result.ballots,
                    Some(9) => result.breaks,
                    _ => 0,
                })
                .collect();
            Ok(json!([result.source, counts]))
        }
        _ => bail!("Unknown Metal workaround action {action}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_lane_and_nested_calls() {
        let src = "using namespace metal;\nuint f(uint x)\n{\n    return spvSubgroupBallot(x != 0u).x;\n}\nkernel void k(uint id [[thread_index_in_simdgroup]])\n{\n    uint x = f(f(id));\n}\n";
        let out = apply(src, &[json!(3)], "fc", 42).unwrap().source.unwrap();
        assert!(out.contains("function_constant(42)"));
        assert!(out.contains("uint f(uint x, uint gl_SubgroupInvocationID)"));
        assert!(out.contains("uint x = f(f(id, id), id);"));
        assert!(apply(&out, &[json!(3)], "fc", 42).unwrap().source.is_none());
    }

    #[test]
    fn guarded_breaks_ignore_switches_and_comments() {
        let body = "while (x) { switch (y) { case 1: break; }\n /* break; */\n break; // end\n }";
        let (out, count) = guard_breaks(body).unwrap();
        let out = out.unwrap();
        assert_eq!(count, 1);
        assert!(out.contains("case 1: break;"));
        assert!(out.contains("KK_WORKAROUND_9 // end"));
        assert!(guard_breaks("while (x { y(); }").is_err());
    }

    #[test]
    fn refuses_unparsed_ballots() {
        let err = apply(
            "kernel void k() { spvSubgroupBallot(x); }",
            &[json!(3)],
            "static",
            0,
        )
        .err()
        .unwrap();
        assert_eq!(
            err.to_string(),
            "dmsh_metalwa: 1 ballot call(s) outside the functions it parses"
        );
    }
}
