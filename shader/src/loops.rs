//! Compute loop containment for SPIRV-Cross MSL. A loop that reaches a
//! barrier must give every lane the same budget, even through helper calls.
//! Only omit a check when the proven iteration count cannot reach a poll.
use crate::{extent, side::close};
use anyhow::{Context, Result, bail, ensure};
use regex::{Captures, Regex};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

macro_rules! re {
    ($pattern:literal) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).unwrap());
        &*RE
    }};
}

// Unlike entry parameter parsing, only angle brackets protect commas, and
// empty fields matter to the HMMA argument positions.
fn params(text: &str) -> Vec<&str> {
    let mut out = vec![];
    let (mut depth, mut start) = (0i64, 0);
    for (i, ch) in text.match_indices(['<', '>', ',']) {
        match ch {
            "<" => depth += 1,
            ">" => depth -= 1,
            _ if depth == 0 => {
                out.push(text[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    if depth == 0 {
        out.push(text[start..].trim());
    }
    out
}

fn block_end(src: &str, start: usize) -> Result<usize> {
    let mut depth = 0i64;
    if let Some(tail) = src.get(start..) {
        for (i, brace) in tail.match_indices(['{', '}']) {
            depth += if brace == "{" { 1 } else { -1 };
            if depth == 0 {
                return Ok(start + i);
            }
        }
    }
    bail!("dmsh_hmma16816_f16: block not closed")
}

fn loop_pattern() -> &'static Regex {
    re!(r"\b(for|while)\s*\(")
}

// Keep all byte offsets, including those after UTF-8 text in comments.
fn mask(text: &str) -> Cow<'_, str> {
    re!(r#"(?s)//[^\n]*|/\*.*?\*/|"(?:\\.|[^"\\])*""#).replace_all(text, |m: &Captures<'_>| {
        m[0].bytes()
            .map(|b| if b == b'\n' { '\n' } else { ' ' })
            .collect::<String>()
    })
}

fn statements(block: &str) -> Vec<&str> {
    let body = &block[1..block.len() - 1];
    let (mut start, mut depth) = (0, 0i64);
    let mut out = vec![];
    for (i, ch) in body.match_indices(['{', '}', ';']) {
        match ch {
            "{" => depth += 1,
            "}" => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            out.push(body[start..=i].trim());
            start = i + 1;
        }
    }
    out
}

fn writes(text: &str, iv: &str) -> usize {
    re!(r"\b(\w+)[ \t]*(?:<<|>>|[-+*/%&|^])?=")
        .captures_iter(text)
        .filter(|m| &m[1] == iv && !text[m.get(0).unwrap().end()..].starts_with('='))
        .count()
}

fn escaped_or_changed(text: &str, iv: &str) -> bool {
    re!(r"(?:\+\+|--|&)[ \t]*(\w+)\b")
        .captures_iter(text)
        .chain(re!(r"\b(\w+)[ \t]*(?:\+\+|--)").captures_iter(text))
        .any(|m| &m[1] == iv)
}

// An induction variable in a do loop must have one literal initialization
// and exactly one assignment in the body. Reject aliases and side effects.
fn initial(before: &str, inside: &str, iv: &str) -> Option<u32> {
    if writes(inside, iv) != 1 || escaped_or_changed(inside, iv) {
        return None;
    }
    let mut inits = re!(r"\bu?int[ \t]+(\w+)[ \t]*=[ \t]*(\d+)u?;")
        .captures_iter(before)
        .filter(|m| &m[1] == iv);
    let init = inits.next()?;
    if inits.next().is_some() || writes(&before[init.get(0)?.end()..], iv) != 0 {
        return None;
    }
    init[2].parse().ok()
}

fn operand<'a>(m: &Captures<'a>, i: usize) -> &'a str {
    m.get(i).or_else(|| m.get(i + 1)).unwrap().as_str()
}

