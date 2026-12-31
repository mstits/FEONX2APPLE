//! Raster facts for the NVN first-draw and tile-read proofs. Only prove
//! coverage for the scalar subset emitted by SPIRV-Cross. An unsupported
//! expression invalidates the value, so it cannot prove a later store.
//! Driver segment reads use a separate integer grammar for range analysis.
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    sync::LazyLock,
};

macro_rules! re {
    ($pat:literal) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($pat).unwrap());
        &*RE
    }};
}

const POS: [&str; 4] = [
    "out.gl_Position.x",
    "out.gl_Position.y",
    "out.gl_Position.z",
    "out.gl_Position.w",
];
const REMAP: &str = "fma(out.gl_Position.z, 0.5, out.gl_Position.w * 0.5)";

fn branch(body: &str) -> bool {
    re!(r"\b(if|for|while|switch|do)\b").is_match(body)
}

fn clip(body: &str) -> bool {
    body.contains("clip_distance") || body.contains("ClipDistance")
}

fn far_plane(body: &str) -> bool {
    if branch(body) || re!(r"out\.gl_Position(?:\.[xyzw]{2,})?\s*=[^=]").is_match(body) {
        return false;
    }
    let (mut z, mut w) = ("", "");
    for [lane, val] in re!(r"out\.gl_Position\.([zw])\s*=\s*([^;]+);")
        .captures_iter(body)
        .map(|c| c.extract().1)
    {
        if lane == "w" {
            w = val.trim()
        } else if val.trim() != REMAP {
            z = val.trim()
        }
    }
    if z != w || matches!(z, "" | "0.0" | "-0.0") {
        return false;
    }
    if re!(r"^_[0-9]+$").is_match(z) {
        return body
            .match_indices(z)
            .filter(|(at, _)| {
                !body[..*at].ends_with(|c: char| c.is_alphanumeric() || c == '_' || c == '.')
                    && re!(r"^\s*=[^=]").is_match(&body[at + z.len()..])
            })
            .take(2)
            .count()
            == 1;
    }
    float_literal(z).is_some()
}

fn lane(s: &str) -> Option<usize> {
    (s.len() == 1).then(|| "xyzw".find(s))?
}

fn ubo(expr: &str) -> Option<(usize, usize)> {
    let m =
        re!(r"^\(\*spvDescriptorSet0\.vp_c([0-9]+)\)\._m0\[([0-9]+)\](?:\.([xyzw])|\[([0-3])\])$")
            .captures(expr)?;
    let bank: usize = m[1].parse().ok()?;
    let vec: usize = m[2].parse().ok()?;
    let c = if let Some(l) = m.get(3) {
        lane(l.as_str())?
    } else {
        m[4].parse().ok()?
    };
    ((3..=18).contains(&bank) && vec < 4096).then(|| (bank - 3, vec * 16 + c * 4))
}

fn float_literal(expr: &str) -> Option<f32> {
    if !re!(r"^-?[0-9]+\.[0-9]*(?:e[+-]?[0-9]+)?$").is_match(expr) {
        return None;
    }
    Some(expr.parse::<f64>().ok()? as f32)
}

fn matching_end(text: &str, open: u8, close: u8) -> Option<usize> {
    let mut depth = 1;
    text.bytes().position(|b| {
        if b == open {
            depth += 1
        } else if b == close {
            depth -= 1
        }
        depth == 0
    })
}

fn inner(expr: &str) -> Option<&str> {
    let rest = expr.strip_prefix('(')?;
    let end = matching_end(rest, b'(', b')')?;
    (end + 1 == rest.len()).then(|| &rest[..end])
}

fn fma_args(expr: &str) -> Option<[&str; 3]> {
    let args = expr.strip_prefix("fma(")?.strip_suffix(')')?;
    let mut d = 0i32;
    let mut it = args.split(|c| {
        if c == '(' {
            d += 1
        } else if c == ')' {
            d -= 1
        }
        c == ',' && d == 0
    });
    let triple = [it.next()?, it.next()?, it.next()?];
    it.next().is_none().then_some(triple)
}

// Split at the rightmost operator of lowest precedence. Only the driver
// index grammar permits binary operators without spaces on both sides.
#[derive(PartialEq, Eq)]
enum Grammar {
    Position,
    Vertex,
    Driver,
}

