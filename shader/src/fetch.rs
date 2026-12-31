//! Framebuffer fetch for translated Metal. Preserve the builder's assignment
//! proofs, site priority and exact generated text, including function constants.
//! The host verifies the final UV mapping and texture dimensions at draw time.
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fmt::Write,
    sync::LazyLock,
};

macro_rules! rx {
    ($pat:expr) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($pat).unwrap());
        &*RE
    }};
}

fn unqualified(text: &str, start: usize) -> bool {
    !text[..start].ends_with(|c: char| c == '.' || c == '_' || c.is_alphanumeric())
}

// Index the whole body once. A name may be assigned in another branch,
// even after the site at which it is read.
fn unique(body: &str) -> HashMap<&str, bool> {
    let mut names = HashMap::new();
    for m in rx!(r"_\d+ = ").find_iter(body) {
        if unqualified(body, m.start()) {
            let id = &body[m.start()..m.end() - 3];
            names
                .entry(id)
                .and_modify(|once| *once = false)
                .or_insert(true);
        }
    }
    names
}

fn output(msl: &str) -> Option<&str> {
    let open = rx!(r"struct main0_out\s*\{").find(msl)?;
    Some(msl[open.end()..].split_once("};")?.0)
}

fn locations(fields: &str, semicolon: bool) -> HashMap<&str, u64> {
    rx!(r"float4 (m_\d+) \[\[user\(locn(\d+)\)\]\]")
        .captures_iter(fields)
        .filter_map(|m| {
            if semicolon && !fields[m.get(0)?.end()..].starts_with(';') {
                return None;
            }
            Some((m.get(1)?.as_str(), m[2].parse().ok()?))
        })
        .collect()
}

// A linear form over (position.x, position.y, position.w, 1). Products
// are admissible only when one operand is constant.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Form([f64; 4]);

impl Form {
    fn symbol(i: usize) -> Self {
        let mut form = Self([0.0; 4]);
        form.0[i] = 1.0;
        form
    }

    fn constant(self) -> Option<f64> {
        (self.0[..3] == [0.0; 3]).then_some(self.0[3])
    }

    fn scale(self, k: f64) -> Self {
        Self(self.0.map(|x| x * k))
    }

    fn add(self, rhs: Self) -> Self {
        Self(std::array::from_fn(|i| self.0[i] + rhs.0[i]))
    }

    fn mul(self, rhs: Self) -> Option<Self> {
        if let Some(k) = self.constant() {
            Some(rhs.scale(k))
        } else {
            Some(self.scale(rhs.constant()?))
        }
    }
}

#[derive(Clone, Copy)]
struct Assignment<'a> {
    line: usize,
    depth: i32,
    expr: Option<&'a str>,
}

struct Expression<'a, 'b> {
    rest: &'a str,
    positions: &'b [Assignment<'a>; 3],
    symbols: &'b HashMap<&'a str, Form>,
    values: &'b HashMap<&'a str, (usize, Form)>,
    at: usize,
}

#[derive(Clone, Copy)]
enum Operator {
    Group,
    Fma(u8),
    Neg,
    Add,
    Sub,
    Mul,
    Div,
}

impl Operator {
    fn precedence(self) -> u8 {
        match self {
            Self::Group | Self::Fma(_) => 0,
            Self::Add | Self::Sub => 1,
            Self::Mul | Self::Div => 2,
            Self::Neg => 3,
        }
    }

    fn apply(self, values: &mut Vec<Form>) -> Option<()> {
        let rhs = values.pop()?;
        let result = match self {
            Self::Neg => rhs.scale(-1.0),
            Self::Add => values.pop()?.add(rhs),
            Self::Sub => values.pop()?.add(rhs.scale(-1.0)),
            Self::Mul => values.pop()?.mul(rhs)?,
            Self::Div => {
                let k = rhs.constant()?;
                if k == 0.0 {
                    return None;
                }
                values.pop()?.scale(1.0 / k)
            }
            Self::Fma(2) => {
                let factor = values.pop()?;
                values.pop()?.mul(factor)?.add(rhs)
            }
            _ => return None,
        };
        values.push(result);
        Some(())
    }
}

impl Expression<'_, '_> {
    fn operand(&self, token: &str) -> Option<Form> {
        if token.starts_with("out.") {
            let i = "xyw".find(token.chars().last()?)?;
            return (self.positions[i].line < self.at).then(|| Form::symbol(i));
        }
        if token.starts_with('_') {
            if let Some(form) = self.symbols.get(token) {
                return Some(*form);
            }
            let &(line, form) = self.values.get(token)?;
            return (line < self.at).then_some(form);
        }
        Some(Form([
            0.0,
            0.0,
            0.0,
            token.trim_end_matches('f').parse().ok()?,
        ]))
    }