#[derive(Clone, Copy)]
enum Decl<'a> {
    Compare(&'a str, &'a str, &'a str),
    Add(&'a str, u32),
    Copy(&'a str),
}

struct Bounds<F> {
    poll: u32,
    upper: F,
}

impl<F: FnMut(&str) -> Option<i128>> Bounds<F> {
    fn iterations(&mut self, start: u32, step: u32, bound: &str, inclusive: bool) -> Option<u32> {
        if start >= self.poll || step == 0 || step > self.poll {
            return None;
        }
        let hi = u32::try_from((self.upper)(bound)?).ok()?;
        if hi >= self.poll {
            return None;
        }
        let span = (hi + u32::from(inclusive)).saturating_sub(start);
        let n = span.div_ceil(step).max(1);
        (n < self.poll).then_some(n)
    }

    fn counted_for(&mut self, header: &str, inside: &str) -> Option<u32> {
        let mut parts = header.split(';').map(str::trim);
        let init = re!(r"^u?int\s+([A-Za-z_]\w*)\s*=\s*(\d+)u?$").captures(parts.next()?)?;
        let cond = re!(
            r"^(?:uint\(([A-Za-z_]\w*)\)|([A-Za-z_]\w*))\s*(<=?)\s*(?:uint\(([^()\s]+)\)|(\S+))$"
        )
        .captures(parts.next()?)?;
        let inc =
            re!(r"^(?:\+\+([A-Za-z_]\w*)|([A-Za-z_]\w*)\+\+|([A-Za-z_]\w*)\s*\+=\s*(\d+)u?)$")
                .captures(parts.next()?)?;
        let iv = &init[1];
        if parts.next().is_some()
            || operand(&cond, 1) != iv
            || ![1, 2, 3]
                .iter()
                .any(|&i| inc.get(i).is_some_and(|v| v.as_str() == iv))
            || writes(inside, iv) != 0
            || escaped_or_changed(inside, iv)
        {
            return None;
        }
        let step = inc.get(4).map_or(Some(1), |n| n.as_str().parse().ok())?;
        self.iterations(
            init[2].parse().ok()?,
            step,
            operand(&cond, 4),
            &cond[3] == "<=",
        )
    }

    fn counted_do(&mut self, before: &str, inside: &str, condition: &str) -> Option<u32> {
        let stmts = statements(inside);
        let mut declarations = HashMap::new();
        let mut assignments = HashMap::new();
        let mut exits = vec![];
        for (index, st) in stmts.iter().enumerate() {
            if let Some(m) = re!(r"^if \((!?)(_\d+)\)\s*\{\s*(?:break;|(_\d+) = true;\s*if \((_\d+)\)\s*\{\s*break;\s*\})\s*\}$").captures(st) {
                if m.get(3).map(|s|s.as_str()) == m.get(4).map(|s|s.as_str()) {
                    exits.push((!m[1].is_empty(), m.get(2)?.as_str(), index));
                }
            } else if let Some(m) = re!(r"^bool (_\d+) = (?:uint\((_\d+)\)|(_\d+)) ([<>]=?) (?:uint\((_\d+)\)|(_\d+|\d+u?));$").captures(st) {
                let cmp = Decl::Compare(operand(&m, 2), m.get(4)?.as_str(), operand(&m, 5));
                declarations.insert(m.get(1)?.as_str(), (cmp, index));
            } else if let Some(m) = re!(r"^u?int (_\d+) = (_\d+) \+ (\d+)u?;$").captures(st) {
                let add = Decl::Add(m.get(2)?.as_str(), m[3].parse().unwrap_or(0));
                declarations.insert(m.get(1)?.as_str(), (add, index));
            } else if let Some(m) = re!(r"^u?int (_\d+) = (_\d+);$").captures(st) {
                declarations.insert(m.get(1)?.as_str(), (Decl::Copy(m.get(2)?.as_str()), index));
            } else if let Some(m) = re!(r"^(_\d+) = (_\d+);$").captures(st) {
                assignments.insert(m.get(1)?.as_str(), (m.get(2)?.as_str(), index));
            }
        }
        // Collect continuation tests, either from an explicit while condition
        // or from an earlier comparison controlling a top-level break.
        let mut checks = vec![];
        if condition == "true" {
            for (negated, name, exit) in exits {
                if let Some(&(Decl::Compare(value, op, limit), index)) = declarations.get(name)
                    && index < exit
                    && matches!((negated, op), (false, ">" | ">=") | (true, "<" | "<="))
                {
                    checks.push((value, matches!(op, ">" | "<="), limit, index));
                }
            }
        } else if let Some(m) =
            re!(r"^(?:uint\((_\d+)\)|(_\d+)) (<=?) (?:uint\((_\d+)\)|(_\d+|\d+u?))$")
                .captures(condition)
        {
            checks.push((operand(&m, 1), &m[3] == "<=", operand(&m, 4), stmts.len()));
        } else if let Some(&(Decl::Compare(value, op @ ("<" | "<="), limit), index)) =
            declarations.get(condition)
        {
            checks.push((value, op == "<=", limit, index));
        }
        for (value, inclusive, limit, check) in checks {
            let next = if !declarations.contains_key(value) {
                assignments.get(value).map_or(value, |a| a.0)
            } else {
                value
            };
            let Some(&(Decl::Add(current, step), added)) = declarations.get(next) else {
                continue;
            };
            if added >= check {
                continue;
            }
            let iv = match declarations.get(current) {
                Some(&(Decl::Copy(v), copy)) if copy < added => v,
                _ => current,
            };
            let Some(&(rhs, assigned)) = assignments.get(iv) else {
                continue;
            };
            // Comparing the variable before the assignment reads its old
            // value. Only comparing the incremented temporary is safe then.
            if rhs != next || (value != next && assigned >= check) {
                continue;
            }
            if let Some(start) = initial(before, inside, iv)
                && let Some(n) = self.iterations(start, step, limit, inclusive)
            {
                return Some(n);
            }
        }
        None
    }
}

// SPIRV-Cross emits the opening brace of a function on a line by itself.
// Header and body offsets stay in bytes until reporting to Python.
struct Function<'a> {
    name: &'a str,
    open: usize,
    close: usize,
    start: usize,
    body: &'a str,
    masked: Cow<'a, str>,
}

fn matching_open(prefix: &str, open: char, shut: char) -> usize {
    let mut depth = 1;
    for (i, ch) in prefix.rmatch_indices([open, shut]) {
        if ch.starts_with(shut) {
            depth += 1;
        } else {
            depth -= 1;
            if depth == 0 {
                return i;
            }
        }
    }
    0
}

fn functions(src: &str) -> Result<Vec<Function<'_>>> {
    let mut out = vec![];
    for (tail, _) in src.match_indices(")\n{\n") {
        let open = matching_open(&src[..tail], '(', ')');
        let prefix = src[..open].trim_end();
        let name = prefix
            .rsplit(|ch: char| ch != '_' && !ch.is_alphanumeric())
            .next()
            .unwrap_or("");
        if name.is_empty() {
            continue;
        }
        let start = tail + 3;
        let end = block_end(src, start - 1)?;
        let body = &src[start..end];
        out.push(Function {
            name,
            open,
            close: tail,
            start,
            body,
            masked: mask(body),
        });
    }
    Ok(out)
}