fn binary(expr: &str, grammar: Grammar) -> Option<(&str, &str, &str)> {
    let symbolic = grammar == Grammar::Position;
    let spaced = grammar != Grammar::Driver;
    let b = expr.as_bytes();
    let (mut d, mut best, mut out) = (0i32, 7, None);
    for i in (1..b.len()).rev() {
        match b[i] {
            b')' => d += 1,
            b'(' => d -= 1,
            _ => (),
        }
        if d != 0 || spaced && b[i - 1] != b' ' {
            continue;
        }
        let (rank, n) = match b[i] {
            b'|' if !symbolic => (1, 1),
            b'^' if !symbolic => (2, 1),
            b'&' if !symbolic => (3, 1),
            b'<' | b'>' if !symbolic && b.get(i + 1) == Some(&b[i]) => (4, 2),
            b'+' | b'-' => (5, 1),
            b'*' => (6, 1),
            b'/' if grammar == Grammar::Vertex => (6, 1),
            _ => continue,
        };
        if rank < best && (!spaced || b.get(i + n) == Some(&b' ')) {
            best = rank;
            out = Some((&expr[..i], &expr[i..i + n], &expr[i + n..]));
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Number {
    I(i32),
    U(u32),
    F(f32),
}

impl Number {
    fn value(self) -> f64 {
        match self {
            Self::I(x) => x.into(),
            Self::U(x) => x.into(),
            Self::F(x) => x.into(),
        }
    }
    fn bits(self) -> u32 {
        match self {
            Self::I(x) => x as u32,
            Self::U(x) => x,
            Self::F(x) => x.to_bits(),
        }
    }
    fn index(self) -> Option<usize> {
        match self {
            Self::I(x) => x.try_into().ok(),
            Self::U(x) => Some(x as usize),
            Self::F(_) => None,
        }
    }
    fn cast(self, name: &str) -> Option<Self> {
        let v = self.value();
        // Truncate before narrowing. Rust float-to-integer casts saturate.
        let as_word = || (v.trunc() % 4294967296.0) as i64 as u32;
        Some(match name {
            "as_type<int>" => Self::I(self.bits() as i32),
            "as_type<uint>" => Self::U(self.bits()),
            "as_type<float>" => Self::F(f32::from_bits(self.bits())),
            "int" if v.is_finite() => Self::I(as_word() as i32),
            "uint" if v.is_finite() => Self::U(as_word()),
            "float" => Self::F(v as f32),
            _ => return None,
        })
    }
    fn op(self, op: &str, rhs: Self) -> Option<Self> {
        if op == "/" && rhs.value() == 0.0 {
            return None;
        }
        if matches!(self, Self::F(_)) || matches!(rhs, Self::F(_)) {
            let (x, y) = (self.value(), rhs.value());
            return Some(Self::F(match op {
                "+" => x + y,
                "-" => x - y,
                "*" => x * y,
                "/" => x / y,
                _ => return None,
            } as f32));
        }
        let (x, y) = (self.bits(), rhs.bits());
        let signed = matches!(self, Self::I(_));
        let v = match op {
            "+" => x.wrapping_add(y),
            "-" => x.wrapping_sub(y),
            "*" => x.wrapping_mul(y),
            "/" if signed => (self.value() / rhs.value()) as i64 as u32,
            "/" => (self.value() / rhs.value()).floor() as i64 as u32,
            "&" => x & y,
            "|" => x | y,
            "^" => x ^ y,
            "<<" => x.wrapping_shl(y),
            ">>" if signed => (x as i32).wrapping_shr(y) as u32,
            ">>" => x.wrapping_shr(y),
            _ => return None,
        };
        Some(if signed {
            Self::I(v as i32)
        } else {
            Self::U(v)
        })
    }
}

struct Vertex<'a> {
    id: u32,
    c1: &'a [u8],
    values: HashMap<&'a str, Number>,
}
impl Vertex<'_> {
    fn eval(&self, expr: &str, limit: usize) -> Option<Number> {
        let limit = limit.checked_sub(1)?;
        let eval = |s: &str| self.eval(s, limit);
        let expr = expr.trim();
        if let Some(&v) = self.values.get(expr) {
            return Some(v);
        }
        if expr == "gl_VertexIndex" {
            return Some(Number::U(self.id));
        }
        if expr == "(*spvDescriptorSet0.vp_c0)._m0[100].x" {
            return Some(Number::F(0.0));
        }
        if !self.c1.is_empty()
            && let Some(rest) = expr.strip_prefix("(*spvDescriptorSet0.vp_c1)._m0[")
        {
            let end = matching_end(rest, b'[', b']')?;
            let vec = eval(&rest[..end])?.index()?;
            let tail = &rest[end + 1..];
            let comp = if let Some(c) = tail.strip_prefix('.') {
                lane(c)?
            } else {
                eval(tail.strip_prefix('[')?.strip_suffix(']')?)?.index()?
            };
            if comp > 3 {
                return None;
            }
            let off = 16 * vec + 4 * comp;
            return Some(Number::F(f32::from_le_bytes(
                self.c1.get(off..off + 4)?.try_into().ok()?,
            )));
        }
        if let Some(x) = float_literal(expr) {
            return Some(Number::F(x));
        }
        if let Some(x) = expr
            .strip_suffix('u')
            .unwrap_or(expr)
            .parse::<i128>()
            .ok()
            .filter(|_| !expr.starts_with('+'))
        {
            return Some(if expr.ends_with('u') {
                Number::U(x as u32)
            } else {
                Number::I(x as i32)
            });
        }
        if let Some(s) = inner(expr) {
            return eval(s);
        }
        if let Some(s) = expr.strip_prefix('~') {
            return eval(s)?.op("^", Number::I(-1));
        }
        if let Some(s) = expr.strip_prefix('-') {
            return Some(match eval(s)? {
                Number::I(n) => Number::I(n.wrapping_neg()),
                Number::U(n) => Number::U(n.wrapping_neg()),
                Number::F(n) => Number::F(-n),
            });
        }
        if let Some((fun, _)) = expr.split_once('(')
            && matches!(
                fun,
                "as_type<int>" | "as_type<uint>" | "as_type<float>" | "float" | "int" | "uint"
            )
            && let Some(arg) = inner(&expr[fun.len()..])
        {
            return eval(arg)?.cast(fun);
        }
        if let Some([a, b, c]) = fma_args(expr)
            && let (Some(a), Some(b), Some(c)) = (eval(a), eval(b), eval(c))
        {
            return Some(Number::F((a.value() * b.value() + c.value()) as f32));
        }
        let (l, op, r) = binary(expr, Grammar::Vertex)?;
        eval(l)?.op(op, eval(r)?)
    }
}

fn main_body(src: &str) -> Option<&str> {
    if clip(src) {
        return None;
    }
    let start = re!(r"(?s)\bvertex\s+\w+\s+main0\s*\(.*?\)\s*\{")
        .find(src)?
        .end();
    let rest = &src[start..];
    let body = &rest[..matching_end(rest, b'{', b'}')?];
    (body.matches("return ").count() == 1).then_some(body)
}

#[derive(Clone, Copy)]
enum Stmt<'a> {
    Invalidate(&'a str),
    Assign(&'a str, &'a str),
    Remap,
}

fn statements(body: &str, symbolic: bool) -> Option<Vec<Stmt<'_>>> {
    let assign = if symbolic {
        re!(r"^(?:(?:const\s+)?float\s+)?(out\.gl_Position\.[xyzw]|_\w+)\s*=\s*(.+)")
    } else {
        re!(r"^(?:(?:const\s+)?(?:float|int|uint)\s+)?(out\.gl_Position\.[xyzw]|_\w+)\s*=\s*(.+)")
    };
    let mut depth = 0i32;
    let mut stmts = Vec::new();
    for line in body.lines() {
        let s = line.trim();
        if depth > 0 || s.contains(['{', '}']) {
            if symbolic && s.contains("out.gl_Position") && s.contains('=') {
                return None;
            }
            for m in re!(r"(\w+(?:\.\w+)*)\s*(?:[+\-*/&|^]|<<|>>)?=").captures_iter(s) {
                stmts.push(Stmt::Invalidate(m.get(1)?.as_str()))
            }
            depth += s.matches('{').count() as i32 - s.matches('}').count() as i32;
            continue;
        }
        let Some(s) = s.strip_suffix(';').map(str::trim) else {
            continue;
        };
        if s.strip_prefix("out.gl_Position.z = ") == Some(REMAP) {
            stmts.push(Stmt::Remap)
        } else if let Some(m) = assign.captures(s) {
            let (_, [name, rhs]) = m.extract();
            stmts.push(Stmt::Assign(name, rhs.trim()))
        } else if s.contains("out.gl_Position") && s.contains('=') && !s.starts_with("main0_out") {
            return None;
        }
    }
    Some(stmts)
}

