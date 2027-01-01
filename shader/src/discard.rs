//! Fragment discard rewrites for Metal. Keep helper lanes through derivatives
//! and implicit sampling. Returns, memory writes and other side effects limit
//! where a discard can move. Apply edits to the original, unmasked lines.
use crate::side;
use anyhow::{Context, Result, bail};
use regex::{Captures, Regex};
use serde_json::Value;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    fmt::Write,
    rc::Rc,
    sync::LazyLock,
};

macro_rules! pattern {
    ($expr:expr) => {{
        static REGEX: LazyLock<Regex> = LazyLock::new(|| Regex::new($expr).unwrap());
        &*REGEX
    }};
}

const DISCARD: &str = "discard_fragment();";
const BLEND: &str = "dm_blend0(out, dm_blend);";
const RETURN: &str = "return out;";
const DECL: &str = "    main0_out out = {};";

fn comments() -> &'static Regex {
    pattern!(r"(?s)//[^\n]*|/\*.*?\*/")
}

fn mask(src: &str) -> Cow<'_, str> {
    comments().replace_all(src, |m: &Captures| {
        m[0].chars()
            .map(|c| if c == '\n' { c } else { ' ' })
            .collect::<String>()
    })
}

fn assignment(text: &str) -> bool {
    text.match_indices('=')
        .any(|(i, _)| !text[..i].ends_with(['=', '!', '<', '>']) && !text[i + 1..].starts_with('='))
}

fn pure(rhs: &str, scalar: bool) -> bool {
    if assignment(rhs) || rhs.contains("++") || rhs.contains("--") {
        return false;
    }
    pattern!(r"\b([A-Za-z_]\w*)\s*(?:<[A-Za-z0-9_ ,]+>)?\s*\(")
        .captures_iter(rhs)
        .all(|m| {
            let name = &m[1];
            let base = name.strip_suffix(['2', '3', '4']).unwrap_or(name);
            matches!(
                base,
                "bool" | "float" | "half" | "int" | "uint" | "short" | "ushort"
            ) || matches!(name, "as_type" | "static_cast")
                || (scalar && matches!(name, "abs" | "fabs" | "isnan" | "isinf" | "sign"))
        })
}

fn dead_output(line: &str) -> bool {
    line == BLEND
        || pattern!(r"^out\.\w+(?:\.[xyzw]{1,4})? = ([^;\n]+);$")
            .captures(line)
            .is_some_and(|m| pure(&m[1], false))
}

fn temps() -> &'static Regex {
    pattern!(r"\b_\d+\b")
}

type Terms = HashSet<String>;

// A predicate is reusable only while its temporary remains immutable. Pure
// scalar definitions also let two independently computed predicates match.
struct Predicates<'a> {
    immutable: HashSet<&'a str>,
    defs: HashMap<&'a str, &'a str>,
}

impl<'a> Predicates<'a> {
    fn read(masked: &'a str, full: &str) -> Self {
        let mut facts = Self {
            immutable: HashSet::new(),
            defs: HashMap::new(),
        };
        if pattern!(r"\bthread\s+bool\s*[&*]").is_match(full) {
            return facts;
        }
        let mut writes = HashMap::new();
        for cap in pattern!(r"\b(_\d+)\s*(?:[+\-*/%&|^]?=|\+\+|--)").captures_iter(masked) {
            let m = cap.get(0).unwrap();
            if m.as_str().ends_with('=') && masked[m.end()..].starts_with('=') {
                continue;
            }
            *writes.entry(cap.get(1).unwrap().as_str()).or_insert(0usize) += 1;
        }
        for cap in pattern!(r"&\s*(_\d+)\b").captures_iter(masked) {
            let start = cap.get(0).unwrap().start();
            if !masked[..start].ends_with(|c: char| c == '&' || c == '_' || c.is_alphanumeric()) {
                writes.remove(&cap[1]);
            }
        }
        let once = |name: &str| writes.get(name) == Some(&1);
        for cap in pattern!(r"\bbool\s+(_\d+)\s*=").captures_iter(masked) {
            if once(&cap[1]) {
                facts.immutable.insert(cap.get(1).unwrap().as_str());
            }
        }
        if facts.immutable.is_empty()
            || pattern!(r"\bthread\s+(?:bool|float|int|uint|half|short|ushort)\s*[&*]")
                .is_match(full)
        {
            return facts;
        }
        let declarations = pattern!(
            r"(?m)^[ \t]*(?:bool|float|int|uint|half|short|ushort)\s+(_\d+)\s*=\s*([^;\n]+);$"
        );
        for m in declarations.captures_iter(masked) {
            let name = m.get(1).unwrap().as_str();
            let rhs = m.get(2).unwrap().as_str().trim();
            if once(name) && pure(rhs, true) && temps().find_iter(rhs).all(|t| once(t.as_str())) {
                facts.defs.insert(name, rhs);
            }
        }
        facts
    }