// Resolve the identifier before scanning a template. A comparison such as
// "i < limit" followed by "helper<T>(" must not swallow that helper call.
// Repeated matches for the same name cannot overlap, just as when matching
// each known callee separately.
fn calls<'a, 's>(
    text: &'s str,
    names: &'s Names<'a>,
) -> impl Iterator<Item = (&'a str, usize)> + 's {
    let mut templates = HashMap::new();
    re!(r"\b([\pL\pN_]+)\s*[<(]")
        .captures_iter(text)
        .filter_map(move |m| {
            let name = *names.get(m.get(1)?.as_str())?;
            let token = m.get(0)?;
            if templates.get(name).is_some_and(|&end| token.start() < end) {
                return None;
            }
            let mut end = token.end();
            if token.as_str().ends_with('<') {
                end += re!(r"^[^;\n()]*>\s*\(").find(&text[end..])?.end();
                templates.insert(name, end);
            }
            Some((name, end))
        })
}

fn barrier(text: &str) -> bool {
    re!(r"\b(?:threadgroup|simdgroup)_barrier\s*\(").is_match(text)
}

type Names<'a> = HashSet<&'a str>;
type Edges<'a> = HashMap<&'a str, Names<'a>>;

fn grow<'a>(mut found: Names<'a>, edges: &Edges<'a>) -> Names<'a> {
    let mut stack = found.iter().copied().collect::<Vec<_>>();
    while let Some(n) = stack.pop() {
        if let Some(next) = edges.get(n) {
            for &c in next {
                if found.insert(c) {
                    stack.push(c);
                }
            }
        }
    }
    found
}

struct Graph<'a> {
    names: Names<'a>,
    loops: Names<'a>,
    guarded: Names<'a>,
    barriers: Names<'a>,
}