// Bound recursive descent independently of the input size. Unsupported or
// excessively deep expressions leave no coverage proof.
const MAX_DEPTH: usize = 128;
type Point = (f64, f64);

fn cross(a: Point, b: Point, p: Point) -> f64 {
    (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0)
}

// Bits: proven coverage, counterclockwise, GL depth in [0,1], raw depth
// in [0,1]. A uniform depth needs the same slot, offset, w and remap for
// every vertex. The runtime must check that uniform before eliding a load.
fn triangle(body: &str, c1: &[u8]) -> Option<(u8, Value)> {
    let stmts = statements(body, false)?;
    let mut pts = [(0.0, 0.0); 3];
    let (mut gl, mut raw) = (true, true);
    let mut mode = Value::Null;
    for (i, p) in pts.iter_mut().enumerate() {
        let mut vertex = Vertex {
            id: i as u32,
            c1,
            values: POS
                .into_iter()
                .zip([0., 0., 0., 1.].map(Number::F))
                .collect(),
        };
        let mut uniforms = HashMap::new();
        let (mut z, mut slot, mut remap) = (0.0, None, false);
        for &stmt in &stmts {
            match stmt {
                Stmt::Invalidate(name) => {
                    vertex.values.remove(name);
                    uniforms.remove(name);
                    if name == POS[2] {
                        slot = None
                    }
                }
                Stmt::Remap => {
                    if let Some(v) = vertex.values.get(POS[2]) {
                        z = v.value();
                        let w = vertex.values.get(POS[3])?.value();
                        vertex
                            .values
                            .insert(POS[2], Number::F((z * 0.5 + w * 0.5) as f32));
                        slot = None;
                        remap = false;
                    } else if slot.is_some() {
                        remap = true
                    } else {
                        return None;
                    }
                }
                Stmt::Assign(name, rhs) => {
                    if let Some(v) = vertex.eval(rhs, MAX_DEPTH) {
                        vertex.values.insert(name, v);
                        uniforms.remove(name);
                        if name == POS[2] {
                            z = v.value();
                            slot = None;
                            remap = false
                        }
                    } else {
                        let u = uniforms.get(rhs).copied().or_else(|| ubo(rhs));
                        vertex.values.remove(name);
                        uniforms.remove(name);
                        if name == POS[2] {
                            slot = Some(u?);
                            remap = false
                        } else if name.starts_with("out.gl_Position") {
                            return None;
                        } else if let Some(u) = u {
                            uniforms.insert(name, u);
                        }
                    }
                }
            }
        }
        let value = |j: usize| {
            vertex
                .values
                .get(POS[j])
                .map(|v| v.value())
                .filter(|x| x.is_finite())
        };
        let w = value(3)?;
        if w <= 0.0 {
            return None;
        }
        *p = (value(0)? / w, value(1)? / w);
        let current = if let Some((bank, off)) = slot {
            gl = false;
            raw = false;
            let w = if matches!(vertex.values[POS[3]], Number::F(_)) {
                json!(w)
            } else {
                json!(w as i64)
            };
            json!([bank, off, w, u8::from(remap)])
        } else {
            if !z.is_finite() {
                return None;
            }
            gl &= (0.0..=1.0).contains(&(value(2)? / w));
            raw &= (0.0..=1.0).contains(&(z / w));
            Value::Null
        };
        if i > 0 && current != mode {
            return None;
        }
        mode = current;
    }
    let [a, b, c] = pts;
    let area = cross(a, b, c);
    if !area.is_finite() || area.abs() < 8.0 - 1e-4 {
        return None;
    }
    for corner in [(-1., -1.), (1., -1.), (1., 1.), (-1., 1.)] {
        if [(a, b), (b, c), (c, a)]
            .into_iter()
            .any(|(u, v)| cross(u, v, corner) * area.signum() < -1e-5)
        {
            return None;
        }
    }
    Some((
        1 | ((area > 0.0) as u8) << 1 | (gl as u8) << 2 | (raw as u8) << 3,
        mode,
    ))
}