    fn canonical(&self, expr: &str, depth: u8) -> String {
        let expr = expr.trim();
        if depth >= 8 {
            return expr.to_owned();
        }
        if let Some(rhs) = self.defs.get(expr) {
            return self.canonical(rhs, depth + 1);
        }
        if let Some(inner) = expr.strip_prefix("!!") {
            return self.canonical(inner, depth + 1);
        }
        if let Some(negated) = expr.strip_prefix('!')
            && let Some(&inner) = self.defs.get(negated)
        {
            if pattern!(r"^!_\d+$").is_match(inner) {
                return self.canonical(&inner[1..], depth + 1);
            }
            return format!("!({})", self.canonical(inner, depth + 1));
        }
        temps()
            .replace_all(expr, |m: &Captures| match self.defs.get(&m[0]) {
                Some(inner) => format!("({})", self.canonical(inner, depth + 1)),
                None => m[0].to_owned(),
            })
            .into_owned()
    }

    fn terms(&self, cond: &str, depth: u8) -> Option<Terms> {
        if !self.immutable.contains(cond.trim_start_matches('!')) {
            return None;
        }
        if depth < 8
            && let Some(expr) = self.defs.get(cond)
            && let Some(pair) = pattern!(r"^(!?_\d+)\s*&&\s*(!?_\d+)$").captures(expr)
            && let Some(mut a) = self.terms(&pair[1], depth + 1)
            && let Some(b) = self.terms(&pair[2], depth + 1)
        {
            a.extend(b);
            return Some(a);
        }
        Some(HashSet::from([self.canonical(cond, 0)]))
    }
}

fn indent(line: &str) -> &str {
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

fn boundary(stmt: &str) -> bool {
    stmt.ends_with([';', '{', '}', ':'])
}

fn aligned(line: &str, indentation: &str, statement: &str) -> bool {
    line.trim_end().strip_prefix(indentation) == Some(statement)
}

struct Body<'a> {
    raw: Vec<&'a str>,
    lines: Vec<&'a str>,
}

impl<'a> Body<'a> {
    fn new(raw: &'a str, masked: &'a str) -> Option<Self> {
        let raw: Vec<_> = raw.split_inclusive('\n').collect();
        let lines: Vec<_> = masked.lines().collect();
        (raw.len() == lines.len()).then_some(Self { raw, lines })
    }

    fn previous(&self, i: usize) -> Option<usize> {
        self.lines[..i]
            .iter()
            .rposition(|line| !line.trim().is_empty())
    }

    fn next(&self, i: usize) -> Option<usize> {
        self.lines[i..]
            .iter()
            .position(|line| !line.trim().is_empty())
            .map(|n| i + n)
    }

    fn dead_at(&self, i: usize, ind: &str) -> bool {
        let line = self.lines[i];
        indent(line) == ind
            && !self.raw[i].contains("/*")
            && !self.raw[i].contains("*/")
            && dead_output(line.trim())
    }

    fn if_open(&self, i: usize) -> Option<(&'a str, &'a str)> {
        let line = self.lines.get(i)?.trim_end();
        let (_, [ind, cond]) = pattern!(r"^([ \t]*)if \((!?_\d+)\)$")
            .captures(line)?
            .extract();
        aligned(self.lines.get(i + 1)?, ind, "{").then_some((ind, cond))
    }

    fn discards(&self, i: usize, ind: &str) -> bool {
        self.lines
            .get(i + 2)
            .is_some_and(|l| aligned(l, ind, "    discard_fragment();"))
            && self.lines.get(i + 3).is_some_and(|l| aligned(l, ind, "}"))
    }

    fn declaration(&self) -> Option<usize> {
        self.lines.iter().position(|line| line.trim_end() == DECL)
    }
}

#[derive(Clone, Default)]
struct Scope<'a> {
    killed: bool,
    conditions: HashSet<&'a str>,
    discarded: Vec<Rc<Terms>>,
    active: Terms,
    indentation: Option<String>,
    // Backward removal before a return must never cross a block boundary.
    floor: usize,
}

impl Scope<'_> {
    fn child(&self, indentation: Option<String>, floor: usize) -> Self {
        Self {
            indentation,
            floor,
            ..self.clone()
        }
    }
}

type Edit = Option<(String, usize)>;