impl<'a> Graph<'a> {
    fn build(functions: &[Function<'a>]) -> Option<Self> {
        let mut loops = functions
            .iter()
            .filter(|f| loop_pattern().is_match(&f.masked))
            .map(|f| f.name)
            .collect::<Names<'_>>();
        if loops.is_empty() {
            return None;
        }
        let names = functions.iter().map(|f| f.name).collect::<Names<'_>>();
        let mut callers = Edges::new();
        let mut callees = Edges::new();
        let mut barriers = Names::new();
        // All overloads share a name in the original call graph.
        for f in functions {
            for (c, _) in calls(&f.masked, &names) {
                callers.entry(c).or_default().insert(f.name);
                callees.entry(f.name).or_default().insert(c);
            }
            if barrier(&f.masked) {
                barriers.insert(f.name);
            }
        }
        let reachable = grow(Names::from(["main0"]), &callees);
        loops.retain(|n| reachable.contains(n));
        if loops.is_empty() {
            return None;
        }
        let mut guarded = grow(loops.clone(), &callers);
        guarded.retain(|n| reachable.contains(n));
        Some(Self {
            names,
            loops,
            guarded,
            barriers: grow(barriers, &callers),
        })
    }
}

struct Loop<'a> {
    at: usize,
    begin: usize,
    end: usize,
    lo: usize,
    hi: usize,
    header: &'a str,
    inside: &'a str,
    counted: bool,
    trailing: bool,
    calls_helper: bool,
    barrier: bool,
}

impl Loop<'_> {
    fn condition<'a>(&self, body: &'a str) -> &'a str {
        match body[self.lo..self.hi].trim() {
            "" => "true",
            value => value,
        }
    }
}

fn parse_loops<'a>(name: &str, text: &'a str, graph: &Graph<'_>) -> Result<Vec<Loop<'a>>> {
    let mut out = vec![];
    for m in loop_pattern().captures_iter(text) {
        let token = m.get(0).unwrap();
        let at = token.start();
        let header_start = token.end();
        let tail = close(text, header_start, '(', ')')
            .with_context(|| format!("loop containment: unclosed condition in {name}"))?;
        let header = &text[header_start..tail - 1];
        let counted = &m[1] == "for";
        let (lo, hi) = if counted {
            let mut semis = header.match_indices(';').map(|(i, _)| i + header_start);
            let (Some(a), Some(b), None) = (semis.next(), semis.next(), semis.next()) else {
                bail!("loop containment: unknown loop in {name}");
            };
            (a + 1, b)
        } else {
            (header_start, tail - 1)
        };
        let after = text.len() - text[tail..].trim_start().len();
        let before = text[..at].trim_end();
        let trailing = !counted && text[after..].starts_with(';') && before.ends_with('}');
        let (begin, end, inside) = if trailing {
            let start = matching_open(&before[..before.len() - 1], '{', '}');
            let do_at = re!(r"\bdo$")
                .find(text[..start].trim_end())
                .with_context(|| format!("loop containment: no do in {name}"))?;
            (do_at.start(), after + 1, &before[start..])
        } else if text[after..].starts_with('{') {
            let end = block_end(text, after)? + 1;
            (at, end, &text[after..end])
        } else {
            let semi = after
                + text[after..]
                    .find(';')
                    .with_context(|| format!("loop containment: no loop body in {name}"))?;
            (at, semi + 1, &text[after..semi])
        };
        let context = [header, inside].concat();
        let mut has_barrier = barrier(&context);
        let mut calls_helper = false;
        for (callee, _) in calls(&context, &graph.names) {
            has_barrier |= graph.barriers.contains(callee);
            calls_helper = true;
        }
        out.push(Loop {
            at,
            begin,
            end,
            lo,
            hi,
            header,
            inside,
            counted,
            trailing,
            calls_helper,
            barrier: has_barrier,
        });
    }
    Ok(out)
}

