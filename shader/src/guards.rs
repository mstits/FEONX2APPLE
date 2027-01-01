//! Function-local uniform proofs and HMMA matrix reuse in generated Metal.
//! Keep all source positions as byte offsets within Rust. Only the public
//! Python bslot helper accepts character offsets.
use crate::{extent, rewrite};
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet, btree_map::Entry};
use std::sync::LazyLock;

macro_rules! re {
    ($pattern:literal) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).unwrap());
        &*RE
    }};
}

fn bounded_uniform_reads(msl: &str, size_bank: u64) -> Result<Value> {
    let size_bank = size_bank.to_string();
    let marker = format!("_c{size_bank})._m0[");
    let row_check = re!(
        r"(?m)^[ \t]*bool (_\d+) = uint\((_\d+)\) < \(\(\*spvDescriptorSet0\.([a-z]+)_c(\d+)\)\._m0\[(\d+)\]\.([xyzw]) >> 4u\);[ \t]*$"
    );
    let mut facts = Vec::new();
    let mut any = false;
    for body in rewrite::body_pattern().find_iter(msl) {
        let body = body.as_str();
        let mut local = Map::new();
        if body.contains(&marker) && body.contains("select(") {
            let rows: Vec<_> = row_check
                .captures_iter(body)
                .map(|m| m.extract::<6>().1)
                .filter(|row| row[3] == size_bank)
                .collect();
            if !rows.is_empty() {
                let bounds = extent::uniform_bounds(body, rows.iter().map(|r| (r[0], r[1])));
                for [name, index, stage, _, row, component] in rows {
                    if let Some([lo, hi]) = bounds.get(name) {
                        // A row outside the reflection table proves nothing.
                        let Ok(row) = row.parse::<u64>() else {
                            continue;
                        };
                        local.insert(name.into(), json!([index, stage, row, component, lo, hi]));
                    }
                }
            }
        }
        any |= !local.is_empty();
        facts.push(Value::Object(local));
    }
    if !any {
        return Ok(Value::Null);
    }
    rewrite::bounded_reads(msl, &Value::Array(facts))
}

const HMMA: &str = "dmsh_hmma16816_f16";
const NAMES: [&str; 20] = [
    "lane", "blk", "a0", "a1", "a2", "a3", "b0", "b1", "acc0", "acc1", "fl", "aaddr", "ao0", "ao1",
    "ao2", "ao3", "astr", "bx0", "bx1", "d1",
];