    // Use explicit stacks so large expressions and chains of assignments
    // never consume the shader worker's call stack. Each fma delimiter
    // tracks the number of completed arguments inside that call.
    fn evaluate(self) -> Option<Form> {
        let mut values = Vec::new();
        let mut ops = Vec::new();
        let mut rest = self.rest;
        let mut operand = true;
        while !rest.is_empty() {
            rest = rest.trim_start();
            if operand {
                let token = rx!(
                    r"^(?:out\.gl_Position\.[xyzw]|_\d+|\d+\.\d*(?:e[+-]?\d+)?f?|\d+f?|fma|[-(])"
                )
                .find(rest)?;
                rest = &rest[token.end()..];
                match token.as_str() {
                    "-" => ops.push(Operator::Neg),
                    "(" => ops.push(Operator::Group),
                    "fma" => {
                        rest = rest.trim_start().strip_prefix('(')?;
                        ops.push(Operator::Fma(0));
                    }
                    t => {
                        values.push(self.operand(t)?);
                        operand = false;
                    }
                }
                continue;
            }
            let next = match *rest.as_bytes().first()? {
                b'+' => Operator::Add,
                b'-' => Operator::Sub,
                b'*' => Operator::Mul,
                b'/' => Operator::Div,
                b',' | b')' => Operator::Group,
                _ => return None,
            };
            let min = next.precedence().max(1);
            while ops.last().is_some_and(|op| op.precedence() >= min) {
                ops.pop()?.apply(&mut values)?;
            }
            let ch = rest.as_bytes()[0];
            rest = &rest[1..];
            operand = ch != b')';
            match ch {
                b')' => match ops.pop()? {
                    Operator::Group => (),
                    op @ Operator::Fma(2) => op.apply(&mut values)?,
                    _ => return None,
                },
                b',' => match ops.last_mut()? {
                    Operator::Fma(n) if *n < 2 => *n += 1,
                    _ => return None,
                },
                _ => ops.push(next),
            }
        }
        if operand {
            return None;
        }
        while let Some(op) = ops.pop() {
            if op.precedence() == 0 {
                return None;
            }
            op.apply(&mut values)?;
        }
        (values.len() == 1).then(|| values[0])
    }
}

