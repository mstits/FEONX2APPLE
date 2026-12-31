//! Coalesce adjacent storage reads in straight-line Metal code, and promote
//! bindings whose only uses are direct reads to the constant address space.
use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt::Write,
    ops::Range,
    sync::LazyLock,
};

macro_rules! pattern {
    ($name:ident, $source:literal) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($source).unwrap());
    };
}

pattern!(
    DECL,
    r"(?m)^\s*(const device) _[0-9A-Za-z_]+\* ([a-z]p_s[0-9]+) \[\[id\([0-9]+\)\]\];"
);
pattern!(
    ADD,
    r"^int (_[0-9A-Za-z_]+) = (_[0-9A-Za-z_]+) \+ (-?[0-9]+);$"
);
pattern!(
    SHIFT,
    r"^uint (_[0-9A-Za-z_]+) = uint\(int\(uint\((_[0-9A-Za-z_]+)\) >> uint\(2\)\)\);$"
);
pattern!(COPY, r"^int (_[0-9A-Za-z_]+) = int\((_[0-9A-Za-z_]+)\);$");
pattern!(
    GUARD,
    r"^bool (_[0-9A-Za-z_]+) = \(uint\((_[0-9A-Za-z_]+)\) \+ (\(\*spvDescriptorSet0\.[a-z]+_c([0-9]+)\)\._m0\[[0-9]+\]\.[xyzw])\) < (\(\*spvDescriptorSet0\.[a-z]+_c([0-9]+)\)\._m0\[[0-9]+\]\.[xyzw]);$"
);
pattern!(
    WRITE,
    r"atomic_|_barrier\(|\.write\(|^\s*\*|(?:\]|^\s*_[0-9A-Za-z_]+)\s*(?:[-+*/%|&^]|<<|>>)?=(?:[^=]|$)"
);
pattern!(
    PLAIN,
    r"\(\*spvDescriptorSet0\.([a-z]p_s[0-9]+)\)\._m0\[int\((_[0-9A-Za-z_]+)\)\]"
);
pattern!(
    BOUNDED,
    r"select\(0u, \(\*spvDescriptorSet0\.([a-z]p_s[0-9]+)\)\._m0\[(_[0-9A-Za-z_]+) \? (_[0-9A-Za-z_]+) : 0\], (_[0-9A-Za-z_]+)\)"
);

#[derive(Default)]
struct Definitions<'a> {
    sums: HashMap<&'a str, (&'a str, i64)>,
    shifts: HashMap<&'a str, &'a str>,
    copies: HashMap<&'a str, &'a str>,
    guards: HashMap<&'a str, (&'a str, &'a str, &'a str)>,
}

impl<'a> Definitions<'a> {
    fn collect(source: &'a str, bank: &str) -> Self {
        let mut defs = Self::default();
        for line in source.split('\n').map(str::trim) {
            if line.starts_with("int _") {
                if let Some((_, [name, src, k])) = ADD.captures(line).map(|m| m.extract()) {
                    if let Ok(offset) = k.parse() {
                        defs.sums.insert(name, (src, offset));
                    }
                } else if let Some((_, [name, src])) = COPY.captures(line).map(|m| m.extract()) {
                    defs.copies.insert(name, src);
                }
            } else if line.starts_with("uint _") {
                if let Some((_, [name, src])) = SHIFT.captures(line).map(|m| m.extract()) {
                    defs.shifts.insert(name, src);
                }
            } else if line.starts_with("bool _")
                && let Some((_, [name, index, before, b1, total, b2])) =
                    GUARD.captures(line).map(|m| m.extract())
                && b1 == bank
                && b2 == bank
            {
                defs.guards.insert(name, (index, before, total));
            }
        }
        defs
    }

    fn root(&self, mut name: &'a str) -> Option<(&'a str, i64)> {
        let mut offset = 0i64;
        for _ in 0..64 {
            let Some(&(src, add)) = self.sums.get(name) else {
                break;
            };
            offset = offset.checked_add(add)?;
            name = src;
        }
        Some((name, offset))
    }

    // A line with several candidate loads cannot be moved as one expression.
    fn read(&self, text: &'a str, line: usize) -> Option<(Group<'a>, i64, Read<'a>)> {
        if !text.contains("(*spvDescriptorSet0.") {
            return None;
        }
        let mut plain = PLAIN.captures_iter(text);
        let mut bounded = BOUNDED.captures_iter(text).filter(|m| m[2] == m[4]);
        let (matched, buf, index, shifted, bound) = match (plain.next(), bounded.next()) {
            (Some(m), None) if plain.next().is_none() => {
                let (_, [buf, index]) = m.extract();
                (m, buf, index, index, None)
            }
            (None, Some(m)) if bounded.next().is_none() => {
                let (_, [buf, check, index, _]) = m.extract();
                let &(signed, before, total) = self.guards.get(check)?;
                if signed != index {
                    return None;
                }
                (
                    m,
                    buf,
                    index,
                    *self.copies.get(index)?,
                    Some((before, total)),
                )
            }
            _ => return None,
        };
        let (base, offset) = self.root(self.shifts.get(shifted)?)?;
        let read = Read {
            line,
            span: matched.get(0)?.range(),
            index,
        };
        Some((Group { buf, base, bound }, offset, read))
    }
}

