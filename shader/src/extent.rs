//! Bounds for SPIRV-Cross integer indices and the two NVN shader tables.
//! Port of c1_guard.py and cb_extent.py. Each table worker submits one shader.
//! Keep the proof conservative across promotions, narrowing and MSL wraparound.
use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::LazyLock,
};

macro_rules! re {
    ($pattern:literal) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).unwrap());
        &*RE
    }};
}

// Order after promotion is the MSL arithmetic conversion rank.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Kind {
    Unknown,
    Bool,
    Char,
    Uchar,
    Short,
    Ushort,
    Int,
    Uint,
    Long,
    Ulong,
}

impl Kind {
    fn parse(name: &str) -> Self {
        match name {
            "bool" => Self::Bool,
            "char" => Self::Char,
            "uchar" => Self::Uchar,
            "short" => Self::Short,
            "ushort" => Self::Ushort,
            "int" => Self::Int,
            "uint" => Self::Uint,
            "long" => Self::Long,
            "ulong" => Self::Ulong,
            _ => Self::Unknown,
        }
    }

    fn promote(self) -> Self {
        if self == Self::Unknown {
            self
        } else {
            self.max(Self::Int)
        }
    }

    fn common(self, other: Self) -> Self {
        if self == Self::Unknown || other == Self::Unknown {
            Self::Unknown
        } else {
            self.max(other).promote()
        }
    }

    fn range(self) -> Interval {
        let (lo, hi) = match self {
            Self::Unknown => return UNKNOWN,
            Self::Bool => (0, 1),
            Self::Char => (i8::MIN as i128, i8::MAX as i128),
            Self::Uchar => (0, u8::MAX as i128),
            Self::Short => (i16::MIN as i128, i16::MAX as i128),
            Self::Ushort => (0, u16::MAX as i128),
            Self::Int => (i32::MIN as i128, i32::MAX as i128),
            Self::Uint => (0, u32::MAX as i128),
            Self::Long => (i64::MIN as i128, i64::MAX as i128),
            Self::Ulong => (0, u64::MAX as i128),
        };
        Interval {
            lo: Some(lo),
            hi: Some(hi),
            kind: self,
        }
    }