fn entry_screen(body: &str, loc: &HashMap<&str, u64>) -> Option<BTreeSet<u64>> {
    if rx!(r"\breturn\b").find_iter(body).count() != 1
        || !body
            .strip_suffix('\n')
            .unwrap_or(body)
            .ends_with("\n    return out;")
    {
        return None;
    }
    let mut depth = 0;
    let mut decl = Vec::new();
    let mut last = HashMap::new();
    let mut lines = body.split('\n').map(str::trim).enumerate().peekable();
    while let Some((line, s)) = lines.next() {
        match s {
            "{" => {
                depth += 1;
                continue;
            }
            "}" => {
                depth -= 1;
                continue;
            }
            "" => continue,
            _ => {}
        }
        if rx!(r"^(?:if|else|for|while|do|switch)\b").is_match(s)
            && !matches!(lines.peek(), Some((_, "{")))
        {
            return None;
        }
        let assignment = |expr| Assignment { line, depth, expr };
        if let Some((_, [name, rhs])) = rx!(r"^(?:float|int|uint|bool|half) (_\d+) = (.+);$")
            .captures(s)
            .map(|m| m.extract())
        {
            decl.push((name, assignment(Some(rhs))));
        } else if let Some((_, [name, component, rhs])) =
            rx!(r"^out\.(gl_Position|m_\d+)\.([xyzw]) = (.+);$")
                .captures(s)
                .map(|m| m.extract())
        {
            last.insert((name, component.as_bytes()[0]), assignment(Some(rhs)));
        } else if let Some((_, [name, rhs])) = rx!(r"^out\.(gl_Position|m_\d+) = float4\((.+)\);$")
            .captures(s)
            .map(|m| m.extract())
        {
            let mut parts = rhs.split(',').map(str::trim);
            let four = parts.clone().count() == 4;
            for &c in b"xyzw" {
                last.insert(
                    (name, c),
                    assignment(if four { parts.next() } else { None }),
                );
            }
        }
    }
    let position = |c| {
        last.get(&("gl_Position", c))
            .copied()
            .filter(|a| a.depth == 0)
    };
    let positions = [position(b'x')?, position(b'y')?, position(b'w')?];
    let mut symbols = HashMap::new();
    for (i, p) in positions.iter().enumerate() {
        let name = p.expr?;
        if rx!(r"^_\d+$").is_match(name) {
            symbols.insert(name, Form::symbol(i));
        }
    }
    // Work backwards from the final varying components. Only evaluate
    // declarations they can read, in original statement order. Most lines in
    // a large vertex shader have no bearing on the screen-space proof.
    fn dependencies(expr: &str) -> impl Iterator<Item = &str> {
        rx!(r"_\d+").find_iter(expr).map(|m| m.as_str())
    }
    let mut needed = HashSet::new();
    for (&(member, c), a) in &last {
        if loc.contains_key(member)
            && c != b'z'
            && a.depth == 0
            && let Some(expr) = a.expr
        {
            needed.extend(dependencies(expr));
        }
    }
    let once = unique(body);
    let mut live = Vec::new();
    for (name, a) in decl.into_iter().rev() {
        if needed.is_empty() {
            break;
        }
        if needed.remove(name) && once.get(name) == Some(&true) && !symbols.contains_key(name) {
            let expr = a.expr?;
            needed.extend(dependencies(expr));
            live.push((name, a.line, expr));
        }
    }
    let mut values = HashMap::new();
    for (name, at, rest) in live.into_iter().rev() {
        let expr = Expression {
            rest,
            positions: &positions,
            symbols: &symbols,
            values: &values,
            at,
        };
        if let Some(form) = expr.evaluate() {
            values.insert(name, (at, form));
        }
    }
    let mut got = BTreeSet::new();
    for (&member, &k) in loc {
        let expected = [
            (b'x', Form([0.5, 0.0, 0.5, 0.0])),
            (b'y', Form([0.0, -0.5, 0.5, 0.0])),
            (b'w', Form::symbol(2)),
        ];
        if expected.into_iter().all(|(c, want)| {
            let Some(a) = last.get(&(member, c)) else {
                return false;
            };
            a.depth == 0
                && a.expr.and_then(|rest| {
                    Expression {
                        rest,
                        positions: &positions,
                        symbols: &symbols,
                        values: &values,
                        at: a.line,
                    }
                    .evaluate()
                }) == Some(want)
        }) {
            got.insert(k);
        }
    }
    Some(got)
}

pub(crate) fn screen_varyings(msl: &str) -> BTreeSet<u64> {
    let loc = locations(output(msl).unwrap_or_default(), false);
    let mut result = BTreeSet::new();
    if loc.is_empty() {
        return result;
    }
    let entries = rx!(r"(?s)\nvertex main0_out \w+\(.*?\)\n\{\n(.*?)\n\}\n");
    for (i, m) in entries.captures_iter(msl).enumerate() {
        let Some(got) = entry_screen(&m[1], &loc) else {
            return BTreeSet::new();
        };
        if i == 0 {
            result = got;
        } else {
            result.retain(|k| got.contains(k));
        }
        if result.is_empty() {
            break;
        }
    }
    result
}