// Drop contiguous dead output assignments once we can prove that every path
// into a return already discarded. Branches and convergent operations stay put.
fn outputs(body: &Body, predicates: &Predicates) -> Edit {
    let lines = &body.lines;
    let mut stack = vec![Scope::default()];
    let mut remove = vec![false; lines.len()];
    let mut count = 0;
    let mut prev = "{";
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let stmt = line.trim();
        let scope = stack.last_mut()?;
        if let Some((ind, cond)) = body.if_open(i) {
            let terms = predicates.terms(cond, 0);
            if body.discards(i, ind) {
                if let Some(terms) = terms {
                    scope.conditions.insert(cond);
                    scope.discarded.push(Rc::new(terms));
                }
                scope.floor = i + 4;
                prev = "}";
                i += 4;
                continue;
            }
            let mut child = scope.child(Some(format!("{ind}    ")), i + 2);
            if let Some(terms) = terms {
                child.active.extend(terms);
            }
            child.killed |= scope.conditions.contains(cond)
                || scope.discarded.iter().any(|k| k.is_subset(&child.active));
            stack.push(child);
            prev = "{";
            i += 2;
            continue;
        }

        // A switch label can be reached without executing any previous case.
        if pattern!(r"^[ \t]*(?:case\b[^:]*:|default\s*:)").is_match(line) && stack.len() >= 2 {
            let current = stack.len() - 1;
            stack[current] = stack[current - 1].child(None, i + 1);
            prev = stmt;
            i += 1;
            continue;
        }
        let scope = stack.last_mut()?;
        let ind = indent(line);
        let direct = boundary(prev) && scope.indentation.as_deref().is_none_or(|s| s == ind);
        if stmt == DISCARD && direct {
            scope.killed = true;
            scope.floor = i + 1;
        } else if stmt == RETURN && scope.killed && boundary(prev) {
            if direct {
                let mut j = i;
                while j > scope.floor
                    && body.dead_at(j - 1, ind)
                    && body
                        .previous(j - 1)
                        .is_none_or(|p| boundary(lines[p].trim()))
                {
                    j -= 1;
                }
                if j < i {
                    remove[j..i].fill(true);
                    count += 1;
                }
            }
            scope.floor = i + 1;
        } else if line.contains(['{', '}']) {
            for ch in line.bytes() {
                match ch {
                    b'{' => {
                        let nested = (stmt == "{").then(|| format!("{ind}    "));
                        stack.push(stack.last()?.child(nested, i + 1));
                    }
                    b'}' => {
                        stack.pop()?;
                        stack.last_mut()?.floor = i + 1;
                    }
                    _ => (),
                }
            }
        } else if !stmt.is_empty() && scope.indentation.is_none() {
            scope.indentation = Some(ind.to_owned());
        }
        if !stmt.is_empty() {
            prev = stmt;
        }
        i += 1;
    }
    if stack.len() != 1 || count == 0 {
        return None;
    }
    let out = body
        .raw
        .iter()
        .zip(remove)
        .filter_map(|(&line, drop)| (!drop).then_some(line))
        .collect();
    Some((out, count))
}

// A sample with an explicit LOD or gradient argument can execute after a
// lane exits. The sampler coordinates can themselves contain nested calls.
fn implicit_sample(tail: &str) -> bool {
    let mut depth = 1usize;
    let mut start = 0;
    for (i, ch) in tail.bytes().enumerate() {
        match ch {
            b'(' => depth += 1,
            b')' if depth > 1 => depth -= 1,
            b',' if depth > 1 => (),
            b',' | b')' => {
                if pattern!(r"^(?:level|gradient\w*)\s*\(").is_match(tail[start..i].trim()) {
                    return false;
                }
                if ch == b')' {
                    return true;
                }
                start = i + 1;
            }
            _ => (),
        }
    }
    // A multiline call may still sample implicitly.
    true
}

fn helper_call() -> &'static Regex {
    pattern!(r"\b([A-Za-z_]\w*)\s*\(")
}

fn convergent(line: &str, helpers: &HashSet<String>) -> bool {
    let simple = pattern!(
        r"\b(?:dfdx|dfdy|fwidth|quad_\w+|spvQuad\w+)\s*\(|\.calculate_(?:clamped|unclamped)_lod\s*\("
    );
    simple.is_match(line)
        || (line.contains(".sample")
            && pattern!(r"\.sample(?:_compare)?\s*\(")
                .find_iter(line)
                .any(|m| implicit_sample(&line[m.end()..])))
        || (!helpers.is_empty()
            && helper_call()
                .captures_iter(line)
                .any(|m| helpers.contains(&m[1])))
}

fn convergent_helpers(prefix: &str) -> HashSet<String> {
    let masked = mask(prefix);
    let lines: Vec<_> = masked.lines().map(str::trim_end).collect();
    let mut found = HashSet::new();
    let empty = HashSet::new();
    let mut i = 1;
    while i < lines.len() {
        if lines[i] != "{" {
            i += 1;
            continue;
        }
        let Some(end) = lines[i + 1..]
            .iter()
            .position(|l| *l == "}")
            .map(|k| i + 1 + k)
        else {
            break;
        };
        let signature = pattern!(r"__attribute__\s*\(\((?:[^()]|\([^()]*\))*\)\)")
            .replace_all(lines[i - 1], " ");
        if let Some(cap) = helper_call().captures(&signature)
            && !cap[1].starts_with("dm_")
            && !cap[1].starts_with("spv")
            && lines[i + 1..end]
                .iter()
                .any(|line| convergent(line, &empty))
        {
            found.insert(cap[1].to_owned());
        }
        i = end + 1;
    }
    found
}

fn hard_barrier(line: &str) -> bool {
    let effects = pattern!(concat!(
        r"\breturn\b|\.write\s*\(|\batomic_\w+|reinterpret_cast\s*<|",
        r"\b(?:dmsh_raw_|dmsh_sparse_|dm_atomic_|dmsh_tg_fence|threadgroup_barrier|simdgroup_barrier|simd_is_helper_thread)\w*"
    ));
    line.contains("discard_fragment")
        || effects.is_match(line)
        || pattern!(r"\._m\d+\[[^\n;]*")
            .find_iter(line)
            .any(|m| assignment(m.as_str()))
}