    // Without a type, only a range representable in every promoted type is safe.
    fn fit(self, lo: i128, hi: i128) -> Interval {
        let range = self.range();
        if lo <= hi && lo >= range.lo.unwrap_or(0) && hi <= range.hi.unwrap_or(i32::MAX.into()) {
            Interval {
                lo: Some(lo),
                hi: Some(hi),
                kind: self,
            }
        } else {
            range
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Interval {
    lo: Option<i128>,
    hi: Option<i128>,
    kind: Kind,
}
const UNKNOWN: Interval = Interval {
    lo: None,
    hi: None,
    kind: Kind::Unknown,
};

impl Interval {
    fn cast(self, kind: Kind) -> Self {
        match (self.lo, self.hi) {
            (Some(l), Some(h)) => kind.fit(l, h),
            _ => kind.range(),
        }
    }

    fn cap(self) -> Option<i128> {
        self.hi.filter(|_| self.lo.is_some_and(|n| n >= 0))
    }

    fn shift(self, op: &str, by: Self) -> Self {
        let k = self.kind.promote();
        let bits = if k >= Kind::Long { 64 } else { 32 };
        let (Some(lo), Some(hi), Some(n)) = (self.lo, self.hi, by.lo) else {
            return k.range();
        };
        if Some(n) != by.hi || !(0..bits).contains(&n) {
            return k.range();
        }
        if op == "<<" {
            if lo < 0 {
                return k.range();
            }
            k.fit(lo << n, hi << n)
        } else if lo < 0 && !matches!(k, Kind::Int | Kind::Long) {
            k.range()
        } else {
            k.fit(lo >> n, hi >> n)
        }
    }

    fn combine(self, op: &str, other: Self) -> Self {
        match op {
            "||" | "&&" | "==" | "!=" | "<" | ">" | "<=" | ">=" => return Kind::Bool.range(),
            "<<" | ">>" => return self.shift(op, other),
            _ => {}
        }
        let k = self.kind.common(other.kind);
        let a = self.cast(k);
        let b = other.cast(k);
        if op == "&" {
            return [a.cap(), b.cap()]
                .into_iter()
                .flatten()
                .min()
                .map_or_else(|| k.range(), |cap| k.fit(0, cap));
        }
        if op == "%" {
            let Some(n) = b.lo.filter(|&n| n > 0 && b.hi == Some(n)) else {
                return k.range();
            };
            return if a.lo.is_some_and(|v| v >= 0) {
                k.fit(0, a.hi.unwrap_or(n - 1).min(n - 1))
            } else {
                k.fit(1 - n, n - 1)
            };
        }
        let (Some(al), Some(ah), Some(bl), Some(bh)) = (a.lo, a.hi, b.lo, b.hi) else {
            return k.range();
        };
        match op {
            "+" => k.fit(al + bl, ah + bh),
            "-" => k.fit(al - bh, ah - bl),
            "*" => {
                // A product of two ulong values can exceed signed i128.
                let mut min = i128::MAX;
                let mut max = i128::MIN;
                for (x, y) in [(al, bl), (al, bh), (ah, bl), (ah, bh)] {
                    let Some(p) = x.checked_mul(y) else {
                        return k.range();
                    };
                    min = min.min(p);
                    max = max.max(p);
                }
                k.fit(min, max)
            }
            "/" if bl == bh && bl > 0 && al >= 0 => k.fit(al / bl, ah / bl),
            "|" | "^" if al >= 0 && bl >= 0 => {
                k.fit(0, (1i128 << (128 - ah.max(bh).leading_zeros())) - 1)
            }
            _ => k.range(),
        }
    }

    fn call(name: &str, args: &[Self]) -> Self {
        if let [x] = args {
            if let Some(ty) = name.strip_prefix("as_type_") {
                return Kind::parse(ty).range();
            }
            let k = Kind::parse(name);
            return if k == Kind::Unknown {
                UNKNOWN
            } else {
                x.cast(k)
            };
        }
        let mut kind = Kind::Unknown;
        for x in args {
            if x.kind != Kind::Unknown {
                if kind != Kind::Unknown && x.kind != kind {
                    return UNKNOWN;
                }
                kind = x.kind;
            }
        }
        match (name, args) {
            ("min" | "max", [a, b]) => {
                let a = a.cast(kind);
                let b = b.cast(kind);
                if name == "min" {
                    Self {
                        lo: a.lo.zip(b.lo).map(|(x, y)| x.min(y)),
                        hi: a.hi.into_iter().chain(b.hi).min(),
                        kind,
                    }
                } else {
                    Self {
                        lo: a.lo.max(b.lo),
                        hi: a.hi.zip(b.hi).map(|(x, y)| x.max(y)),
                        kind,
                    }
                }
            }
            ("clamp", [_, l, h]) => {
                let l = l.cast(kind);
                let h = h.cast(kind);
                if l.hi.zip(h.lo).is_some_and(|(x, y)| x <= y) {
                    Self {
                        lo: l.lo,
                        hi: h.hi,
                        kind,
                    }
                } else {
                    kind.range()
                }
            }
            _ => UNKNOWN,
        }
    }
}

fn word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

type Definitions<'a> = HashMap<&'a str, (&'a str, &'a str)>;

fn definitions(source: &str) -> Definitions<'_> {
    // A declaration can be repeated in copies of an entry point only when
    // its type and initializer match and there are no other assignments.
    let mut counts: HashMap<&str, isize> = HashMap::new();
    let writes = re!(r"(_[0-9]+)\s*(?:(?:<<|>>|[-+*/%&|^])?=|\+\+|--)|(?:\+\+|--)\s*(_[0-9]+)\b");
    let mut cursor = 0;
    while let Some(m) = writes.captures_at(source, cursor) {
        let all = m.get(0).unwrap();
        let name = if let Some(id) = m.get(1) {
            if source[..all.start()].ends_with(|c| word(c) || c == '.')
                || (all.as_str().ends_with('=') && source[all.end()..].starts_with('='))
            {
                cursor = all.start() + 1;
                continue;
            }
            id.as_str()
        } else {
            m.get(2).unwrap().as_str()
        };
        *counts.entry(name).or_default() += 1;
        cursor = all.end();
    }
    let mut out = HashMap::new();
    for m in re!(r"\b(u?int|u?short|u?long|u?char|bool)\s+(_[0-9]+)\s*=\s*([^;]+);")
        .captures_iter(source)
    {
        let (_, [kind, name, expr]) = m.extract();
        let expr = expr.trim();
        *counts.entry(name).or_default() -= 1;
        out.entry(name)
            .and_modify(|old| {
                if *old != (kind, expr) {
                    *old = ("", "")
                }
            })
            .or_insert((kind, expr));
    }
    out.retain(|name, (kind, _)| !kind.is_empty() && counts[name] == 0);
    out
}

struct Scope<'a> {
    source: &'a str,
    defs: OnceCell<Definitions<'a>>,
}

impl<'a> Scope<'a> {
    fn new(source: &'a str) -> Self {
        Self {
            source,
            defs: OnceCell::new(),
        }
    }
    fn evaluate(&self, expr: &str) -> Interval {
        Eval {
            scope: self,
            memo: HashMap::new(),
            depth: 0,
        }
        .eval(expr, 0)
    }
}

// All counted loops of a kernel share the same lazy definitions and
// temporary memo, including unknown values at depth and cycle boundaries.
pub(super) fn loop_bounds(source: &str) -> impl FnMut(&str) -> Option<i128> + '_ {
    let scope = Scope::new(source);
    let mut memo = HashMap::new();
    move |expr| {
        let mut eval = Eval {
            scope: &scope,
            memo: std::mem::take(&mut memo),
            depth: 0,
        };
        let high = eval.eval(expr, 0).cap();
        memo = eval.memo;
        high
    }
}