#[derive(Clone, Copy)]
enum Op {
    Const(f32),
    Attr(usize, usize),
    Uniform(usize, usize),
    Neg,
    Add,
    Sub,
    Mul,
    Fma,
}
use Op::*;

// Keep expressions in postorder as they are built. The replay ABI can
// execute at most 16 operations with an eight-entry operand stack.
#[derive(Clone)]
struct Expr(Vec<Op>);
impl Expr {
    fn constant(v: f32) -> Self {
        Self(vec![Const(v)])
    }
    fn value(&self) -> Option<f32> {
        match self.0.as_slice() {
            [Const(v)] => Some(*v),
            _ => None,
        }
    }
    fn encode(self, used: &mut Option<usize>) -> Option<Vec<Value>> {
        let mut stack = 0usize;
        let mut code = Vec::new();
        for op in self.0 {
            let (pop, item) = match op {
                Const(v) if v.is_finite() => (0, json!(["c", v as f64])),
                Const(_) => return None,
                Attr(loc, c) => {
                    if used.replace(loc).is_some_and(|old| old != loc) {
                        return None;
                    }
                    (0, json!(["a", c]))
                }
                Uniform(bank, off) => (0, json!(["u", bank, off])),
                Neg => (1, json!(["n"])),
                Add => (2, json!(["+"])),
                Sub => (2, json!(["-"])),
                Mul => (2, json!(["*"])),
                Fma => (3, json!(["f"])),
            };
            stack = stack.checked_sub(pop)? + 1;
            if stack > 8 || code.len() >= 16 {
                return None;
            }
            code.push(item)
        }
        (stack == 1).then_some(code)
    }
}

#[derive(Clone, Copy)]
struct Attribute<'a> {
    loc: usize,
    ty: &'a str,
    name: &'a str,
}
fn attributes(src: &str) -> Vec<Attribute<'_>> {
    let Some(i) = src.find("[[attribute(") else {
        return vec![];
    };
    let j = src.rfind("[[attribute(").unwrap_or(i);
    let start = src[..i].rfind('\n').map_or(0, |p| p + 1);
    let end = src[j..].find('\n').map_or(src.len(), |p| p + j);
    re!(r"(\w+)\s+(\w+)\s*\[\[attribute\(([0-9]+)\)\]\]")
        .captures_iter(&src[start..end])
        .filter_map(|m| {
            let (_, [ty, name, loc]) = m.extract();
            Some(Attribute {
                loc: loc.parse().ok()?,
                ty,
                name,
            })
        })
        .collect()
}

struct Symbolic<'a> {
    attrs: HashMap<&'a str, Attribute<'a>>,
    env: HashMap<&'a str, Expr>,
}
impl Symbolic<'_> {
    fn parse(&self, expr: &str, limit: usize) -> Option<Expr> {
        let limit = limit.checked_sub(1)?;
        let parse = |s: &str| self.parse(s, limit);
        let expr = expr.trim();
        if let Some(v) = self.env.get(expr) {
            return Some(v.clone());
        }
        if let Some(v) = float_literal(expr.strip_suffix('f').unwrap_or(expr)) {
            return Some(Expr::constant(v));
        }
        if let Some(m) = re!(r"^in\.(\w+)(?:\.([xyzw]))?$").captures(expr) {
            let a = self.attrs.get(&m[1])?;
            let c = match m.get(2) {
                Some(t) => lane(t.as_str())?,
                None if a.ty == "float" => 0,
                None => return None,
            };
            return Some(Expr(vec![Attr(a.loc, c)]));
        }
        if let Some((bank, off)) = ubo(expr) {
            return Some(Expr(vec![Uniform(bank, off)]));
        }
        if let Some(s) = inner(expr) {
            return parse(s);
        }
        if let Some((l, op, r)) = binary(expr, Grammar::Position) {
            let (mut a, b) = (parse(l)?, parse(r)?);
            if let (Some(x), Some(y)) = (a.value(), b.value()) {
                return Some(Expr::constant(match op {
                    "+" => x + y,
                    "-" => x - y,
                    _ => x * y,
                }));
            }
            if op == "+" && a.value() == Some(0.0) || op == "*" && a.value() == Some(1.0) {
                return Some(b);
            }
            if op != "*" && b.value() == Some(0.0) || op == "*" && b.value() == Some(1.0) {
                return Some(a);
            }
            if a.0.len() + b.0.len() >= 16 {
                return None;
            }
            a.0.extend(b.0);
            a.0.push(match op {
                "+" => Add,
                "-" => Sub,
                _ => Mul,
            });
            return Some(a);
        }
        if let Some(s) = expr.strip_prefix('-') {
            let mut v = parse(s)?;
            if let Some(x) = v.value() {
                return Some(Expr::constant(-x));
            }
            if matches!(v.0.last(), Some(Neg)) {
                v.0.pop();
            } else {
                v.0.push(Neg)
            }
            return Some(v);
        }
        let [x, y, z] = fma_args(expr)?;
        let (mut a, b, c) = (parse(x)?, parse(y)?, parse(z)?);
        if let (Some(x), Some(y), Some(z)) = (a.value(), b.value(), c.value()) {
            return Some(Expr::constant((x as f64 * y as f64 + z as f64) as f32));
        }
        if a.0.len() + b.0.len() + c.0.len() >= 16 {
            return None;
        }
        a.0.extend(b.0);
        a.0.extend(c.0);
        a.0.push(Fma);
        Some(a)
    }
}