fn output_reference(line: &str) -> bool {
    pattern!(r"\bout\.").is_match(line)
}

#[derive(Clone, Copy)]
struct Span {
    start: usize,
    end: usize,
}

impl Span {
    fn single(self, body: &Body, stmt: &str) -> bool {
        self.end == self.start + 1 && aligned(body.lines[self.start], "    ", stmt)
    }
}

struct Statements {
    spans: Vec<Span>,
    open: usize,
    close: usize,
}

impl Body<'_> {
    // Keep if/else chains and do/while loops together. Every insertion must
    // occur between complete statements at the outermost function depth.
    fn statements(&self) -> Option<Statements> {
        let open = self.next(0)?;
        let close = self.previous(self.lines.len())?;
        if open >= close || self.lines[open].trim() != "{" || self.lines[close].trim() != "}" {
            return None;
        }
        let mut spans = Vec::new();
        let mut i = open + 1;
        while i < close {
            if self.lines[i].trim().is_empty() {
                i += 1;
                continue;
            }
            let start = i;
            let mut depth = 0usize;
            while i < close {
                let line = self.lines[i];
                for c in line.bytes() {
                    match c {
                        b'{' => depth += 1,
                        b'}' => depth = depth.checked_sub(1)?,
                        _ => (),
                    }
                }
                i += 1;
                if depth != 0 {
                    continue;
                }
                let stmt = line.trim_end();
                if stmt.ends_with(';') {
                    break;
                }
                if stmt.ends_with('}')
                    && !self.next(i).is_some_and(|j| {
                        j < close && pattern!(r"^    (?:else\b|while\s*\()").is_match(self.lines[j])
                    })
                {
                    break;
                }
            }
            if depth != 0 {
                return None;
            }
            spans.push(Span { start, end: i });
        }
        Some(Statements { spans, open, close })
    }

    // Parse nested immutable conditions followed by only removable output
    // writes and a return. The caller proves dominance for its own segment.
    fn returned_terms(&self, span: Span, predicates: &Predicates, ret: &str) -> Option<Terms> {
        let mut i = span.start;
        let mut ind = String::from("    ");
        let mut terms = Terms::new();
        let mut depth = 0usize;
        while let Some((indentation, cond)) = self.if_open(i) {
            if indentation != ind {
                break;
            }
            terms.extend(predicates.terms(cond, 0)?);
            ind.push_str("    ");
            depth += 1;
            i += 2;
        }
        if depth == 0 {
            return None;
        }
        while i < span.end && ret == RETURN && self.dead_at(i, &ind) {
            i += 1;
        }
        if i >= span.end || !aligned(self.lines[i], &ind, ret) {
            return None;
        }
        i += 1;
        for d in (1..=depth).rev() {
            if i >= span.end || !aligned(self.lines[i], &ind[..4 * d], "}") {
                return None;
            }
            i += 1;
        }
        if i != span.end
            || self
                .next(i)
                .is_some_and(|next| pattern!(r"^    else\b").is_match(self.lines[next]))
        {
            return None;
        }
        Some(terms)
    }
}

#[derive(Clone)]
struct Discard<'a> {
    span: Span,
    condition: &'a str,
    terms: Rc<Terms>,
}

// A segment begins at its first discard. Track only the earliest output
// and last convergent operation, which bound every legal early exit.
#[derive(Default)]
struct Segment<'a> {
    discards: Vec<Discard<'a>>,
    returns: Vec<Span>,
    first_output: Option<usize>,
    last_convergent: Option<usize>,
    reaches_end: bool,
}

impl Segment<'_> {
    fn dominates(&self, terms: &Terms) -> bool {
        self.discards.iter().any(|d| d.terms.is_subset(terms))
    }

    fn observe(&mut self, span: Span, conv: bool, first_output: Option<usize>) {
        self.first_output = self.first_output.or(first_output);
        if conv {
            self.last_convergent = Some(span.end);
        }
    }

    fn output_before(&self, at: usize) -> bool {
        self.first_output.is_some_and(|first| first < at)
    }
}

// Side effects divide the shader into independent segments. Loops divide
// those further unless an operation requiring the entire quad follows.
#[derive(Default)]
struct Region<'a> {
    whole: Segment<'a>,
    loops: Vec<usize>,
    parts: Vec<Segment<'a>>,
    current: Option<Segment<'a>>,
}

impl<'a> Region<'a> {
    fn finish_part(&mut self, reaches_end: bool) {
        if let Some(mut part) = self.current.take() {
            part.reaches_end = reaches_end;
            self.parts.push(part);
        }
    }

    fn discard(&mut self, discard: Discard<'a>) {
        self.whole.discards.push(discard.clone());
        self.current.get_or_insert_default().discards.push(discard);
    }