struct Eval<'a, 's> {
    scope: &'s Scope<'a>,
    memo: HashMap<&'a str, Interval>,
    depth: usize,
}

impl Eval<'_, '_> {
    fn variable(&mut self, name: &str, nesting: usize) -> Interval {
        if let Some(x) = self.memo.get(name) {
            return *x;
        }
        if self.depth > 32 {
            return UNKNOWN;
        }
        let defs = self
            .scope
            .defs
            .get_or_init(|| definitions(self.scope.source));
        let Some((&name, &(kind, expr))) = defs.get_key_value(name) else {
            return UNKNOWN;
        };
        self.memo.insert(name, UNKNOWN);
        self.depth += 1;
        let result = self.eval(expr, nesting).cast(Kind::parse(kind));
        self.depth -= 1;
        self.memo.insert(name, result);
        result
    }

    fn eval(&mut self, expr: &str, nesting: usize) -> Interval {
        let expr = expr.trim();
        if expr.as_bytes().first().is_some_and(u8::is_ascii_digit)
            && expr.bytes().all(|b| b.is_ascii_digit())
        {
            return number(expr).unwrap_or(UNKNOWN);
        }
        let expr = re!(r"\bas_type<(\w+)>\s*\(").replace_all(expr, |m: &regex::Captures<'_>| {
            if Kind::parse(&m[1]) == Kind::Unknown {
                "as_type(".to_owned()
            } else {
                format!("as_type_{}(", &m[1])
            }
        });
        let mut tokens = Vec::new();
        let mut last = 0;
        let grammar = re!(
            r"0[xX][0-9a-fA-F]+[uU]?|[0-9]+\.[0-9]*(?:[eE][-+]?[0-9]+)?f?|[0-9]+[uU]?|[A-Za-z_]\w*(?:\.\w+)*|\.\w+|<<|>>|<=|>=|==|!=|&&|\|\||[-+*/%&|^~!?:(),<>\[\]]"
        );
        for token in grammar.find_iter(&expr) {
            if !expr[last..token.start()].trim().is_empty() {
                return UNKNOWN;
            }
            tokens.push(token.as_str());
            last = token.end();
        }
        if last != expr.len() {
            return UNKNOWN;
        }
        let mut parser = Parser {
            tokens: &tokens,
            eval: self,
        };
        let result = parser.parse(0, nesting);
        if parser.tokens.is_empty() {
            result.unwrap_or(UNKNOWN)
        } else {
            UNKNOWN
        }
    }
}