fn position(body: &str, attrs: &[Attribute<'_>]) -> Option<Value> {
    if !body.trim_end().ends_with("return out;") {
        return None;
    }
    let mut symbols = Symbolic {
        attrs: attrs
            .iter()
            .filter(|a| a.ty.starts_with("float") && a.loc < 16)
            .map(|a| (a.name, *a))
            .collect(),
        env: POS
            .into_iter()
            .zip([0., 0., 0., 1.].map(Expr::constant))
            .collect(),
    };
    if symbols.attrs.is_empty() {
        return None;
    }
    let mut remap = 0;
    for stmt in statements(body, true)? {
        match stmt {
            Stmt::Remap => remap = 1,
            Stmt::Invalidate(n) => {
                symbols.env.remove(n);
            }
            Stmt::Assign(n, s) => {
                if let Some(v) = symbols.parse(s, MAX_DEPTH) {
                    symbols.env.insert(n, v);
                    if n == POS[2] {
                        remap = 0
                    }
                } else if n.starts_with("out.gl_Position") {
                    return None;
                } else {
                    symbols.env.remove(n);
                }
            }
        }
    }
    let mut used = None;
    let mut code = Vec::new();
    for p in POS {
        code.push(symbols.env.remove(p)?.encode(&mut used)?)
    }
    Some(json!([["attr", used?], ["z_remap", remap], ["ops", code]]))
}

fn output_members(src: &str) -> &str {
    re!(r"(?s)struct main0_out\s*\{(.*?)\};")
        .captures(src)
        .and_then(|c| c.get(1))
        .map_or("", |m| m.as_str())
}

fn fragment(src: &str) -> Result<Value> {
    let members = output_members(src);
    let colors = re!(r"\[\[color\(([0-9]+)\)\]\]")
        .captures_iter(members)
        .map(|m| m[1].parse::<u32>())
        .collect::<Result<BTreeSet<_>, _>>()?;
    let mut masks = [0u64; 3];
    for m in re!(r"(?m)^\s*(\w+)\s+\w+\s*\[\[color\(([0-9]+)\)[^\]]*\]\];").captures_iter(members) {
        let ty = &m[1];
        let index = if ty.starts_with("float") || ty.starts_with("half") {
            0
        } else if ty.starts_with("uint") {
            1
        } else if ty.starts_with("int") {
            2
        } else {
            continue;
        };
        let bit = 1u64
            .checked_shl(m[2].parse()?)
            .context("Invalid color attachment")?;
        masks[index] = masks[index]
            .checked_add(bit)
            .context("Color mask overflow")?;
    }
    let early = re!(r"(?m)^\s*\[\[\s*early_fragment_tests\s*\]\]\s+fragment\b").is_match(src);
    let depth = re!(r"\[\[\s*depth\(").is_match(src);
    Ok(json!([
        ["discard", u8::from(src.contains("discard_fragment"))],
        ["sample_mask", u8::from(members.contains("sample_mask"))],
        ["primitive_id", u8::from(src.contains("[[primitive_id]]"))],
        ["early_z", u8::from(early)],
        ["writes_depth", u8::from(depth)],
        ["colors", colors],
        ["float_colors", masks[0]],
        ["uint_colors", masks[1]],
        ["sint_colors", masks[2]]
    ]))
}

type Source<'a> = (&'a str, &'a str);
type Uniform = [usize; 3];

fn uv_pair<'a>(x: Source<'a>, y: Source<'a>, attrs: &HashMap<&str, usize>) -> Option<usize> {
    if x.0 != y.0 || x.1 != "x" || y.1 != "y" {
        return None;
    }
    attrs.get(x.0).copied()
}
fn affine(body: &str) -> HashMap<&str, (&str, Uniform, Uniform)> {
    let mut terms = HashMap::new();
    let uniform = |bank: &str, vec: &str, c: &str| -> Option<Uniform> {
        Some([
            bank.parse::<usize>().ok()?.checked_sub(3)?,
            vec.parse().ok()?,
            lane(c)?,
        ])
    };
    for m in re!(r"float (\w+) = fma\((_\w+), \(\*spvDescriptorSet0\.vp_c([0-9]+)\)\._m0\[([0-9]+)\]\.([xyzw]), \(\*spvDescriptorSet0\.vp_c([0-9]+)\)\._m0\[([0-9]+)\]\.([xyzw])\);").captures_iter(body){
        let (_, [out,var,a,b,c,d,e,f])=m.extract();
        if let (Some(scale),Some(offset))=(uniform(a,b,c),uniform(d,e,f)){
            terms.entry(out).or_insert((var,scale,offset));
        }
    }
    terms
}