    fn returned(&mut self, span: Span, terms: &Terms) -> bool {
        if !self.whole.dominates(terms) {
            return false;
        }
        self.whole.returns.push(span);
        if let Some(part) = &mut self.current {
            if part.dominates(terms) {
                part.returns.push(span);
            } else {
                self.finish_part(false);
            }
        }
        true
    }
}

fn regions<'a>(
    body: &Body<'a>,
    statements: &Statements,
    predicates: &Predicates,
    helpers: &HashSet<String>,
    ret: &str,
    exit: Option<usize>,
) -> Vec<Region<'a>> {
    let mut regions = Vec::new();
    let mut current: Option<Region> = None;
    for &span in &statements.spans {
        let s = span.start;
        if exit.is_some_and(|end| s >= end) {
            break;
        }
        if span.end == s + 4
            && let Some(("    ", condition)) = body.if_open(s)
            && body.discards(s, "    ")
            && let Some(terms) = predicates.terms(condition, 0)
        {
            current.get_or_insert_default().discard(Discard {
                span,
                condition,
                terms: Rc::new(terms),
            });
            continue;
        }
        let Some(region) = &mut current else { continue };
        if let Some(terms) = body.returned_terms(span, predicates, ret)
            && region.returned(span, &terms)
        {
            continue;
        }
        let lines = &body.lines[s..span.end];
        if lines.iter().any(|l| hard_barrier(l)) {
            region.finish_part(false);
            regions.push(current.take().unwrap());
            continue;
        }
        let conv = lines.iter().any(|l| convergent(l, helpers));
        let output = if ret == RETURN {
            lines
                .iter()
                .position(|l| output_reference(l))
                .map(|i| i + s)
        } else {
            None
        };
        region.whole.observe(span, conv, output);
        if lines
            .iter()
            .any(|l| pattern!(r"\b(?:for|while|do)\b").is_match(l))
        {
            region.loops.push(s);
            region.finish_part(false);
        } else if let Some(part) = &mut region.current {
            part.observe(span, conv, output);
        }
    }
    if let Some(mut region) = current {
        region.finish_part(exit.is_some());
        regions.push(region);
    }
    regions
}

// The plan refers to original line indices throughout. Insertions may share
// a line with a removed return, or with another insertion at the final exit.
#[derive(Default)]
struct Plan<'a> {
    discards: HashMap<usize, (usize, &'a str)>,
    returns: HashMap<usize, usize>,
    early: HashSet<usize>,
    at_end: Option<usize>,
    wrappers: HashSet<usize>,
    live: Option<usize>,
}

impl<'a> Plan<'a> {
    fn include(&mut self, segment: &Segment<'a>) {
        self.discards.extend(
            segment
                .discards
                .iter()
                .map(|d| (d.span.start, (d.span.end, d.condition))),
        );
        self.returns
            .extend(segment.returns.iter().map(|r| (r.start, r.end)));
    }

    // When a loop precedes the last convergent operation, keep the whole
    // SIMD group together across it. A lane-local early exit here can let
    // Metal optimize away the loop's zero-trip guard on helper lanes.
    fn wrap(&mut self, region: &Region<'a>) -> bool {
        let whole = &region.whole;
        let Some(last_conv) = whole.last_convergent else {
            return false;
        };
        let after = whole.discards.last().unwrap().span.end.max(last_conv);
        if whole.output_before(after) {
            return false;
        }
        for &start in &region.loops {
            if start >= last_conv {
                break;
            }
            let index = whole.discards.partition_point(|d| d.span.end <= start);
            if index > 0 {
                self.wrappers.insert(whole.discards[index - 1].span.end);
            }
        }
        if self.wrappers.is_empty() {
            return false;
        }
        self.include(whole);
        self.live = Some(after);
        true
    }

    fn part(&mut self, part: &Segment<'a>, declaration: usize, exit: Option<usize>) {
        let Some(last_return) = part.returns.last() else {
            return;
        };
        let Some(last_discard) = part.discards.last() else {
            return;
        };
        let defer = part.returns[0].start < part.last_convergent.unwrap_or(0);
        if part.discards[0].span.start <= declaration || (!defer && part.discards.len() < 2) {
            return;
        }
        let earliest = last_discard.span.end.max(part.last_convergent.unwrap_or(0));
        if last_return.start >= earliest && !part.output_before(last_return.start) {
            self.early.insert(last_return.start);
        } else if defer && exit.is_none_or(|end| earliest < end) && !part.output_before(earliest) {
            self.early.insert(earliest);
        } else if part.reaches_end && exit.is_some() && !part.output_before(last_discard.span.end) {
            self.at_end = exit;
        } else {
            return;
        }
        self.include(part);
    }