fn number(text: &str) -> Option<Interval> {
    let raw = text.trim_end_matches(['u', 'U']);
    let unsigned = raw != text;
    let hex = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X"));
    if hex.is_none() && raw.starts_with('0') && raw.bytes().any(|b| b != b'0') {
        return None;
    }
    let Ok(n) = u64::from_str_radix(hex.unwrap_or(raw), if hex.is_some() { 16 } else { 10 }) else {
        return Some(UNKNOWN);
    };
    let kind = if unsigned {
        if u32::try_from(n).is_ok() {
            Kind::Uint
        } else {
            Kind::Ulong
        }
    } else if i32::try_from(n).is_ok() {
        Kind::Int
    } else if hex.is_some() && u32::try_from(n).is_ok() {
        Kind::Uint
    } else if i64::try_from(n).is_ok() {
        Kind::Long
    } else if hex.is_some() {
        Kind::Ulong
    } else {
        return Some(UNKNOWN);
    };
    Some(kind.fit(n.into(), n.into()))
}

fn precedence(op: &str) -> Option<u8> {
    Some(match op {
        "||" => 1,
        "&&" => 2,
        "|" => 3,
        "^" => 4,
        "&" => 5,
        "==" | "!=" => 6,
        "<" | ">" | "<=" | ">=" => 7,
        "<<" | ">>" => 8,
        "+" | "-" => 9,
        "*" | "/" | "%" => 10,
        _ => return None,
    })
}

struct Parser<'a, 's, 'e, 't> {
    tokens: &'t [&'t str],
    eval: &'e mut Eval<'a, 's>,
}

impl<'t> Parser<'_, '_, '_, 't> {
    fn take(&mut self) -> Option<&'t str> {
        let (&first, rest) = self.tokens.split_first()?;
        self.tokens = rest;
        Some(first)
    }
    fn eat(&mut self, expected: &str) -> bool {
        if self.tokens.first() == Some(&expected) {
            self.tokens = &self.tokens[1..];
            true
        } else {
            false
        }
    }

    fn parse(&mut self, level: u8, depth: usize) -> Option<Interval> {
        // Limit the native stack even for damaged generated sources.
        if depth > 128 {
            return None;
        }
        let first = self.take()?;
        let mut left = match first {
            "+" | "-" | "!" | "~" | "*" => {
                let x = self.parse(11, depth + 1)?;
                let k = x.kind.promote();
                match first {
                    "+" => x.cast(k),
                    "-" => {
                        x.lo.zip(x.hi)
                            .map_or_else(|| k.range(), |(lo, hi)| k.fit(-hi, -lo))
                    }
                    "!" => Kind::Bool.range(),
                    _ => UNKNOWN,
                }
            }
            _ => {
                let mut x = self.primary(first, depth + 1)?;
                loop {
                    if self.eat("[") {
                        self.parse(0, depth + 1)?;
                        self.eat("]").then_some(())?;
                    } else if self.tokens.first().is_some_and(|t| t.starts_with('.')) {
                        self.take()?;
                    } else {
                        break;
                    }
                    x = UNKNOWN;
                }
                x
            }
        };
        while let Some(p) = self
            .tokens
            .first()
            .and_then(|t| precedence(t))
            .filter(|p| *p >= level)
        {
            let op = self.take()?;
            left = left.combine(op, self.parse(p + 1, depth + 1)?);
        }
        if level == 0 && self.eat("?") {
            let a = self.parse(0, depth + 1)?;
            self.eat(":").then_some(())?;
            let b = self.parse(0, depth + 1)?;
            let kind = a.kind.common(b.kind);
            let a = a.cast(kind);
            let b = b.cast(kind);
            left = Interval {
                lo: a.lo.zip(b.lo).map(|(x, y)| x.min(y)),
                hi: a.hi.zip(b.hi).map(|(x, y)| x.max(y)),
                kind,
            };
        }
        Some(left)
    }

    fn primary(&mut self, t: &str, depth: usize) -> Option<Interval> {
        if t == "(" {
            let x = self.parse(0, depth)?;
            return self.eat(")").then_some(x);
        }
        if t.as_bytes()[0].is_ascii_digit() {
            return if t.contains('.') {
                Some(UNKNOWN)
            } else {
                number(t)
            };
        }
        if !t.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
            return None;
        }
        if self.eat("(") {
            let mut args = Vec::new();
            if !self.eat(")") {
                loop {
                    args.push(self.parse(0, depth)?);
                    if self.eat(")") {
                        break;
                    }
                    self.eat(",").then_some(())?;
                }
            }
            return Some(Interval::call(t, &args));
        }
        Some(match t {
            "true" => Kind::Bool.fit(1, 1),
            "false" => Kind::Bool.fit(0, 0),
            _ if t.len() > 1
                && t.starts_with('_')
                && t[1..].bytes().all(|b| b.is_ascii_digit()) =>
            {
                self.eval.variable(t, depth)
            }
            _ => UNKNOWN,
        })
    }
}