// Track fragment x/y, a varying-derived divisor and a complete screen UV.
// In nested blocks a write merges with the previously visible value.
fn screen_uv(body: &str) -> HashSet<&str> {
    const RECIP: u8 = 4;
    const SCREEN: u8 = 8;
    if !body.contains("gl_FragCoord.") && !body.contains('/') {
        return HashSet::new();
    }
    let mut varying = HashSet::new();
    let mut flags: HashMap<&str, u8> = HashMap::new();
    let mut depth = -1;
    for line in body.lines().map(str::trim) {
        match line {
            "{" => {
                depth += 1;
                continue;
            }
            "}" => {
                depth -= 1;
                continue;
            }
            "" => continue,
            _ => {}
        }
        let Some(m) =
            rx!(r"^(?:(?:float|half|int|uint)[234]?\s+)?(_\d+)\s*=\s*(.+);$").captures(line)
        else {
            continue;
        };
        let (_, [name, rhs]) = m.extract();
        let refs = rx!(r"\b_\d+\b").find_iter(rhs).map(|v| v.as_str());
        let mut depends = rhs.contains("in.m_");
        let mut inherited = 0;
        for k in refs {
            depends |= varying.contains(k);
            if let Some(v) = flags.get(k) {
                inherited |= v;
            }
        }
        if depends {
            varying.insert(name);
        } else if depth == 0 {
            varying.remove(name);
        }
        let mut bits = 0;
        if let Some(p) = rx!(r"^float2\(\s*(_\d+)\s*,\s*(_\d+)\s*\)$").captures(rhs) {
            let a = flags.get(&p[1]).copied().unwrap_or(0);
            let b = flags.get(&p[2]).copied().unwrap_or(0);
            if (a & 3 != 0 && b & 3 != 0 && (a | b) & 3 == 3) || a & b & RECIP != 0 {
                bits |= SCREEN;
            }
        } else {
            if rhs.contains("gl_FragCoord.") {
                for m in rx!(r"\bgl_FragCoord\.([xyzw]+)\b").captures_iter(rhs) {
                    bits |= match (m[1].contains('x'), m[1].contains('y')) {
                        (true, true) => SCREEN,
                        (true, false) => 1,
                        (false, true) => 2,
                        _ => 0,
                    };
                }
            }
            if rhs.contains('/')
                && rx!(r"/\s*(_\d+|in\.m_\d+\.[xyzw])\b")
                    .captures_iter(rhs)
                    .any(|m| m[1].starts_with("in.m_") || varying.contains(&m[1]))
            {
                bits |= RECIP;
            }
            bits |= inherited;
        }
        if depth != 0 {
            bits |= flags.get(name).copied().unwrap_or(0);
        }
        if bits == 0 {
            flags.remove(name);
        } else {
            flags.insert(name, bits);
        }
    }
    flags
        .into_iter()
        .filter_map(|(name, f)| (f & SCREEN != 0).then_some(name))
        .collect()
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Read {
    Varying(u64),
    Projective(u64),
    Pixel([[u64; 3]; 2]),
    Tiled,
}

impl Read {
    fn priority(self) -> u8 {
        match self {
            Self::Pixel(_) | Self::Projective(_) => 0,
            Self::Tiled => 1,
            Self::Varying(_) => 2,
        }
    }

    fn record(self, fc: usize, reg: i64) -> Value {
        // Preserve the Python insertion order in the on-disk reflection.
        let mut pairs = vec![json!(["fc", fc]), json!(["tex_reg", reg])];
        match self {
            Self::Varying(k) => pairs.push(json!(["varying_locn", k])),
            Self::Projective(k) => {
                pairs.push(json!(["varying_locn", k]));
                pairs.push(json!(["proj", 1]));
            }
            Self::Pixel(p) => pairs.push(json!(["frag_pos", p])),
            Self::Tiled => pairs.push(json!(["tiled", 1])),
        }
        Value::Array(pairs)
    }
}

struct Coordinates<'a> {
    loc: HashMap<&'a str, u64>,
    scalar: HashMap<&'a str, &'a str>,
    inputs: HashMap<(&'a str, char), &'a str>,
    pair: HashMap<&'a str, [&'a str; 2]>,
    once: HashMap<&'a str, bool>,
    uv: HashSet<&'a str>,
}

impl<'a> Coordinates<'a> {
    fn new(msl: &'a str, body: &'a str) -> Self {
        let fields = msl
            .split_once("struct main0_in")
            .map_or(msl, |(_, s)| s)
            .split("};")
            .next()
            .unwrap_or_default();
        let mut scalar = HashMap::new();
        let mut inputs = HashMap::new();
        for m in rx!(r"float (_\d+) = ([^;\n]+);").captures_iter(body) {
            let (_, [name, expr]) = m.extract();
            scalar.entry(name).or_insert(expr);
            if expr.starts_with("in.m_")
                && let Some(input) = rx!(r"^in\.(m_\d+)\.([xyw])$").captures(expr)
            {
                let (_, [member, comp]) = input.extract();
                inputs
                    .entry((name, char::from(comp.as_bytes()[0])))
                    .or_insert(member);
            }
        }
        let mut pair = HashMap::new();
        for m in rx!(r"float2 (_\d+) = float2\((_\d+), (_\d+)\);").captures_iter(body) {
            let (_, [name, x, y]) = m.extract();
            pair.entry(name).or_insert([x, y]);
        }
        Self {
            loc: locations(fields, true),
            scalar,
            inputs,
            pair,
            once: unique(body),
            uv: screen_uv(body),
        }
    }