fn parameters(text: &str) -> Vec<&str> {
    let mut depth = 0;
    let mut start = 0;
    let mut args = Vec::new();
    for (i, ch) in text.match_indices(['<', '>', ',']) {
        match ch {
            "<" => depth += 1,
            ">" => depth -= 1,
            _ if depth == 0 => {
                args.push(text[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    if depth == 0 {
        args.push(text[start..].trim());
    }
    args
}

fn block_end(src: &str, open: usize) -> Result<usize> {
    let mut depth = 0;
    for (i, brace) in src[open..].match_indices(['{', '}']) {
        depth += if brace == "{" { 1 } else { -1 };
        if depth == 0 {
            return Ok(open + i);
        }
    }
    bail!("{HMMA}: block not closed")
}

fn writers(msl: &str) -> HashSet<&str> {
    // Passing an argument to a helper with a writable thread reference
    // invalidates register reuse even when the argument is not assigned here.
    re!(r"\b(\w+)\(([^()]*)\)\s*\{")
        .captures_iter(msl)
        .filter_map(|m| {
            let (_, [name, params]) = m.extract();
            let writes = name != HMMA
                && re!(r"\bthread ").find_iter(params).any(|prefix| {
                    let ty = &params[prefix.end()..];
                    !re!(r"^const\b").is_match(ty) && re!(r"^[\w<>, ]+&").is_match(ty)
                });
            writes.then_some(name)
        })
        .collect()
}

struct Call<'a> {
    // Offset of the call in its enclosing function body.
    start: usize,
    // Byte position of the closing parenthesis in the full shader.
    close: usize,
    b0: &'a str,
    b1: &'a str,
    out: &'a str,
}

impl<'a> Call<'a> {
    fn new(start: usize, close: usize, args: &[&'a str]) -> Option<Self> {
        Some(Self {
            start,
            close,
            b0: *args.get(6)?,
            b1: *args.get(7)?,
            out: *args.get(19)?,
        })
    }
}

fn write_counts<'a>(
    body: &'a str,
    calls: &[Call<'a>],
    writers: &HashSet<&str>,
) -> HashMap<&'a str, usize> {
    let mut counts = HashMap::new();
    let writes = re!(r"\b(\w+)[ \t]*(?:(?:<<|>>|[-+*/%&|^])?=|\+\+|--)|(?:\+\+|--|&)[ \t]*(\w+)");
    for m in writes.captures_iter(body) {
        let full = m.get(0).unwrap();
        if full.as_str().ends_with('=') && body[full.end()..].starts_with('=') {
            continue;
        }
        let name = m.get(1).or_else(|| m.get(2)).unwrap().as_str();
        *counts.entry(name).or_default() += 1;
    }
    for call in calls {
        *counts.entry(call.out).or_default() += 1;
    }
    if writers.is_empty() {
        return counts;
    }
    for m in re!(r"\b(\w+)\(").captures_iter(body) {
        if !writers.contains(&m[1]) {
            continue;
        }
        let tail = &body[m.get(0).unwrap().end()..];
        let mut depth = 1;
        let mut end = tail.len();
        for (i, paren) in tail.match_indices(['(', ')']) {
            depth += if paren == "(" { 1 } else { -1 };
            if depth == 0 {
                end = i;
                break;
            }
        }
        for word in re!(r"\b[A-Za-z_]\w*\b").find_iter(&tail[..end]) {
            *counts.entry(word.as_str()).or_default() += 1;
        }
    }
    counts
}

// A reusable operand must trace back through single-assignment copies
// to a top-level declaration. Keep group order by first call, even when
// the first use of a pair is nested and a later use first fills its slot.
fn bslots<'a>(body: &'a str, calls: &[Call<'a>], writers: &HashSet<&str>) -> Vec<(usize, usize)> {
    if calls.len() < 2 {
        return Vec::new();
    }
    let counts = write_counts(body, calls, writers);
    let mut depth = 0;
    let levels: Vec<_> = body
        .match_indices(['{', '}'])
        .map(|(i, brace)| {
            depth += if brace == "{" { 1 } else { -1 };
            (i, depth)
        })
        .collect();
    let top = |pos| {
        let index = levels.partition_point(|&(i, _)| i < pos);
        index != 0 && levels[index - 1].1 == 1
    };
    let mut declarations = HashMap::new();
    let decl = re!(
        r"(?m)^[ \t]*(?:const[ \t]+)?[A-Za-z_]\w*(?:<[^<>;]*>)?[ \t]+(\w+)[ \t]*=[ \t]*([^;\n]+);"
    );
    for m in decl.captures_iter(body) {
        let name = m.get(1).unwrap();
        declarations
            .entry(name.as_str())
            .or_insert((m.get(2).unwrap().as_str().trim(), name.start()));
    }
    let canonical = |mut name: &'a str| {
        for _ in 0..64 {
            if counts.get(name) != Some(&1) {
                return None;
            }
            let &(init, pos) = declarations.get(name)?;
            let inner =
                re!(r"^(?:(?:as_type<\w+>|int|uint|float|half|short|ushort)?\((\w+)\)|(\w+))$")
                    .captures(init)
                    .and_then(|m| m.get(1).or_else(|| m.get(2)));
            match inner {
                Some(token) if !token.as_str().starts_with(char::is_numeric) => {
                    name = token.as_str()
                }
                _ => return top(pos).then_some(name),
            }
        }
        None
    };
    let mut ids = HashMap::new();
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (i, call) in calls.iter().enumerate() {
        if let (Some(x), Some(y)) = (canonical(call.b0), canonical(call.b1)) {
            let group = *ids.entry((x, y)).or_insert_with(|| {
                groups.push(Vec::new());
                groups.len() - 1
            });
            groups[group].push(i);
        }
    }
    let mut modes = Vec::new();
    let mut mode = 0;
    for group in groups {
        let mut eligible = group
            .into_iter()
            .skip_while(|&i| !top(calls[i].start))
            .peekable();
        if let Some(first) = eligible.next()
            && eligible.peek().is_some()
        {
            modes.push((first, mode));
            modes.extend(eligible.map(|i| (i, mode + 1)));
            mode += 2;
        }
    }
    modes
}

type Shared<'a> = (&'a str, &'a str);

struct Caller<'a> {
    end: usize,
    shared: Option<Shared<'a>>,
    calls: Vec<Call<'a>>,
}

// Direct loads require exactly one shared array other than the scratch,
// with the same type and name in every calling function.
fn shared_array<'a>(body: &'a str, scratch: &str) -> Option<Shared<'a>> {
    let mut arrays = re!(r"(?m)^[ \t]+threadgroup (spvUnsafeArray<uint, \d+>) (\w+);[ \t]*$")
        .captures_iter(body)
        .map(|m| m.extract().1)
        .filter(|[_, name]| *name != scratch);
    let [ty, name] = arrays.next()?;
    arrays.next().is_none().then_some((ty, name))
}