// Count a binding only as a complete identifier. The diagnostic helper also
// accepts punctuation and empty names, following the upstream word boundaries.
fn uses_of(src: &str, name: &str) -> (usize, usize) {
    let simple = name.starts_with(word) && name.ends_with(word);
    let mut uses = 0;
    let mut declared = 0;
    let mut cursor = 0;
    let mut used_to = 0;
    let mut declared_to = 0;
    while let Some(delta) = src[cursor..].find(name) {
        let at = cursor + delta;
        let end = at + name.len();
        let before = src[..at].ends_with(word);
        let after = src[end..].starts_with(word);
        let start_word = src[at..].starts_with(word);
        let end_word = src[..end].ends_with(word);
        if before != start_word {
            if after != end_word && (simple || at >= used_to) {
                uses += 1;
                used_to = end;
            }
            if (simple || at >= declared_to)
                && let Some(rest) = src[end..].trim_start().strip_prefix("[[id(")
            {
                declared += 1;
                declared_to = src.len() - rest.len();
            }
        }
        let Some(c) = src[at..].chars().next() else {
            break;
        };
        cursor = at + c.len_utf8();
    }
    (uses, declared)
}

fn extent(scope: &Scope<'_>, name: &str) -> Option<i128> {
    let (uses, declared) = uses_of(scope.source, name);
    let mut remaining = uses.checked_sub(declared)?;
    let mut seen = HashSet::new();
    let mut bytes = 0;
    let prefix = format!("(*spvDescriptorSet0.{name})._m0[");
    let mut rest = scope.source;
    while let Some((_, index)) = rest.split_once(&prefix) {
        let Some((expr, tail)) = index.split_once(']') else {
            break;
        };
        rest = tail;
        if expr.is_empty() {
            continue;
        }
        remaining = remaining.checked_sub(1)?;
        if seen.insert(expr) {
            let high = scope.evaluate(expr).cap()?;
            bytes = bytes.max(16 * (high + 1));
            if bytes >= 65536 {
                return None;
            }
        }
    }
    (remaining == 0).then_some(bytes)
}

fn unwritten(source: &str, name: &str) -> bool {
    let target = format!("spvDescriptorSet0.{name}");
    for (at, _) in source.match_indices(&target) {
        let after = &source[at + target.len()..];
        if target.ends_with(word) == after.starts_with(word) {
            continue;
        }
        let Some(before) = source[..at].strip_suffix("(*") else {
            return false;
        };
        if before.ends_with('&') {
            return false;
        }
        let Some(index) = after.strip_prefix(")._m0").filter(|x| x.starts_with('[')) else {
            return false;
        };
        let mut depth = 0;
        let mut suffix = "";
        for (offset, c) in index.char_indices() {
            match c {
                '[' => depth += 1,
                ']' => depth -= 1,
                _ if depth == 0 && c != '.' && !word(c) => {
                    suffix = index[offset..].trim_start();
                    break;
                }
                _ => {}
            }
        }
        if !suffix.starts_with("==") && re!(r"^(?:=|[-+*/%&|^]=|<<=|>>=|\+\+|--)").is_match(suffix)
        {
            return false;
        }
    }
    true
}

fn reflection(fields: &Value) -> Option<Value> {
    serde_json::from_str(fields["reflection"].as_str()?).ok()
}