    fn single(&self, var: &str) -> Option<&'a str> {
        if self.once.get(var) != Some(&true) {
            return None;
        }
        self.scalar.get(var).copied()
    }

    fn member(&self, var: &str, comp: char, single: bool) -> Option<&'a str> {
        if single && self.once.get(var) != Some(&true) {
            return None;
        }
        let &name = self.inputs.get(&(var, comp))?;
        self.loc.contains_key(name).then_some(name)
    }

    fn projection(&self, var: &str, comp: char) -> Option<&'a str> {
        let expr = self.single(var)?;
        if let Some((a, b)) = expr.split_once(" * ") {
            for (x, r) in [(a, b), (b, a)] {
                if let Some(w) = self.single(r).and_then(|s| s.strip_prefix("1.0 / "))
                    && let Some(name) = self.member(x, comp, true)
                    && self.member(w, 'w', true) == Some(name)
                {
                    return Some(name);
                }
            }
            None
        } else {
            let (x, w) = expr.split_once(" / ")?;
            let name = self.member(x, comp, true)?;
            (self.member(w, 'w', true) == Some(name)).then_some(name)
        }
    }

    fn pixel(&self, var: &str, comp: char) -> Option<[u64; 3]> {
        const SCALE: &str = "(*spvDescriptorSet0.support_buffer)._m5[0].x";
        let (a, b) = self.single(var)?.split_once(" * ")?;
        let coord = if comp == 'x' {
            "gl_FragCoord.x"
        } else {
            "gl_FragCoord.y"
        };
        for (p, u) in [(a, b), (b, a)] {
            let Some(m) =
                rx!(r"^\(\*spvDescriptorSet0\.fp_c(\d+)\)\._m0\[(\d+)\]\.([xyzw])$").captures(u)
            else {
                continue;
            };
            let expr = self.single(p)?;
            if expr == coord
                || expr.split_once(" / ").is_some_and(|(f, s)| {
                    self.single(f) == Some(coord) && self.single(s) == Some(SCALE)
                })
            {
                return Some([
                    m[1].parse::<u64>().ok()?.checked_sub(3)?,
                    m[2].parse().ok()?,
                    "xyzw".find(&m[3])? as u64,
                ]);
            }
        }
        None
    }

    fn read(&self, var: &str, allow_tiled: bool) -> Option<Read> {
        if let Some(&[x, y]) = self.pair.get(var) {
            if let Some(name) = self.member(x, 'x', false)
                && self.member(y, 'y', false) == Some(name)
            {
                return Some(Read::Varying(self.loc[name]));
            }
            if let Some(name) = self.projection(x, 'x')
                && self.projection(y, 'y') == Some(name)
            {
                return Some(Read::Projective(self.loc[name]));
            }
            if let (Some(u), Some(v)) = (self.pixel(x, 'x'), self.pixel(y, 'y')) {
                return Some(Read::Pixel([u, v]));
            }
        }
        (allow_tiled || self.uv.contains(var)).then_some(Read::Tiled)
    }
}

// A complete border correction must be replaced as a unit: applying the
// correction to a tile read would transform the colour twice.
fn border_span(
    body: &str,
    start: usize,
    end: usize,
    member: &str,
    var: &str,
    border: &str,
    twin: &str,
) -> Option<(usize, usize)> {
    let before = body[..start].strip_suffix("dm_bs(")?;
    let tail = body[end..].strip_prefix(&format!(", spvDescriptorSet0.{border}, "))?;
    let digits = rx!(r"^\d+").find(tail)?;
    let suffix = format!(
        "u, spvDescriptorSet0.{member}, spvDescriptorSet0.{member}Smplr{twin}, select({var}, float2(0.0), isnan({var})))"
    );
    let after = tail[digits.end()..].strip_prefix(&suffix)?;
    Some((before.len(), body.len() - after.len()))
}

#[derive(Clone, Copy)]
struct Site {
    start: usize,
    end: usize,
    key: (i64, Read),
}

fn sites(msl: &str, body: &str, regs: &HashMap<&str, i64>, fields: &Value) -> Result<Vec<Site>> {
    if regs.is_empty() || !body.contains(".sample(") {
        return Ok(Vec::new());
    }
    let border = text(fields, "border")?;
    let twin = text(fields, "twin")?;
    let allow = fields["om_only"]
        .as_bool()
        .context("Missing output mapping option")?;
    let pattern = rx!(concat!(
        r"spvDescriptorSet0\.(\w+)\.sample\(spvDescriptorSet0\.(\w+)Smplr, ",
        r"select\((_\d+), float2\(0\.0\), isnan\((_\d+)\)\)\)"
    ));
    let mut coords = None;
    let mut raw = Vec::new();
    for m in pattern.captures_iter(body) {
        let (all, [member, sampler, var, arg]) = m.extract();
        let Some(&reg) = regs.get(member) else {
            continue;
        };
        if member != sampler || arg != var {
            continue;
        }
        let proof = coords.get_or_insert_with(|| Coordinates::new(msl, body));
        let Some(how) = proof.read(var, allow) else {
            continue;
        };
        let offset = m.get(0).unwrap().start();
        let stop = offset + all.len();
        let (start, end) =
            border_span(body, offset, stop, member, var, border, twin).unwrap_or((offset, stop));
        raw.push(Site {
            start,
            end,
            key: (reg, how),
        });
    }
    Ok(raw)
}