fn parameter<'a>(param: &'a str, pattern: &Regex) -> Result<&'a str> {
    pattern
        .captures(param)
        .and_then(|m| m.get(1))
        .map(|m| m.as_str())
        .with_context(|| {
            format!(
                "{HMMA}: unexpected parameter {}",
                param.chars().take(100).collect::<String>()
            )
        })
}

fn signature<'a>(ret: &'a str, params: &'a str) -> Result<HashMap<&'static str, &'a str>> {
    let (scratch, plain): (Vec<_>, Vec<_>) = parameters(params)
        .into_iter()
        .partition(|param| param.starts_with("threadgroup "));
    ensure!(
        scratch.len() == 1 && plain.len() == NAMES.len(),
        "{HMMA}: unexpected parameters {}",
        params.chars().take(200).collect::<String>()
    );
    let mut names = HashMap::new();
    let ident = re!(r"(\w+)$");
    for (key, param) in NAMES.into_iter().zip(&plain) {
        names.insert(key, parameter(param, ident)?);
    }
    names.insert("scr", parameter(scratch[0], ident)?);
    names.insert("dt", parameter(plain[19], re!(r"^thread (\w+)&"))?);
    names.insert("rt", ret);
    Ok(names)
}

fn helper(
    mut names: HashMap<&str, &str>,
    params: &str,
    template: &str,
    width: usize,
    shared: Option<Shared<'_>>,
) -> Result<String> {
    let mut extra = format!(
        ", thread simdgroup_half8x8 (&acc)[16], thread simdgroup_half8x8 (&am)[4], thread simdgroup_half8x8 (&bm)[{width}], thread simdgroup_half8x8 (&dk)[48], const int bmode"
    );
    if let Some((ty, _)) = shared {
        extra.push_str(&format!(", threadgroup {ty}& dm_shm"));
        names.extend([
            ("adirect", "(f & 16) != 0"),
            ("agather", "(f & 64) != 0"),
            ("shm_base", "(threadgroup half*)&dm_shm[0]"),
            ("shm_words", "(threadgroup uint*)&dm_shm[0]"),
        ]);
    } else {
        names.extend([
            ("adirect", "false"),
            ("agather", "false"),
            ("shm_base", "(threadgroup half*)nullptr"),
            ("shm_words", "(threadgroup uint*)nullptr"),
        ]);
    }
    // Use the pinned library's Metal template as the sole source for the
    // two matrix multiplies and their intermediate half-precision rounding.
    let mut text = format!("\n{} {HMMA}({params}{extra})\n", names["rt"]);
    let mut pos = 0;
    for m in re!(r"%\((\w+)\)s").captures_iter(template) {
        let whole = m.get(0).unwrap();
        text.push_str(&template[pos..whole.start()]);
        text.push_str(names.get(&m[1]).context("Unknown HMMA placeholder")?);
        pos = whole.end();
    }
    text.push_str(&template[pos..]);
    Ok(text)
}