// Embedded C1 data is hex. A shared bank reserves whole 256-byte units
// followed by a zero-filled guard unit, including for empty data.
fn c1_span(fields: &Value) -> Option<usize> {
    let row = reflection(fields)?;
    let encoded = match row.as_object()?.get("c1") {
        None | Some(Value::Null) => 0,
        Some(Value::String(text)) => text.chars().count(),
        Some(Value::Array(values)) => values.len(),
        Some(Value::Object(values)) => values.len(),
        _ => return None,
    };
    Some((encoded / 2).div_ceil(256) * 256 + 256)
}

fn unproven(scope: &Scope<'_>, fields: &Value) -> bool {
    let span = OnceCell::new();
    let mut seen = HashSet::new();
    re!(r"\b[a-z]+_c1\)\._m0\[([^\]]+)\]")
        .captures_iter(scope.source)
        .any(|m| {
            let (_, [expr]) = m.extract();
            seen.insert(expr)
                && span.get_or_init(|| c1_span(fields)).is_none_or(|size| {
                    scope
                        .evaluate(expr)
                        .cap()
                        .is_none_or(|high| 16 * (high + 1) > size as i128)
                })
        })
}

// Each guard must itself have one unambiguous definition. Reuse the
// evaluator and its temporary cache for all row indices in this function.
pub(crate) fn uniform_bounds<'a>(
    source: &str,
    checks: impl Iterator<Item = (&'a str, &'a str)>,
) -> HashMap<&'a str, [Option<i128>; 2]> {
    let scope = Scope::new(source);
    let defs = scope.defs.get_or_init(|| definitions(source));
    let mut evaluator = Eval {
        scope: &scope,
        memo: HashMap::new(),
        depth: 0,
    };
    let mut bounds = HashMap::new();
    for (name, index) in checks {
        if defs.contains_key(name) {
            let interval = evaluator.eval(index, 0);
            bounds.insert(name, [interval.lo, interval.hi]);
        }
    }
    bounds
}

// The rewriter uses the public Interval helper on successive expressions in
// one function. Preserve its temporary cache, including cycle/depth results.
fn expression(fields: &Value) -> Result<Value> {
    let mut defs = Definitions::new();
    let mut memo = HashMap::new();
    if let Some(values) = fields["definitions"].as_object() {
        for (name, row) in values {
            let kind = row[0].as_str().context("Invalid integer type")?;
            let expr = row[1].as_str().context("Invalid initializer")?;
            defs.insert(name.as_str(), (kind, expr));
            if let Some(pair) = fields["memo"].get(name) {
                let integer = |v: &Value| {
                    v.as_i64()
                        .map(i128::from)
                        .or_else(|| v.as_u64().map(i128::from))
                };
                let value = Interval {
                    lo: integer(&pair[0]),
                    hi: integer(&pair[1]),
                    kind: Kind::parse(kind),
                };
                memo.insert(name.as_str(), value);
            }
        }
    }
    let scope = Scope {
        source: "",
        defs: OnceCell::from(defs),
    };
    let mut evaluator = Eval {
        scope: &scope,
        memo,
        depth: 0,
    };
    let result = evaluator.eval(fields["expr"].as_str().context("Missing expression")?, 0);
    let mut additions = serde_json::Map::new();
    for (name, value) in evaluator.memo {
        if fields["memo"].get(name).is_none() {
            additions.insert(
                name.into(),
                json!([value.lo, value.hi, scope.defs.get().unwrap()[name].0]),
            );
        }
    }
    Ok(json!([result.lo, result.hi, additions]))
}