const ATTACHMENTS: usize = 8;
type Output<'a> = (&'a str, &'a str, u64);

fn outputs(s: &str) -> Option<Vec<Output<'_>>> {
    let mut at = 0;
    let mut outs = Vec::new();
    for m in rx!(r"(\w+) (m_\d+) \[\[color\((\d+)\)\]\];").captures_iter(s) {
        let range = m.get(0)?;
        if !s[at..range.start()].trim().is_empty() || outs.len() >= ATTACHMENTS {
            return None;
        }
        at = range.end();
        let (_, [ty, name, color]) = m.extract();
        outs.push((ty, name, color.parse().ok()?));
    }
    (!outs.is_empty() && s[at..].trim().is_empty()).then_some(outs)
}

fn constants(calls: usize, outputs: usize) -> Result<String> {
    let mut result = String::new();
    for i in 0..calls {
        writeln!(result, "constant int FX_{i} [[function_constant({i})]];")?;
    }
    for k in 0..ATTACHMENTS {
        writeln!(
            result,
            "constant bool FB_{k} [[function_constant({})]];",
            32 + k
        )?;
    }
    for j in 0..outputs {
        for k in 0..ATTACHMENTS {
            writeln!(
                result,
                "constant bool OM_{j}_{k} [[function_constant({})]];",
                64 + ATTACHMENTS * j + k
            )?;
        }
    }
    Ok(result)
}