fn short_loops(f: &Function<'_>, loops: &[Loop<'_>], poll: u32) -> HashSet<usize> {
    let mut skip = HashSet::new();
    if f.name != "main0" || loops.is_empty() {
        return skip;
    }
    let mut budget = poll;
    let mut bounds = Bounds {
        poll,
        upper: extent::loop_bounds(&f.masked),
    };
    // Trailing while clauses are listed after any nested loop. Order the
    // ranges by their actual openings to find enclosing loops without a
    // quadratic search. Charge the total budget in the original order.
    let mut ranges = loops.iter().collect::<Vec<_>>();
    ranges.sort_unstable_by_key(|l| (l.begin, l.end));
    let mut outer_end = 0;
    let mut nested = HashSet::new();
    for l in ranges {
        if l.end < outer_end {
            nested.insert(l.at);
        }
        outer_end = outer_end.max(l.end);
    }
    for l in loops {
        if (!l.trailing && !l.counted)
            || l.calls_helper
            || nested.contains(&l.at)
            || loop_pattern().is_match(l.inside)
            || re!(r"\b(?:continue|goto)\b").is_match(l.inside)
        {
            continue;
        }
        let n = if l.trailing {
            bounds.counted_do(&f.masked[..l.begin], l.inside, l.condition(f.body))
        } else if l.counted && l.inside.starts_with('{') {
            bounds.counted_for(l.header, l.inside)
        } else {
            None
        };
        if let Some(n) = n
            && n < budget
        {
            budget -= n;
            skip.insert(l.at);
        }
    }
    skip
}

type Edit = (usize, usize, String);

fn call_edits(text: &str, masked: &str, guarded: &Names<'_>) -> Result<Vec<Edit>> {
    let mut edits = vec![];
    for (callee, params) in calls(masked, guarded) {
        let at = close(text, params, '(', ')')
            .with_context(|| format!("loop containment: unclosed call to {callee}"))?
            - 1;
        let added = if text[params..at].trim().is_empty() {
            "dm_loop"
        } else {
            ", dm_loop"
        };
        edits.push((at, at, added.into()));
    }
    Ok(edits)
}

// Applying the edits in one pass avoids copying the full MSL string once
// per call. Sort colocated inserts the same way as reverse splicing.
fn apply(src: &str, mut edits: Vec<Edit>) -> String {
    edits.sort_unstable();
    // A nested block in column zero can also look like a function opening
    // to SPIRV-Cross's scanner. Reproduce reverse slicing by character index
    // for those overlapping ranges, including sources with Unicode comments.
    if edits.windows(2).any(|pair| pair[0].1 > pair[1].0) {
        let mut chars = src.chars().collect::<Vec<_>>();
        for (from, to, added) in edits.into_iter().rev() {
            let start = src[..from].chars().count().min(chars.len());
            let end = src[..to].chars().count().min(chars.len());
            chars.splice(start..end, added.chars());
        }
        return chars.into_iter().collect();
    }
    let mut result = String::with_capacity(src.len());
    let mut previous = 0;
    for (from, to, added) in edits {
        result.push_str(&src[previous..from]);
        result.push_str(&added);
        previous = to;
    }
    result.push_str(&src[previous..]);
    result
}