#[derive(Hash, PartialEq, Eq, Clone, Copy)]
struct Group<'a> {
    buf: &'a str,
    base: &'a str,
    bound: Option<(&'a str, &'a str)>,
}

struct Read<'a> {
    line: usize,
    span: Range<usize>,
    index: &'a str,
}

fn declaration(group: Group<'_>, first: &str, count: usize, name: &str) -> String {
    let array = format!("(*spvDescriptorSet0.{})._m0", group.buf);
    let ty = format!("packed_uint{count}");
    let Some((before, total)) = group.bound else {
        return format!("{ty} {name} = *(const device {ty}*)&{array}[int({first})];");
    };
    // A bounded vector may cross the end of the binding. In that case each
    // in-range lane still returns its own value, and each missing one is zero.
    let check = |i: usize| format!("(uint({first} + {i}) + {before}) < {total}");
    let mut out = format!(
        "bool {name}_in = {} && {};\n{ty} {name} = {name}_in ? *(const device {ty}*)&{array}[{first}] : {ty}(",
        check(0),
        check(count - 1)
    );
    for i in 0..count {
        if i != 0 {
            out.push_str(", ");
        }
        let ok = check(i);
        write!(out, "select(0u, {array}[{ok} ? {first} + {i} : 0], {ok})").unwrap();
    }
    out.push_str(");");
    out
}

fn wide_loads(source: &str, bank: &str) -> Option<String> {
    if !source.contains(" >> uint(2)") {
        return None;
    }
    let ro: HashSet<_> = DECL
        .captures_iter(source)
        .map(|m| m.extract::<2>().1[1])
        .collect();
    if ro.is_empty() {
        return None;
    }
    let defs = Definitions::collect(source, bank);
    let mut active = HashMap::new();
    let mut groups = Vec::new();
    for (i, line) in source.split('\n').enumerate() {
        if line.contains(['{', '}']) || WRITE.is_match(line) {
            // A store, control-flow edge or reassignment invalidates every
            // candidate, even those on a different (possibly aliased) binding.
            active.clear();
            continue;
        }
        if let Some((group, offset, read)) = defs.read(line, i)
            && ro.contains(group.buf)
            && offset % 4 == 0
        {
            // Number groups by encounter order, then emit vectors in address order.
            let slot = *active.entry(group).or_insert_with(|| {
                groups.push((group, BTreeMap::new()));
                groups.len() - 1
            });
            groups[slot].1.entry(offset).or_insert(read);
        }
    }
    if groups.is_empty() {
        return None;
    }
    let mut lines: Vec<_> = source.split('\n').map(std::borrow::Cow::Borrowed).collect();
    let mut next = 0;
    for (group, words) in groups {
        for (&base, first) in &words {
            if base % 16 != 0 {
                continue;
            }
            let count = (0..4)
                .take_while(|lane| words.contains_key(&(base + 4 * lane)))
                .count();
            if count < 2
                || (1..count).any(|lane| words[&(base + 4 * lane as i64)].line < first.line)
            {
                continue;
            }
            let name = format!("_dmw{next}");
            next += 1;
            let decl = declaration(group, first.index, count, &name);
            for (lane, suffix) in "xyzw".chars().take(count).enumerate() {
                let read = &words[&(base + 4 * lane as i64)];
                let line = lines[read.line].to_mut();
                line.replace_range(read.span.clone(), &format!("{name}.{suffix}"));
                if lane == 0 {
                    let indent = &line[..line.len() - line.trim_start().len()];
                    let prefix =
                        format!("{indent}{}\n", decl.replace('\n', &format!("\n{indent}")));
                    line.insert_str(0, &prefix);
                }
            }
        }
    }
    (next != 0).then(|| lines.join("\n"))
}

pattern!(REFERENCE, r"\bdevice\s+([^;{}()&]*)&");
pattern!(STRUCT, r"^_[0-9]+$");
pattern!(MENTION, r"\b[a-z]p_s[0-9]+\b");
pattern!(
    ACCESS,
    r"(&\s*(?:\(\s*)*)?\(\*spvDescriptorSet0\.([a-z]p_s[0-9]+)\)\._m0\["
);
// The packed cast always has a fixed width. Check only that prefix, so a
// large image with thousands of loads never rescans earlier shader text.
fn packed_cast(prefix: &str) -> Option<Range<usize>> {
    const TEMPLATE: &[u8] = b"*(const device packed_uint";
    let start = prefix.len().checked_sub(TEMPLATE.len() + 3)?;
    let suffix = prefix.as_bytes()[start..].strip_prefix(TEMPLATE)?;
    if !matches!(suffix, [b'2'..=b'4', b'*', b')']) {
        return None;
    }
    Some(start + 2..start + 2 + "const device".len())
}