fn entry(out: &mut String, e: &Value, calls: usize, outputs: &[Output<'_>]) -> Result<()> {
    out.push_str("\nstruct main0_out_f\n{\n");
    for (j, (ty, name, _)) in outputs.iter().enumerate() {
        for k in 0..ATTACHMENTS {
            writeln!(
                out,
                "    {ty} {name}_at{k} [[color({k}), function_constant(OM_{j}_{k})]];"
            )?;
        }
    }
    write!(
        out,
        "}};\n\n{}fragment main0_out_f main0_f(",
        text(e, "attr")?
    )?;
    for param in e["params"].as_array().context("Missing entry parameters")? {
        write!(
            out,
            "{}, ",
            param.as_str().context("Invalid entry parameter")?
        )?;
    }
    for k in 0..ATTACHMENTS {
        if k != 0 {
            out.push_str(", ");
        }
        write!(
            out,
            "float4 fb{k} [[color({k}), function_constant(FB_{k})]]"
        )?;
    }
    out.push_str(")\n{\n");
    if calls != 0 {
        for k in 0..ATTACHMENTS {
            writeln!(
                out,
                "    float4 _fb{k} = float4(0.0);\n    if (FB_{k}) _fb{k} = fb{k};"
            )?;
        }
    }
    let args = text(e, "args")?;
    write!(out, "    main0_out r = dm_body_main0({args}")?;
    if calls != 0 {
        for i in 0..calls {
            if i != 0 || !args.is_empty() {
                out.push_str(", ");
            }
            write!(out, "FX_{i}")?;
        }
        for k in 0..ATTACHMENTS {
            write!(out, ", _fb{k}")?;
        }
    }
    out.push_str(");\n    main0_out_f out = {};\n");
    for (j, (_, name, _)) in outputs.iter().enumerate() {
        for k in 0..ATTACHMENTS {
            writeln!(out, "    if (OM_{j}_{k}) out.{name}_at{k} = r.{name};")?;
        }
    }
    out.push_str("    return out;\n}\n");
    Ok(())
}

fn callers(out: &mut String, rest: &str, calls: usize) -> Result<()> {
    let off = "-1, ".repeat(calls) + &["float4(0.0)"; ATTACHMENTS].join(", ");
    let mut at = 0;
    for m in rx!(r"\bdm_body_main0\(").find_iter(rest) {
        let mut depth = 1;
        let close = rest[m.end()..]
            .match_indices(['(', ')'])
            .find_map(|(i, p)| {
                depth += if p == "(" { 1 } else { -1 };
                (depth == 0).then_some(i + m.end())
            })
            .context("Unclosed shared shader call")?;
        out.push_str(
            rest.get(at..close)
                .context("Overlapping shared shader calls")?,
        );
        if !rest[m.end()..close].trim().is_empty() {
            out.push_str(", ");
        }
        out.push_str(&off);
        at = close;
    }
    out.push_str(&rest[at..]);
    Ok(())
}

// dmsh_side reports Python character offsets. On non-ASCII sources resolve
// them to byte boundaries in one forward scan.
fn offsets(msl: &str, span: &Value) -> Result<[usize; 3]> {
    let mut offsets: [usize; 3] = serde_json::from_value(span.clone())?;
    let [start, head, end] = offsets;
    ensure!(
        start < head && head <= end && end <= msl.len(),
        "Invalid shared body span"
    );
    if !msl.is_ascii() {
        let mut chars = msl
            .char_indices()
            .map(|(i, _)| i)
            .chain([msl.len()])
            .peekable();
        let mut prev = 0;
        for at in &mut offsets {
            for _ in prev..*at {
                chars.next().context("Invalid shared body offset")?;
            }
            prev = *at;
            *at = *chars.peek().context("Invalid shared body end")?;
        }
    }
    Ok(offsets)
}

fn fold(msl: &str, fields: &Value) -> Result<Value> {
    let [start, head, end] = offsets(msl, &fields["span"])?;
    let body = &msl[head..end];
    let tex: HashSet<_> = rx!(r"texture2d<float> (\w+) \[\[id\(\d+\)\]\];")
        .captures_iter(msl)
        .map(|m| m.get(1).unwrap().as_str())
        .collect();
    let mut regs = HashMap::new();
    for b in fields["bindings"].as_array().context("Missing bindings")? {
        if b[0] == fields["texture"]
            && let (Some(name), Some(reg)) = (b[1].as_str(), b[2].as_i64())
            && tex.contains(name)
        {
            regs.insert(name, reg);
        }
    }

    // At most 32 function constants, shared across sites with identical
    // registers and coordinates. Within a priority keep source order.
    let raw = sites(msl, body, &regs, fields)?;
    let mut slots = HashMap::new();
    let mut calls = Vec::new();
    for p in 0..3 {
        for site in &raw {
            if calls.len() == 32 {
                break;
            }
            let (reg, how) = site.key;
            if how.priority() == p
                && let std::collections::hash_map::Entry::Vacant(slot) = slots.entry(site.key)
            {
                slot.insert(calls.len());
                calls.push(how.record(calls.len(), reg));
            }
        }
    }
    if calls.is_empty() && fields["om_only"] != true {
        return Ok(json!([null, "no rewritable sample"]));
    }
    let Some(s) = output(msl) else {
        return Ok(json!([null, "no output struct"]));
    };
    let Some(outs) = outputs(s) else {
        return Ok(json!([
            null,
            "the output struct is not plain color outputs (or has more than 8)"
        ]));
    };

    const USING: &str = "using namespace metal;\n";
    let Some((prefix, tail)) = msl[..start].split_once(USING) else {
        return Ok(json!([null, "no using namespace metal"]));
    };
    let mut out = String::with_capacity(msl.len() + 4096);
    writeln!(out, "{prefix}{USING}")?;
    out.push_str(&constants(calls.len(), outs.len())?);
    out.push_str(tail);

    let mut converted: HashMap<i64, usize> = HashMap::new();
    if calls.is_empty() {
        out.push_str(&msl[start..]);
    } else {
        let sig = msl[start..head]
            .strip_suffix(')')
            .context("Missing shared parameters")?;
        out.push_str(sig);
        for i in 0..calls.len() {
            if i != 0 || !sig.ends_with('(') {
                out.push_str(", ");
            }
            write!(out, "int fx{i}")?;
        }
        for k in 0..ATTACHMENTS {
            write!(out, ", float4 fb{k}")?;
        }
        out.push(')');
        let mut at = 0;
        for site in raw {
            let Some(i) = slots.get(&site.key) else {
                continue;
            };
            out.push_str(&body[at..site.start]);
            out.push('(');
            for k in 0..ATTACHMENTS {
                write!(out, "fx{i} == {k} ? fb{k} : ")?;
            }
            out.push_str(&body[site.start..site.end]);
            out.push(')');
            at = site.end;
            *converted.entry(site.key.0).or_default() += 1;
        }
        out.push_str(&body[at..]);
        callers(&mut out, &msl[end..], calls.len())?;
    }
    entry(&mut out, &fields["entry"], calls.len(), &outs)?;
    // The runtime must not switch a texture that is also sampled normally.
    let mut mixed = BTreeSet::new();
    for (name, reg) in regs {
        if body.matches(&format!("spvDescriptorSet0.{name}.")).count()
            > converted.get(&reg).copied().unwrap_or(0)
        {
            mixed.insert(reg);
        }
    }
    let outputs = outs
        .iter()
        .map(|(ty, _, c)| json!({"color": c, "type": ty}))
        .collect::<Vec<_>>();
    let metadata = json!({"calls": calls, "mixed_regs": mixed, "outputs": outputs});
    Ok(Value::Array(vec![Value::String(out), metadata]))
}

fn text<'a>(obj: &'a Value, field: &str) -> Result<&'a str> {
    obj[field]
        .as_str()
        .with_context(|| format!("Missing fetch field {field}"))
}