    fn apply(
        &self,
        body: &Body,
        declaration: usize,
        ret: &str,
        close: usize,
        final_return: bool,
    ) -> Edit {
        if self.discards.is_empty() {
            return None;
        }
        let mut out = String::new();
        let early = format!(
            "    if (dm_disc)\n    {{\n        discard_fragment();\n        {ret}\n    }}\n"
        );
        let mut i = 0;
        while i < body.raw.len() {
            if self.early.contains(&i) {
                out.push_str(&early);
            }
            if self.at_end == Some(i) {
                out.push_str("    if (dm_disc)\n    {\n        discard_fragment();\n    }\n");
            }
            if self.wrappers.contains(&i) {
                out.push_str("    if (!simd_all(dm_disc))\n    {\n");
            }
            if self.live == Some(i) {
                out.push_str("    if (!dm_disc)\n    {\n");
            }
            if self.live.is_some() && i == close {
                if ret == "return;" && !final_return {
                    out.push_str("        return;\n");
                }
                out.push_str(&"    }\n".repeat(self.wrappers.len() + 1));
                writeln!(out, "    discard_fragment();\n    {ret}").unwrap();
            }
            if let Some(&(end, condition)) = self.discards.get(&i) {
                writeln!(out, "    dm_disc |= ({condition});").unwrap();
                i = end;
            } else if let Some(&end) = self.returns.get(&i) {
                i = end;
            } else {
                out.push_str(body.raw[i]);
                if i == declaration {
                    out.push_str("    bool dm_disc = false;\n");
                }
                i += 1;
            }
        }
        Some((out, self.discards.len()))
    }
}

fn unify(body: &Body, predicates: &Predicates, prefix: &str, is_void: bool) -> Edit {
    let statements = body.statements()?;
    let ret = if is_void { "return;" } else { RETURN };
    let declaration = if is_void {
        statements.open
    } else {
        body.declaration()?
    };
    let (last, rest) = statements.spans.split_last()?;
    let final_return = last.single(body, ret);
    let exit = if final_return {
        Some(
            rest.last()
                .filter(|prev| !is_void && prev.single(body, BLEND))
                .map_or(last.start, |prev| prev.start),
        )
    } else {
        is_void.then_some(statements.close)
    };
    let helpers = convergent_helpers(prefix);
    let mut plan = Plan::default();
    for region in regions(body, &statements, predicates, &helpers, ret, exit) {
        if region.whole.discards[0].span.start <= declaration {
            continue;
        }
        if exit.is_some() && plan.wrap(&region) {
            // This wrapper is closed at the last brace and owns the tail.
            break;
        }
        for part in &region.parts {
            plan.part(part, declaration, exit);
        }
    }
    plan.apply(body, declaration, ret, statements.close, final_return)
}

// spvUnsafeArray declares device operators for every address space. Its
// definition alone is no indication of a writable buffer. Likewise a pool
// sample's mark is a read observation even if the fragment is discarded.
fn writes_memory(code: &str) -> bool {
    let mark = pattern!(r"(?ms)^template<typename P> [^\n]*\bdm_pool_mark\([^\n]*\n\{\n.*?^\}\n");
    let mut code = mark.replace_all(code, "");
    let array = pattern!(r"(?:template<[^>]*>\s*)?\bstruct spvUnsafeArray\s*\{");
    while let Some(m) = array.find(&code) {
        let mut depth = 1usize;
        let Some(end) = code[m.end()..]
            .match_indices(['{', '}'])
            .find_map(|(pos, brace)| {
                if brace == "{" {
                    depth += 1;
                } else {
                    depth -= 1;
                }
                (depth == 0).then_some(m.end() + pos + 1)
            })
        else {
            break;
        };
        let start = m.start();
        code.to_mut().replace_range(start..end, "");
    }
    let stores = pattern!(
        r"\batomic_\w+\s*\(|\.write\s*\(|\.atomic_\w+\s*\(|\baccess::(?:write|read_write)\b"
    );
    let readonly = pattern!(r"\b(?:const\s+device|device\s+const)\b");
    stores.is_match(&code)
        || pattern!(r"\b(?:device|coherent)\b").is_match(&readonly.replace_all(&code, ""))
}

// Only delay a discard in a single-exit shader whose discarded invocations
// cannot issue stores or alter subgroup votes before reaching that exit.
fn late(body: &Body, full: &str) -> Edit {
    let code = comments().replace_all(full, " ");
    let lanes = pattern!(
        r"\b(?:simd_\w+|quad_(?:all|any|ballot|is_|vote)\w*|spvSubgroup\w*)\s*\(|\bsimd_is_helper_thread\b"
    );
    if lanes.is_match(&code) || writes_memory(&code) {
        return None;
    }
    let declaration = body.declaration()?;
    let mut calls = Vec::new();
    let mut last_return = None;
    for (i, line) in body.lines.iter().enumerate() {
        if line.contains("discard_fragment") {
            if i < declaration
                || line.trim() != DISCARD
                || body
                    .next(i + 1)
                    .is_some_and(|j| body.lines[j].trim() == RETURN)
            {
                return None;
            }
            calls.push(i);
        }
        if pattern!(r"\breturn\b").is_match(line) {
            if last_return.is_some() || line.trim() != RETURN {
                return None;
            }
            last_return = Some(i);
        }
    }
    if !body.lines[*calls.first()?..]
        .iter()
        .any(|l| output_reference(l))
    {
        return None;
    }
    let ret = last_return?;
    let mut insert = ret;
    let mut prev = body.previous(ret)?;
    if body.lines[prev].trim() == BLEND {
        insert = prev;
        prev = body.previous(prev)?;
    }
    if !boundary(body.lines[prev].trim()) {
        return None;
    }
    let line = body.raw[ret];
    let ind = &line[..line.len() - line.trim_start().len()];
    let mut out = String::new();
    let mut next = 0;
    for (i, &line) in body.raw.iter().enumerate() {
        if i == insert {
            writeln!(out,"{ind}if (dm_late)\n{ind}{{\n{ind}    discard_fragment();\n{ind}    return out;\n{ind}}}").unwrap();
        }
        if calls.get(next) == Some(&i) {
            out.push_str(&line.replacen(DISCARD, "dm_late = true;", 1));
            next += 1;
        } else {
            out.push_str(line);
        }
        if i == declaration {
            out.push_str("    bool dm_late = false;\n");
        }
    }
    Some((out, calls.len()))
}