pub(crate) fn run(action: &str, fields: &Value) -> Result<Value> {
    if action == "expression" {
        return expression(fields);
    }
    if action == "span" {
        return Ok(json!(c1_span(fields)));
    }
    let src = fields["src"].as_str().context("Missing Metal source")?;
    let scope = Scope::new(src);
    match action {
        "definitions" => return Ok(json!(definitions(src))),
        "unproven" => return Ok(json!(unproven(&scope, fields))),
        "uses" => {
            return Ok(json!(uses_of(
                src,
                fields["name"].as_str().context("Missing binding name")?
            )));
        }
        "extents" | "unwritten" | "tokens" => {}
        _ => bail!("Unsupported shader extent operation {action}"),
    }
    let cbuf = fields["cbuf"]
        .as_str()
        .context("Missing uniform buffer kind")?;
    let sbuf = fields["sbuf"]
        .as_str()
        .context("Missing storage buffer kind")?;
    let row;
    let bindings = if action == "tokens" {
        row = reflection(fields).unwrap_or(Value::Null);
        let Some(bindings) = row["bindings"].as_array() else {
            return Ok(json!(""));
        };
        bindings
    } else {
        fields["bindings"]
            .as_array()
            .context("Missing reflection bindings")?
    };
    let mut uniform = BTreeMap::new();
    let mut readonly = BTreeSet::new();
    for binding in bindings {
        let Some(kind) = binding["kind"].as_str() else {
            continue;
        };
        if kind != cbuf && kind != sbuf {
            continue;
        }
        let Some(reg) = binding["reg"].as_i64() else {
            continue;
        };
        let name = binding["msl_name"]
            .as_str()
            .context("Missing MSL binding name")?;
        if kind == cbuf
            && action != "unwritten"
            && let Some(size) = extent(&scope, name)
        {
            uniform.insert(reg, size);
        }
        if kind == sbuf && action != "extents" && unwritten(src, name) {
            readonly.insert(reg);
        }
    }
    Ok(match action {
        "extents" => json!(uniform.into_iter().collect::<Vec<_>>()),
        "unwritten" => json!(readonly),
        _ => json!(
            uniform
                .into_iter()
                .map(|(reg, n)| format!("{reg}:{n}"))
                .chain(readonly.into_iter().map(|reg| format!("s{reg}")))
                .collect::<Vec<_>>()
                .join(" ")
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_promotions_and_wraparound() {
        let scope = Scope::new("uint _1 = tid & 31u; int _2 = int(_1) + 2;");
        assert_eq!(scope.evaluate("_2 * 4").cap(), Some(132));
        assert_eq!(scope.evaluate("uint(tid) >> 29").cap(), Some(7));
        assert_eq!(scope.evaluate("int(short(tid & 65535u))").cap(), None);
        assert_eq!(
            scope.evaluate("min(int(tid & 65535u) * 65536, 15)").cap(),
            None
        );
        let max = "0xffffffffffffffffu";
        assert_eq!(
            scope.evaluate(&format!("{max} * {max}")).cap(),
            Some(u64::MAX.into())
        );
        assert_eq!(scope.evaluate("_1 - 1u").cap(), Some(u32::MAX.into()));
    }

    #[test]
    fn lazy_temp_lookup_requires_unique_initializers_and_no_writes() {
        let scope = Scope::new(
            "uint _1 = 7; uint _1 = 7; int _2 = 8; _2 <<= 1; uint _3 = 1; uint _3 = 2; int _4 = _4;",
        );
        assert_eq!(scope.evaluate("clamp(tid, 0, 7)").cap(), Some(7));
        assert!(scope.defs.get().is_none());
        assert_eq!(scope.evaluate("_1").cap(), Some(7));
        for expr in ["_2", "_3", "_4", "7 +", "int(a) ?", "((1)"] {
            assert_eq!(scope.evaluate(expr).cap(), None, "{expr}");
        }
    }

    #[test]
    fn uniform_extent_and_c1_bank_have_different_limits() {
        let fields = json!({"reflection":r#"{"c1":"01"}"#});
        assert_eq!(c1_span(&fields), Some(512));
        for (row, size, unbounded) in [
            (31, Some(512), false),
            (32, Some(528), true),
            (4094, Some(65520), true),
            (4095, None, true),
        ] {
            let text = format!("(*spvDescriptorSet0.cp_c1)._m0[{row}]");
            let scope = Scope::new(&text);
            assert_eq!(extent(&scope, "cp_c1"), size);
            assert_eq!(unproven(&scope, &fields), unbounded);
        }
    }

    #[test]
    fn storage_pointer_escape_is_a_possible_write() {
        let value = "(*spvDescriptorSet0.fp_s0)._m0[indices[i]].v.x";
        assert!(unwritten(&format!("{value} == x"), "fp_s0"));
        for statement in [
            format!("atomic(&{value})"),
            format!("{value} >>= 1"),
            "pass(spvDescriptorSet0.fp_s0)".into(),
        ] {
            assert!(!unwritten(&statement, "fp_s0"));
        }
    }
}