fn element_reference(msl: &str) -> bool {
    REFERENCE.captures_iter(msl).any(|m| {
        let ty = m[1].trim();
        if ty == "dm_loop_state" || STRUCT.is_match(ty) {
            return false;
        }
        if ty == "T" {
            let tail: String = msl[m.get(0).unwrap().end()..].chars().take(16).collect();
            if tail
                .trim_start()
                .strip_prefix("operator")
                .is_some_and(|t| t.trim_start().starts_with('['))
            {
                return false;
            }
        }
        true
    })
}

#[derive(Default)]
struct Usage {
    mentions: usize,
    accesses: usize,
    escapes: bool,
    casts: Vec<Range<usize>>,
}

fn constant_reads(source: &str, slots: &[Value], mode: &str) -> Option<String> {
    if slots.is_empty()
        || matches!(mode, "" | "off" | "0")
        || !DECL.is_match(source)
        || element_reference(source)
    {
        return None;
    }

    let mut usage: HashMap<&str, Usage> = HashMap::new();
    for m in MENTION.find_iter(source) {
        usage.entry(m.as_str()).or_default().mentions += 1;
    }
    for m in ACCESS.captures_iter(source) {
        let info = usage.entry(m.get(2)?.as_str()).or_default();
        info.accesses += 1;
        if let Some(address) = m.get(1) {
            // Only a packed cast produced by wide_loads may take an address.
            if address.as_str() == "&"
                && let Some(span) = packed_cast(&source[..address.start()])
            {
                info.casts.push(span);
            } else {
                info.escapes = true;
            }
        }
    }

    let mut edits = Vec::new();
    for m in DECL.captures_iter(source) {
        let buf = &m[2];
        let Some(info) = usage.get(buf) else { continue };
        if info.accesses == 0 || info.escapes || info.accesses + 1 != info.mentions {
            continue;
        }
        let Ok(slot) = buf[4..].parse::<u64>() else {
            continue;
        };
        if slots.iter().any(|n| n.as_u64() == Some(slot))
            && (mode == "all" || mode.split(',').any(|s| s.trim() == &buf[..2]))
        {
            edits.push(m.get(1)?.range());
            edits.extend_from_slice(&info.casts);
        }
    }
    if edits.is_empty() {
        return None;
    }
    edits.sort_unstable_by_key(|e| e.start);
    let mut out = String::with_capacity(source.len());
    let mut pos = 0;
    for edit in edits {
        out.push_str(&source[pos..edit.start]);
        out.push_str("constant");
        pos = edit.end;
    }
    out.push_str(&source[pos..]);
    Some(out)
}

pub(crate) fn run(action: &str, req: &Value) -> Result<Value> {
    let msl = req["msl"].as_str().context("Missing Metal source")?;
    let out = match action {
        "wide_loads" => wide_loads(
            msl,
            &req["bank"]
                .as_u64()
                .context("Missing length bank")?
                .to_string(),
        ),
        "constant_reads" => constant_reads(
            msl,
            req["read_only"]
                .as_array()
                .context("Missing read-only slots")?,
            req["mode"].as_str().context("Missing shader stage")?,
        ),
        _ => bail!("Unknown storage rewrite {action}"),
    };
    Ok(out.map_or(Value::Null, Value::String))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO_WORDS: &str = "\
const device _7* fp_s2 [[id(4)]];
int _a = _root + 16;
int _b = _a + 4;
uint _x = uint(int(uint(_a) >> uint(2)));
uint _y = uint(int(uint(_b) >> uint(2)));
uint _p = (*spvDescriptorSet0.fp_s2)._m0[int(_x)];
uint _q = (*spvDescriptorSet0.fp_s2)._m0[int(_y)];";

    #[test]
    fn packed_cast_and_binding_move_together() {
        let packed = wide_loads(TWO_WORDS, "27").unwrap();
        assert!(packed.contains("uint _p = _dmw0.x;\nuint _q = _dmw0.y;"));
        let slots = [Value::from(2)];
        let promoted = constant_reads(&packed, &slots, "fp").unwrap();
        assert!(promoted.starts_with("constant _7* fp_s2"));
        assert!(promoted.contains("*(constant packed_uint2*)"));
        assert!(constant_reads(&packed, &slots, "vp").is_none());
        for escape in [
            "f(&((*spvDescriptorSet0.fp_s2)._m0[0]));",
            "uint f(device uint& x);",
            "use(spvDescriptorSet0.fp_s2);",
        ] {
            assert!(constant_reads(&format!("{packed}\n{escape}"), &slots, "all").is_none());
        }
    }

    #[test]
    fn never_reorder_across_an_aliasing_write_or_branch() {
        for boundary in [
            "}",
            "_a = _b;",
            "array[i] += 1;",
            "threadgroup_barrier(flags);",
        ] {
            let msl = TWO_WORDS.replace("uint _q", &format!("{boundary}\nuint _q"));
            assert!(wide_loads(&msl, "27").is_none());
        }
        assert!(wide_loads(&TWO_WORDS.replace(" + 16;", " + 4;"), "27").is_none());
    }
}