fn compute(src: &str, slot: u64, poll: u32) -> Result<Value> {
    if !re!(r"(?m)^kernel\s+void\s+main0\s*\(").is_match(src) {
        return Ok(Value::Null);
    }
    let functions = functions(src)?;
    if !functions.iter().any(|f| f.name == "main0") {
        // Preserve the public KeyError for a malformed kernel signature.
        return Ok(json!("main0"));
    }
    let Some(graph) = Graph::build(&functions) else {
        return Ok(Value::Null);
    };
    let binding = format!("[[buffer({slot})]]");
    ensure!(!src.contains(&binding), "compute buffer {slot} is taken");
    let main_only = graph.loops.len() == 1 && graph.loops.contains("main0");
    let mut edits = vec![];
    let mut sites = vec![];
    let (mut line, mut offset) = (1, 0);
    for f in functions.iter().filter(|f| graph.guarded.contains(f.name)) {
        let loops = parse_loops(f.name, &f.masked, &graph)?;
        let skip = short_loops(f, &loops, poll);
        if main_only && f.name == "main0" && !loops.is_empty() && skip.len() == loops.len() {
            return Ok(Value::Null);
        }
        let mut param = String::new();
        if !src[f.open + 1..f.close].trim().is_empty() {
            param.push_str(", ");
        }
        param.push_str("device dm_loop_state& dm_loop");
        if f.name == "main0" {
            param.push(' ');
            param.push_str(&binding);
        }
        edits.push((f.close, f.close, param));
        let b = f.start;
        if skip.len() < loops.len() {
            edits.push((b, b, "\n    uint dm_lg = 0u;".into()));
        }
        let mut conditions = vec![];
        for l in loops.iter().filter(|l| !skip.contains(&l.at)) {
            let site = sites.len() + 1;
            let at = b + l.at;
            if at < offset {
                (line, offset) = (1, 0);
            }
            line += src[offset..at].matches('\n').count();
            offset = at;
            sites.push(json!({"site":site,"function":f.name,"line":line,"barrier":l.barrier}));
            let (mode, counter) = if l.barrier {
                let counter = format!("dm_lg_b{site}");
                edits.push((
                    b + l.begin,
                    b + l.begin,
                    format!("{{ uint {counter} = 0u; "),
                ));
                edits.push((b + l.end, b + l.end, " }".into()));
                ("cap", counter)
            } else {
                ("go", String::from("dm_lg"))
            };
            let cond = l.condition(f.body);
            let expr = apply(cond, call_edits(cond, &mask(cond), &graph.guarded)?);
            let check = format!(
                "({expr}) && dm_lg_{mode}({counter}, dm_loop, {site}u) /* dm_loop_site {site}: {} */",
                f.name
            );
            edits.push((b + l.lo, b + l.hi, check));
            conditions.push(l.lo..=l.hi);
        }
        // Calls in conditions were rewritten with the condition itself.
        for (at, _, extra) in call_edits(f.body, &f.masked, &graph.guarded)? {
            if !conditions.iter().any(|r| r.contains(&at)) {
                edits.push((b + at, b + at, extra));
            }
        }
    }
    let result = apply(src, edits);
    let head = re!(r"(?m)^using namespace metal;\s*\n")
        .find(&result)
        .context("loop containment: no metal namespace")?
        .end();
    let index = result[..head].chars().count();
    Ok(json!([result, index, sites]))
}

pub(crate) fn run(action: &str, fields: &Value) -> Result<Value> {
    let src = fields["msl"].as_str().context("Missing loop source")?;
    match action {
        "params" => Ok(json!(params(src))),
        "block_end" => {
            let start = fields["start"].as_u64().context("Missing block offset")? as usize;
            let byte = src.char_indices().nth(start).map_or(src.len(), |x| x.0);
            let end = block_end(src, byte)?;
            Ok(json!(src[..end].chars().count()))
        }
        "compute" => {
            let slot = fields["slot"].as_u64().context("Missing loop slot")?;
            let poll = fields["poll"].as_u64().context("Missing poll interval")?;
            compute(src, slot, poll.try_into()?)
        }
        _ => bail!("Unknown loop action {action}"),
    }
}