fn rewrite(src: &str, main: &side::Fragment, action: &str) -> Edit {
    let raw = &src[main.head..main.end];
    let masked = mask(raw);
    if pattern!(r"\bgoto\b").is_match(&masked) {
        return None;
    }
    let body = Body::new(raw, &masked)?;
    match action {
        "discard_outputs" => outputs(&body, &Predicates::read(&masked, src)),
        "discard_unify" if !pattern!(r"\bdm_disc\b").is_match(&masked) => unify(
            &body,
            &Predicates::read(&masked, src),
            &src[..main.start],
            main.ret == "void",
        ),
        "discard_late" if !pattern!(r"\bdm_late\b").is_match(&masked) => late(&body, src),
        _ => None,
    }
}

// All returns must admit a blend guard. Use the actual colour index when
// extracting the mask bits, even if some outputs are integer or dual-source.
// Send the two source slices separately so the static Metal helper stays in
// the worker and never crosses the bridge.
fn blend_zero(src: &str, main: &side::Fragment, req: &Value) -> Result<Value> {
    let number = |field: &str| {
        req[field]
            .as_u64()
            .with_context(|| format!("Missing blend {field}"))
    };
    let slot = number("slot")?;
    if src.contains("dm_blend0(") || src.contains(&format!("[[buffer({slot})]]")) {
        return Ok(Value::Null);
    }
    let Some(fields) = pattern!(r"(?s)struct main0_out\s*\{(.*?)\};").captures(src) else {
        return Ok(Value::Null);
    };
    let bits = number("bits")?;
    let rounding = number("rounding")?;
    let mut colours = String::new();
    let member = pattern!(r"(?m)^\s*(\w+)\s+(\w+)\s*\[\[color\((\d+)\)\]\];");
    for m in member.captures_iter(&fields[1]) {
        if &m[1] != "float4" {
            continue;
        }
        let index = u128::from(m[3].parse::<u64>()?);
        let mask = index * u128::from(bits);
        let round = index * u128::from(rounding);
        let name = &m[2];
        writeln!(
            colours,
            "    dm_o.{name} = dm_rop(dm_bz(dm_o.{name}, m >> {mask}u), r >> {round}u);"
        )?;
    }
    if colours.is_empty() {
        return Ok(Value::Null);
    }
    let body = &src[main.head..main.end];
    let mut count = 0usize;
    let guarded = pattern!(r"(?m)^([ \t]*)return out;$").replace_all(body, |m: &Captures| {
        count += 1;
        format!("{}{BLEND}\n{}", &m[1], &m[0])
    });
    if count == 0 || count != pattern!(r"\breturn\b").find_iter(body).count() {
        return Ok(Value::Null);
    }
    let param = req["param"].as_str().context("Missing blend parameter")?;
    let mut tail = String::from("\n");
    tail.push_str(&src[main.start..main.head - 1]);
    if !main.params.is_empty() {
        tail.push_str(", ");
    }
    tail.push_str(param);
    tail.push(')');
    tail.push_str(&guarded);
    tail.push_str(&src[main.end..]);
    Ok(Value::Array(vec![
        Value::String(src[..main.start].to_owned()),
        Value::String(colours),
        Value::String(tail),
        count.into(),
    ]))
}