// Return key/value pairs throughout. The reflection JSON writer preserves
// insertion order, including the declaration order of interpolated outputs.
fn passthrough(src: &str, body: &str, attrs: &[Attribute<'_>]) -> Option<Vec<Value>> {
    if branch(body) || clip(body) {
        return None;
    }
    let attrs: HashMap<_, _> = attrs.iter().map(|a| (a.name, a.loc)).collect();
    let mut vars = HashMap::new();
    for m in re!(r"float\s+(_\w+)\s*=\s*in\.(\w+)\.([xyzw]);").captures_iter(body) {
        let (_, [var, attr, comp]) = m.extract();
        vars.insert(var, (attr, comp));
    }
    let mut last = [""; 4];
    for m in re!(r"out\.gl_Position\.([xyzw])\s*=\s*([^;]+);").captures_iter(body) {
        let (_, [c, rhs]) = m.extract();
        last[lane(c)?] = rhs.trim();
    }
    let name = vars.get(last[0])?.0;
    let attr = attrs.get(name)?;
    for (var, c) in last.iter().zip(["x", "y", "z"]) {
        if vars.get(var) != Some(&(name, c)) {
            return None;
        }
    }
    let w = if last[3] == "1.0" {
        "one"
    } else if vars.get(last[3]) == Some(&(name, "w")) {
        "attr"
    } else {
        return None;
    };
    let mut stores = HashMap::new();
    for m in re!(r"out\.(m_[0-9]+)\.([xyzw])\s*=\s*([^;]+);").captures_iter(body) {
        let (_, [mem, c, rhs]) = m.extract();
        stores.insert((mem, c), rhs.trim());
    }
    let mut uv = Vec::new();
    let mut aff = Vec::new();
    let mut terms = None;
    for m in re!(r"(m_[0-9]+) \[\[user\(locn([0-9]+)\)\]\]").captures_iter(output_members(src)) {
        let (_, [mem, key]) = m.extract();
        let key = key.parse::<usize>().ok()?.to_string();
        let (Some(&x), Some(&y)) = (stores.get(&(mem, "x")), stores.get(&(mem, "y"))) else {
            continue;
        };
        if let (Some(&vx), Some(&vy)) = (vars.get(x), vars.get(y))
            && let Some(loc) = uv_pair(vx, vy, &attrs)
        {
            uv.push(json!([key, loc]));
            continue;
        }
        let terms = terms.get_or_insert_with(|| affine(body));
        if let (Some(&(a, sx, ox)), Some(&(b, sy, oy))) = (terms.get(x), terms.get(y))
            && let (Some(&vx), Some(&vy)) = (vars.get(a), vars.get(b))
            && let Some(loc) = uv_pair(vx, vy, &attrs)
        {
            aff.push(json!([
                key,
                [
                    ["attr", loc],
                    ["sx", sx],
                    ["ox", ox],
                    ["sy", sy],
                    ["oy", oy]
                ]
            ]))
        }
    }
    Some(vec![
        json!(["pos_attr", attr]),
        json!(["pos_w", w]),
        json!(["uv_from_attr", uv]),
        json!(["uv_affine", aff]),
    ])
}

fn table(fields: &Value) -> Result<Vec<u8>> {
    let s = fields["c1"].as_str().unwrap_or("");
    ensure!(
        s.is_ascii() && s.len().is_multiple_of(2),
        "Invalid constant table"
    );
    (0..s.len())
        .step_by(2)
        .map(|i| Ok(u8::from_str_radix(&s[i..i + 2], 16)?))
        .collect()
}

pub(crate) fn run(action: &str, fields: &Value) -> Result<Value> {
    if action == "unfillable" {
        return unfillable(fields);
    }
    let src = fields["src"].as_str().context("Missing Metal source")?;
    match action {
        "index" | "driver" => {
            let samples = fields["samples"]
                .as_u64()
                .context("Missing sample table size")?;
            if action == "driver" {
                return Ok(driver_reads(src, samples));
            }
            let expr = fields["expr"].as_str().context("Missing driver index")?;
            return Ok(json!(Indices::new(src, samples).parse(expr, 0)));
        }
        "ps" => return fragment(src),
        "far" => return Ok(json!(far_plane(src))),
        "vs" | "position" | "triangle" => (),
        _ => bail!("Unknown raster operation {action}"),
    }
    let main = main_body(src);
    let tri = if action != "position"
        && src.contains("[[vertex_id]]")
        && let Some(body) = main
    {
        triangle(body, &table(fields)?)
    } else {
        None
    };
    if action == "triangle" {
        return Ok(json!(tri.unwrap_or((0, Value::Null))));
    }
    let attrs = attributes(src);
    let pos = main.and_then(|b| position(b, &attrs));
    if action == "position" {
        return Ok(pos.unwrap_or_default());
    }
    let body = re!(r"(?s)\bvertex\s+\w+\s+\w+\s*\(.*?\)\s*\{(.*)\}\s*$")
        .captures(src)
        .and_then(|m| m.get(1))
        .map(|m| m.as_str());
    let mut facts = body
        .and_then(|b| passthrough(src, b, &attrs))
        .unwrap_or_else(|| vec![json!(["pos_attr", -1])]);
    // Reuse the source in memory instead of sending a second copy through
    // the worker's JSON bridge for every vertex shader.
    facts.push(json!(["screen", crate::fetch::screen_varyings(src)]));
    if let Some((bits, ubo)) = tri {
        facts.push(json!(["fs_tri", bits]));
        if !ubo.is_null() {
            facts.push(json!(["fs_tri_z_ubo", ubo]))
        }
    }
    if let Some(pos) = pos {
        facts.push(json!(["pos_expr", pos]))
    }
    if body.is_some_and(far_plane) {
        facts.push(json!(["far", 1]))
    }
    Ok(Value::Array(facts))
}

// Fold the non-negative integer subset used to address the driver's c0
// and c2 segments. Build definitions only for shaders with computed reads,
// then share them between reads and never expand a repeated operand twice.
type Interval = (u64, u64);
struct Indices<'a> {
    defs: HashMap<&'a str, Option<&'a str>>,
    cache: HashMap<(&'a str, usize), Option<Interval>>,
    samples: u64,
}

impl<'a> Indices<'a> {
    fn new(src: &'a str, samples: u64) -> Self {
        let mut defs = HashMap::new();
        for m in re!(r"(?m)^\s*(?:int|uint)\s+(_[0-9]+)\s*=\s*([^;\n]+);").captures_iter(src) {
            let (_, [name, expr]) = m.extract();
            defs.entry(name)
                .and_modify(|old| *old = None)
                .or_insert(Some(expr));
        }
        for m in
            re!(r"(?m)^\s*float\s+(_[0-9]+)\s*=\s*as_type<float>\(([\w.]+)\);").captures_iter(src)
        {
            let (_, [name, v]) = m.extract();
            if v == "gl_SampleID" {
                defs.insert(name, Some(v));
            }
        }
        for m in re!(r"(?m)^\s*(_[0-9]+)\s*=").captures_iter(src) {
            defs.remove(&m[1]);
        }
        Self {
            defs,
            cache: HashMap::new(),
            samples,
        }
    }

    fn parse(&mut self, expr: &str, depth: usize) -> Option<Interval> {
        if expr.starts_with([' ', '\t']) {
            return None;
        }
        let cast = re!(r"\b(?:as_type<\s*u?int\s*>|u?int)\s*\(").replace_all(expr, "_c(");
        let trimmed = re!(r"\b([0-9]+)u\b").replace_all(&cast, "$1");
        self.eval(&trimmed, depth)
    }

    fn eval(&mut self, expr: &str, depth: usize) -> Option<Interval> {
        if depth > 64 {
            return None;
        }
        let mut e = expr.trim();
        while let Some(m) = inner(e) {
            e = m.trim()
        }
        if e == "gl_SampleID" {
            return Some((0, self.samples.checked_sub(1)?));
        }
        if let Some((&name, &rhs)) = self.defs.get_key_value(e) {
            let rhs = rhs?;
            if rhs == "gl_SampleID" {
                return Some((0, self.samples.checked_sub(1)?));
            }
            let key = (name, depth);
            if let Some(&v) = self.cache.get(&key) {
                return v;
            }
            let v = self.parse(rhs, depth + 1);
            self.cache.insert(key, v);
            return v;
        }
        if let Some(arg) = e.strip_prefix("_c").and_then(inner) {
            return self.eval(arg, depth + 1);
        }
        if let Some(v) = integer_index(e) {
            return Some((v, v));
        }
        let (left, op, right) = binary(e, Grammar::Driver)?;
        let (a, b) = self.eval(left, depth + 1)?;
        let (c, d) = self.eval(right, depth + 1)?;
        let (lo, hi) = match op {
            "+" => (a.checked_add(c)?, b.checked_add(d)?),
            "-" => (a.checked_sub(d)?, b.checked_sub(c)?),
            "*" => (a.checked_mul(c)?, b.checked_mul(d)?),
            ">>" if c == d && c < 32 => (a >> c, b >> c),
            "<<" if c == d && c < 32 => (a.checked_mul(1 << c)?, b.checked_mul(1 << c)?),
            "&" => (0, b.min(d)),
            "|" | "^" => (
                0,
                u64::MAX.checked_shr(b.max(d).leading_zeros()).unwrap_or(0),
            ),
            _ => return None,
        };
        (lo <= hi && hi < (1 << 31)).then_some((lo, hi))
    }
}

fn integer_index(e: &str) -> Option<u64> {
    if !e.as_bytes().first()?.is_ascii_digit() {
        return None;
    }
    let (digits, base) = match e.as_bytes() {
        [b'0', b'x' | b'X', ..] => (&e[2..], 16),
        [b'0', b'o' | b'O', ..] => (&e[2..], 8),
        [b'0', b'b' | b'B', ..] => (&e[2..], 2),
        _ => (e, 10),
    };
    if digits.contains("__") || digits.ends_with('_') || digits.starts_with('+') {
        return None;
    }
    let v = if digits.contains('_') {
        u64::from_str_radix(&digits.replace('_', ""), base).ok()?
    } else {
        u64::from_str_radix(digits, base).ok()?
    };
    (base != 10 || !digits.starts_with('0') || v == 0).then_some(v)
}

fn driver_reads(src: &str, samples: u64) -> Value {
    let mut indices = None;
    let mut result = Vec::new();
    for (bank, pattern) in [
        ("0", re!(r"fp_c0\)\._m0\[([^\]]+)\]")),
        ("2", re!(r"fp_c2\)\._m0\[([^\]]+)\]")),
    ] {
        let mut offsets = BTreeSet::new();
        let mut dynamic = false;
        for m in pattern.captures_iter(src) {
            let idx = m[1].trim_end_matches('u');
            let range = if !idx.is_empty() && idx.bytes().all(|c| c.is_ascii_digit()) {
                idx.parse().ok().map(|n| (n, n))
            } else {
                indices
                    .get_or_insert_with(|| Indices::new(src, samples))
                    .parse(&m[1], 0)
            };
            if let Some((lo, hi)) = range.filter(|&(lo, hi)| hi - lo < 16 && hi <= u64::MAX / 16) {
                offsets.extend((lo..=hi).map(|n| n * 16));
            } else {
                dynamic = true
            }
        }
        if dynamic || !offsets.is_empty() {
            result.push(json!([bank, offsets, dynamic]))
        }
    }
    Value::Array(result)
}

fn unfillable(f: &Value) -> Result<Value> {
    let stage = f["shader_stage"].as_str().context("Missing shader stage")?;
    let layout = &f["layout"];
    let mut bad = Vec::new();
    for entry in f["reads"].as_array().context("Missing driver reads")? {
        let bank = entry[0].as_str().context("Missing driver bank")?;
        let row = &entry[1];
        let mut fill: Vec<Interval> = serde_json::from_value(layout["fill"][bank].clone())?;
        let offsets = row["vec4_offsets"]
            .as_array()
            .context("Missing driver offsets")?;
        if bank == "0" {
            let samples: [Interval; 2] = serde_json::from_value(layout["samples"].clone())?;
            if stage == "ps" {
                fill.extend(samples)
            }
            if let Some(extra) = layout["extra"].get(stage) {
                fill.push(serde_json::from_value(extra.clone())?)
            }
            if row["dynamic"] == true
                && !(stage == "ps" && offsets.iter().any(|v| v == samples[1].0))
            {
                bad.push("c0 dynamic index".to_string())
            }
        }
        for off in offsets {
            let off = off.as_u64().context("Invalid driver offset")?;
            if !fill
                .iter()
                .any(|&(a, b)| off < b && a < off.saturating_add(16))
            {
                bad.push(format!("c{bank}+{off:#x}"))
            }
        }
    }
    Ok(json!(bad))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalar_wrapping_casts_and_missing_rows() {
        let v = Vertex {
            id: 1,
            c1: &1f32.to_le_bytes(),
            values: HashMap::new(),
        };
        for (text, value) in [
            (
                "as_type<int>(as_type<float>(-2147483648))",
                Some(Number::I(i32::MIN)),
            ),
            ("uint(-1.0) + gl_VertexIndex", Some(Number::U(0))),
            ("-(-2147483648)", Some(Number::I(i32::MIN))),
            ("1u << 33", Some(Number::U(2))),
            ("int(-5) / 2", Some(Number::I(-2))),
            ("float(6) / 0", None),
            ("(*spvDescriptorSet0.vp_c1)._m0[0][0]", Some(Number::F(1.0))),
            ("(*spvDescriptorSet0.vp_c1)._m0[0].y", None),
            ("(*spvDescriptorSet0.vp_c1)._m0[-1].x", None),
            ("uint(as_type<float>(2139095040u))", None),
        ] {
            assert_eq!(v.eval(text, MAX_DEPTH), value, "{text}");
        }
    }

    #[test]
    fn clip_depth_and_bounds_are_required_for_coverage() {
        let body = "out.gl_Position.x = float(gl_VertexIndex & 1u) * 4.0 - 1.0;
out.gl_Position.y = float(gl_VertexIndex & 2u) * 2.0 - 1.0;
out.gl_Position.z = -0.5;
out.gl_Position.z = fma(out.gl_Position.z, 0.5, out.gl_Position.w * 0.5);
return out;";
        assert_eq!(triangle(body, &[]), Some((7, Value::Null)));
        assert_eq!(
            triangle(
                &body.replace("-0.5", "(*spvDescriptorSet0.vp_c5)._m0[2][3]"),
                &[]
            ),
            Some((3, json!([2, 44, 1.0, 1])))
        );
        for other in [
            body.replace("4.0", "3.9"),
            body.replace("-0.5", "unknown"),
            body.replace("return out;", "if (cond) { out.gl_Position.w = 1.0; }"),
        ] {
            assert!(triangle(&other, &[]).is_none());
        }
    }

    #[test]
    fn position_expression_requires_one_attribute_and_bounded_code() {
        let attr = attributes("float4 pos [[attribute(1)]]; float2 uv [[attribute(3)]];");
        let body = "out.gl_Position.x = in.pos.x * (1.0 + 0.0);
out.gl_Position.y = -(in.pos.y - in.pos.w);
return out;";
        let expr = position(body, &attr).unwrap();
        assert_eq!(expr[0], json!(["attr", 1]));
        assert_eq!(expr[2][1][0], json!([["a", 0]]));
        assert_eq!(expr[2][1][1], json!([["a", 1], ["a", 3], ["-"], ["n"]]));
        assert!(position(&body.replace("in.pos.y", "in.uv.y"), &attr).is_none());
        assert!(
            position(
                &body.replace("in.pos.y", &["in.pos.x"; 9].join(" + ")),
                &attr
            )
            .is_none()
        );
    }

    #[test]
    fn driver_ranges_reject_cycles_reassignments_and_overflow() {
        let text = "float _0 = as_type<float>(gl_SampleID);
uint _1 = as_type<uint>(_0);
uint _2 = (_1 + 1568u) >> 4u;
uint _3 = _1;
_3 = 1;
uint _4 = _4 + 1u;";
        let mut indices = Indices::new(text, 16);
        assert_eq!(indices.parse("_2", 0), Some((98, 98)));
        assert_eq!(indices.parse("(_1>>1) & 3u", 0), Some((0, 3)));
        for e in [
            "_3",
            "_4",
            "_1-1",
            "_1/2",
            "_1<<32",
            "_1+2147483647",
            "_1>>_1",
        ] {
            assert_eq!(indices.parse(e, 0), None, "{e}");
        }
        let src = format!("{text}\nfp_c0)._m0[_2] + fp_c0)._m0[_3]");
        assert_eq!(driver_reads(&src, 16), json!([["0", [1568], true]]));
    }
}