fn hmma_msl(msl: &str, template: &str) -> Result<Value> {
    let Some(signature_match) = re!(r"\n(\w+) dmsh_hmma16816_f16\(([^)]*)\)\n\{").captures(msl)
    else {
        return Ok(Value::Null);
    };
    let definition = signature_match.get(0).unwrap();
    let (_, [ret, params]) = signature_match.extract();
    let names = signature(ret, params)?;
    let end = block_end(msl, definition.end() - 1)?;
    // Include overlapping function openings. Find each function end and
    // shared array once even when a shader has hundreds of calls per body.
    let opens: Vec<_> = msl
        .match_indices('{')
        .filter_map(|(p, _)| {
            (msl[..p].ends_with('\n') && msl[p + 1..].starts_with('\n')).then_some(p)
        })
        .collect();
    let mut callers = BTreeMap::new();
    for m in re!(r"\bdmsh_hmma16816_f16\(([^()]*)\)").captures_iter(msl) {
        let full = m.get(0).unwrap();
        if (definition.start()..=end).contains(&full.start()) {
            continue;
        }
        let i = opens.partition_point(|&at| at + 2 <= full.start());
        ensure!(i != 0, "{HMMA}: a call outside a function body");
        let at = opens[i - 1];
        let args = parameters(m.get(1).unwrap().as_str());
        let caller = match callers.entry(at) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let end = block_end(msl, at)?;
                ensure!(
                    end >= full.start(),
                    "{HMMA}: a call outside a function body"
                );
                let Some(scratch) = args.last() else {
                    return Ok(Value::Bool(false));
                };
                entry.insert(Caller {
                    end,
                    shared: shared_array(&msl[at..end], scratch),
                    calls: Vec::new(),
                })
            }
        };
        ensure!(
            caller.end >= full.start(),
            "{HMMA}: a call outside a function body"
        );
        let Some(call) = Call::new(full.start() - at, full.end() - 1, &args) else {
            // An incomplete call in the translator's source raises IndexError.
            return Ok(Value::Bool(false));
        };
        caller.calls.push(call);
    }
    let Some(first) = callers.values().next() else {
        return Ok(Value::Null);
    };
    let shared = first
        .shared
        .filter(|_| callers.values().all(|c| c.shared == first.shared));
    let writers = writers(msl);
    let mut width = 2;
    let mut edits = Vec::new();
    for (&open, caller) in &callers {
        let mut modes = vec![-1_i64; caller.calls.len()];
        for (i, mode) in bslots(&msl[open..caller.end], &caller.calls, &writers) {
            width = width.max((mode / 2 + 1) * 2);
            modes[i] = mode as i64;
        }
        for (call, mode) in caller.calls.iter().zip(modes) {
            let mut extra = format!(", dm_acc, dm_am, dm_bm, dm_dk, {mode}");
            if let Some((_, name)) = shared {
                extra.push_str(", ");
                extra.push_str(name);
            }
            edits.push((call.close, call.close, extra));
        }
    }
    edits.push((
        definition.start(),
        end + 1,
        helper(names, params, template, width, shared)?,
    ));
    for open in callers.keys() {
        let decl =
            format!("    simdgroup_half8x8 dm_acc[16], dm_am[4], dm_bm[{width}], dm_dk[48];\n");
        edits.push((open + 2, open + 2, decl));
    }
    // Build the result in one forward pass. Repeated string insertion is
    // quadratic on the large kernels with many calls to this helper.
    edits.sort_unstable_by_key(|edit| edit.0);
    let mut pos = 0;
    let mut out = String::with_capacity(msl.len() + template.len());
    for (start, end, insert) in edits {
        ensure!(pos <= start, "{HMMA}: overlapping edits");
        out.push_str(&msl[pos..start]);
        out.push_str(&insert);
        pos = end;
    }
    out.push_str(&msl[pos..]);
    Ok(Value::String(out))
}

fn public_bslots(body: &str, fields: &Value) -> Result<Value> {
    let pairs: Vec<(usize, Vec<String>)> = serde_json::from_value(fields["calls"].clone())?;
    let writers: HashSet<&str> = fields["writers"]
        .as_array()
        .context("Missing HMMA writers")?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let offsets =
        (!body.is_ascii()).then(|| body.char_indices().map(|(i, _)| i).collect::<Vec<_>>());
    let mut calls = Vec::with_capacity(pairs.len());
    for (index, args) in &pairs {
        let start = match &offsets {
            Some(bytes) => bytes.get(*index).copied().unwrap_or(body.len()),
            None => *index,
        };
        let args = args.iter().map(String::as_str).collect::<Vec<_>>();
        let Some(call) = Call::new(start, 0, &args) else {
            return Ok(Value::Bool(false));
        };
        calls.push(call);
    }
    Ok(json!(bslots(body, &calls, &writers)))
}

pub(crate) fn run(action: &str, fields: &Value) -> Result<Value> {
    let msl = fields["msl"].as_str().context("Missing Metal source")?;
    match action {
        "bounded_uniform_reads" => {
            bounded_uniform_reads(msl, fields["bank"].as_u64().context("Missing size bank")?)
        }
        "hmma_bslots" => public_bslots(msl, fields),
        "hmma_msl" => hmma_msl(
            msl,
            fields["template"].as_str().context("Missing HMMA body")?,
        ),
        _ => bail!("Unknown shader guard operation {action}"),
    }
}