pub(crate) fn run(action: &str, req: &Value) -> Result<Value> {
    let msl = text(req, "msl")?;
    match action {
        "fold" => fold(msl, req),
        "screen" => Ok(json!(screen_varyings(msl))),
        "uv" => Ok(json!(screen_uv(msl))),
        "once" => {
            let needle = format!("{} = ", text(req, "name")?);
            Ok(json!(
                msl.match_indices(&needle)
                    .filter(|(at, _)| unqualified(msl, *at))
                    .take(2)
                    .count()
                    == 1
            ))
        }
        _ => bail!("Unknown shader fetch action {action}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_position_must_be_final_and_linear() {
        let source = "struct main0_out { float4 m_9 [[user(locn3)]]; };
vertex main0_out main0()
{
    out.gl_Position = float4(_1, _2, 0, _3);
    float _6 = (_3 - _2) / 2;
    out.m_9.x = fma(0.5, _1, out.gl_Position.w * 5.0e-1f);
    out.m_9.y = _6;
    out.m_9.w = _3;
    return out;
}
";
        assert_eq!(screen_varyings(source), BTreeSet::from([3]));
        let nested = source.replace(
            "(_3 - _2)",
            &format!("{}_3 - _2{}", "(".repeat(512), ")".repeat(512)),
        );
        assert_eq!(screen_varyings(&nested), BTreeSet::from([3]));
        for bad in [
            source.replace(" / 2;", " / 0;"),
            source.replace("fma(0.5,", "fma(0.5, 1,"),
            source.replace("fma(0.5,", "fma(0.5"),
            source.replace("fma(0.5,", "fma(0.5, ("),
            source.replace("(_3 - _2)", "(_3 - _2"),
            source.replace("_3 - _2", "_3 * _2"),
            source.replace("_3 - _2", "_3 + _2"),
            source.replace("    return out;", "    _6 = 1.0;\n    return out;"),
            source.replace(
                "    return out;",
                "    out.gl_Position.w = _3;\n    return out;",
            ),
            source.replace("    return out;", "    if (x) return out;\n    return out;"),
        ] {
            assert!(screen_varyings(&bad).is_empty());
            assert!(screen_varyings(&format!("{source}\n{bad}")).is_empty());
        }
    }

    #[test]
    fn screen_coordinates_track_branches_and_top_level_overwrites() {
        let body = "{
    float _0 = in.m_0.w;
    float _1 = 1.0 / _0;
    float _2 = _1 * 2.0;
    float2 _3 = float2(_1, _2);
    float2 _4 = gl_FragCoord.xy;
    bool _5 = _4 > 0;
    float2 _6 = select(_0, _1, _5);
    {
        _3 = float2(0);
    }
    _4 = float2(0);
}";
        assert_eq!(screen_uv(body), HashSet::from(["_3"]));
    }

    #[test]
    fn projected_reads_require_a_single_definition() {
        let fields = "struct main0_in { float4 m_1 [[user(locn7)]]; };";
        let body = "{
    float _1 = in.m_1.x;
    float _2 = in.m_1.y;
    float _3 = in.m_1.w;
    float _4 = 1.0 / _3;
    float _5 = _1 * _4;
    float _6 = _2 / _3;
    float2 _7 = float2(_5, _6);
}";
        assert_eq!(
            Coordinates::new(fields, body).read("_7", false),
            Some(Read::Projective(7))
        );
        let changed = body.replace("    float2", "    _5 = 0.0;\n    float2");
        assert_eq!(Coordinates::new(fields, &changed).read("_7", false), None);
        assert_eq!(
            Coordinates::new(fields, &changed).read("_7", true),
            Some(Read::Tiled)
        );
    }

    #[test]
    fn character_offsets_and_invalid_requests() -> Result<()> {
        assert_eq!(offsets("ä😀(){}", &json!([2, 4, 6]))?, [6, 8, 10]);
        assert!(offsets("ä😀(){}", &json!([4, 2, 6])).is_err());
        assert!(offsets("ä😀(){}", &json!([0, 4, 8])).is_err());
        assert!(run("fold", &json!({"msl":"shader","span":[2,4,5]})).is_err());
        assert!(run("other", &json!({"msl":"shader"})).is_err());
        Ok(())
    }
}