pub(crate) fn run(action: &str, req: &Value) -> Result<Value> {
    let src = req["msl"].as_str().context("Missing fragment MSL")?;
    match action {
        "discard_outputs" | "discard_unify" | "discard_late" if !src.contains(DISCARD) => {
            return Ok(Value::Null);
        }
        "discard_outputs" | "discard_unify" | "discard_late" | "blend_zero" => (),
        _ => bail!("Unknown fragment discard pass {action}"),
    }
    if side::body(src).is_some() {
        return Ok(Value::Null);
    }
    let Ok(Some(main)) = side::entry(src, "main0") else {
        return Ok(Value::Null);
    };
    if main.ret != "main0_out" && !(main.ret == "void" && action == "discard_unify") {
        return Ok(Value::Null);
    }
    if action == "blend_zero" {
        return blend_zero(src, &main, req);
    }
    if let Some((body, count)) = rewrite(src, &main, action) {
        let mut out = String::with_capacity(src.len() + body.len() - (main.end - main.head));
        out.push_str(&src[..main.head]);
        out.push_str(&body);
        out.push_str(&src[main.end..]);
        return Ok(Value::Array(vec![Value::String(out), count.into()]));
    }
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn shader(statements: &str) -> String {
        format!(
            "// \u{03bc}\nstruct main0_out\n{{\n    float4 c [[color(3)]];\n}};\n\
            fragment main0_out main0()\n{{\n{DECL}\n{statements}\n    out.c = float4(1);\n    return out;\n}}\n"
        )
    }

    const DISCARD_IF: &str =
        "    bool _1 = in.x < 0;\n    if (_1)\n    {\n        discard_fragment();\n    }";

    #[test]
    fn recomputed_predicates_respect_aliases() -> Result<()> {
        let src = shader(&format!(
            "{DISCARD_IF}\n    bool _2 = in.x < 0;\n    if (_2)\n    {{\n        out.c = float4(0);\n        {BLEND}\n        {RETURN}\n    }}"
        ));
        let clean = run("discard_outputs", &json!({"msl":src}))?;
        assert_eq!(clean[1], 1);
        let expected = src.replace(
            &format!("        out.c = float4(0);\n        {BLEND}\n"),
            "",
        );
        assert_eq!(clean[0], expected);
        for mutable in ["    change(&_1);", "    _2 = false;"] {
            let changed = src.replace("    if (_2)", &format!("{mutable}\n    if (_2)"));
            assert!(run("discard_outputs", &json!({"msl":changed}))?.is_null());
        }
        Ok(())
    }

    #[test]
    fn loop_wrap_depends_on_sample_lod() -> Result<()> {
        let src = shader(&format!(
            "{DISCARD_IF}\n    for (int j = 0; j < count; ++j)\n    {{\n        step();\n    }}\n    float4 v = t.sample(s, uv);\n"
        ));
        let result = run("discard_unify", &json!({"msl":src}))?;
        let rewritten = result[0].as_str().unwrap();
        assert_eq!(result[1], 1);
        assert!(
            rewritten
                .contains("if (!simd_all(dm_disc))\n    {\n    for (int j = 0; j < count; ++j)")
        );
        assert!(rewritten.contains("t.sample(s, uv);\n    if (!dm_disc)"));
        assert_eq!(rewritten.matches(DISCARD).count(), 1);
        for lod in ["level(1)", "gradient2d(dx, dy)"] {
            let explicit = src.replace("s, uv", &format!("s, uv, {lod}"));
            assert!(run("discard_unify", &json!({"msl":explicit}))?.is_null());
        }
        Ok(())
    }

    #[test]
    fn sampling_and_writes_use_top_level_arguments() {
        let helpers = HashSet::new();
        for sample in [
            "t.sample(s, f(level(0)), uv)",
            "t.sample_compare(s, uv,",
            "t.sample(s, uv, bias(2))",
        ] {
            assert!(convergent(sample, &helpers), "{sample}");
        }
        assert!(!hard_barrier("b._m0[i] == 5;"));
        assert!(hard_barrier("b._m0[i] += 5;"));
        assert!(writes_memory("device uint* writable;"));
        assert!(!writes_memory("const device uint* input;"));
    }

    #[test]
    fn late_discard_refuses_lane_queries_and_side_effects() -> Result<()> {
        let src = shader(DISCARD_IF);
        let result = run("discard_late", &json!({"msl":src}))?;
        assert_eq!(result[1], 1);
        let rewritten = result[0].as_str().unwrap();
        assert!(rewritten.contains("dm_late = true;"));
        assert!(run("discard_late", &json!({"msl":rewritten}))?.is_null());
        for unsafe_op in [
            "tex.write(v, p);",
            "simd_any(ok);",
            "quad_all(ok);",
            "return out;",
        ] {
            let changed = shader(&format!("{DISCARD_IF}\n    {unsafe_op}"));
            assert!(run("discard_late", &json!({"msl":changed}))?.is_null());
        }
        Ok(())
    }

    #[test]
    fn blend_uses_colour_indices_and_guards_every_exit() -> Result<()> {
        let fields = |src: String| json!({"msl":src,"slot":29,"bits":2,"rounding":3,"param":"constant uint& mask"});
        let src = shader("    // sample");
        let result = run("blend_zero", &fields(src.clone()))?;
        assert_eq!(result[3], 1);
        assert_eq!(
            result[1],
            "    dm_o.c = dm_rop(dm_bz(dm_o.c, m >> 6u), r >> 9u);\n"
        );
        let tail = result[2].as_str().unwrap();
        assert!(tail.contains("main0(constant uint& mask)"));
        assert!(tail.contains(&format!("{BLEND}\n    {RETURN}")));
        let inline = src.replace("// sample", "if (ok) return out;");
        assert!(run("blend_zero", &fields(inline))?.is_null());
        Ok(())
    }
}
