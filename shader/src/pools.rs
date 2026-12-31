//! Lower descriptor arrays to the host's bounded Metal pools. Keep descriptor
//! order, bitmap marking, buffer bias and fragment-test eligibility in one pass.
//! The MSL helpers come from the pinned chain and are immutable across workers.
use anyhow::{Context, Result, bail, ensure};
use regex::{Captures, Regex};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    fmt::Write,
    ops::Range,
    sync::{LazyLock, OnceLock},
};

macro_rules! pattern {
    ($s:literal) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($s).unwrap());
        &*RE
    }};
}

#[derive(PartialEq)]
struct Templates {
    mark: String,
    buffer: String,
    row: String,
    minimum: u64,
}

static TEMPLATES: OnceLock<Templates> = OnceLock::new();

fn field<'a>(request: &'a Value, key: &str) -> Result<&'a str> {
    request[key]
        .as_str()
        .with_context(|| format!("Missing pool field {key}"))
}

pub(crate) fn run(action: &str, req: &Value) -> Result<Value> {
    let src = || field(req, "src");
    match action {
        "templates" => {
            let templates = Templates {
                mark: field(req, "mark")?.into(),
                buffer: field(req, "buffer")?.into(),
                row: field(req, "row")?.into(),
                minimum: req["minimum"].as_u64().context("Missing pool threshold")?,
            };
            ensure!(
                !templates.mark.is_empty()
                    && !templates.buffer.is_empty()
                    && !templates.row.is_empty(),
                "Missing pool templates"
            );
            if let Err(repeated) = TEMPLATES.set(templates) {
                ensure!(
                    TEMPLATES.get() == Some(&repeated),
                    "Inconsistent pool templates"
                );
            }
            Ok(Value::Null)
        }
        "fallback" => Ok(fallback(field(req, "name")?).into()),
        "image" => Ok(image(field(req, "name")?).into()),
        "row" => Ok(row_fetch(field(req, "name")?).into()),
        "prefix" => {
            let text = src()?;
            Ok(text[..member_prefix(text)].chars().count().into())
        }
        "index" => {
            let text = src()?;
            let end = index_end(text, field(req, "name")?)?;
            Ok(text[..end].chars().count().into())
        }
        "operation" => {
            let text = src()?;
            let (end, out) = operation(
                text,
                field(req, "base")?,
                field(req, "index")?,
                req["row"] == true,
            )?;
            Ok(json!([text[..end].chars().count(), out]))
        }
        "arrays" | "stores" | "early" => {
            let helpers = TEMPLATES.get().context("Missing pool templates")?;
            let src = src()?;
            match action {
                "arrays" => Ok(Value::String(arrays(src, helpers)?)),
                "stores" => Ok(effects(src, helpers).0.into()),
                _ => Ok(early_variant(src, helpers).into()),
            }
        }
        _ => bail!("Unknown pool action {action}"),
    }
}

fn fallback(name: &str) -> bool {
    pattern!(r"^\w+?_cb0_4000000[01](?:_\w*)?$").is_match(name)
}

fn image(name: &str) -> bool {
    pattern!(r"^[a-z]+_i").is_match(name)
}

fn row_fetch(name: &str) -> bool {
    name.ends_with("_cb0_40000001")
}

fn discard(src: &str) -> bool {
    pattern!(r"\bdiscard_fragment\b").is_match(src)
}

fn writes(src: &str) -> bool {
    pattern!(r"(?m)\[\[\s*depth\(|\[\[\s*sample_mask\s*\]\]|\[\[\s*stencil\s*\]\]|\.write\(|\bdm_buffer_write\b|\batomic_\w+_explicit\b|\.atomic_\w+\(|^\s*device\s").is_match(src)
}

fn without_helpers<'a>(src: &'a str, t: &Templates) -> Cow<'a, str> {
    let mut own = Cow::Borrowed(src);
    for helper in [&t.mark, &t.buffer, &t.row] {
        if own.contains(helper) {
            own = Cow::Owned(own.replace(helper, ""));
        }
    }
    own
}

// The generated array accessor can be present without any writable arrays.
// Only the optional variant may discount it when proving that early Z is safe.
fn effects(src: &str, t: &Templates) -> (bool, Option<&'static str>) {
    let own = without_helpers(src, t);
    let body = pattern!(r"(?m)^ +device T& operator \[\] \(size_t pos\) device\n *\{\n *return elements\[pos\];\n *\}").replace_all(&own, "");
    let stores = writes(&body)
        || pattern!(r"\bdevice\b")
            .is_match(&pattern!(r"\bconst\s+device\b").replace_all(&body, ""));
    let variant = if stores {
        None
    } else if discard(&body) {
        Some("read_only")
    } else {
        (own.len() != body.len()).then_some("standard")
    };
    (stores, variant)
}

fn early_variant(src: &str, t: &Templates) -> Option<&'static str> {
    if !src.contains(&t.mark) || src.contains("[[early_fragment_tests]]") {
        return None;
    }
    effects(src, t).1
}

fn closing(src: &str, open: u8, close: u8) -> Option<usize> {
    let mut depth = 1usize;
    for (at, byte) in src.bytes().enumerate() {
        if byte == open {
            depth += 1;
        } else if byte == close {
            depth -= 1;
            if depth == 0 {
                return Some(at);
            }
        }
    }
    None
}

fn index_end(src: &str, name: &str) -> Result<usize> {
    closing(src, b'[', b']')
        .map(|at| at + 1)
        .with_context(|| format!("{name}: unbalanced pool index"))
}

// Preserve the spelling of operands. Only split at top-level commas so that
// constructor expressions and nested reads remain valid Metal.
fn operation(src: &str, base: &str, index: &str, row: bool) -> Result<(usize, String)> {
    let call = pattern!(r"^\.(read|write|get_width|atomic_\w+)\(")
        .captures(src)
        .with_context(|| format!("{base}: unsupported BUFFER table operation"))?;
    let first = call[0].len();
    let mut depth = 1usize;
    let mut split = None;
    let mut more = false;
    let mut end = first;
    for byte in src[first..].bytes() {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b',' if depth == 1 => {
                if split.is_none() {
                    split = Some(end);
                } else {
                    more = true;
                }
            }
            _ => {}
        }
        if depth == 0 {
            break;
        }
        end += 1;
    }
    ensure!(depth == 0, "{base}: unbalanced BUFFER operation");
    let args = &src[first..end];
    let verb = &call[1];
    let out = if row {
        ensure!(
            verb == "read" && split.is_some() && !more,
            "{base}: expected a wrapped 1D fetch"
        );
        format!("dm_pool_read_1d({base}, {index}, {args})")
    } else if verb == "read" {
        format!("dm_buffer_read({base}, {index}, {args})")
    } else if verb == "get_width" {
        format!("dm_buffer_width({base}, {index})")
    } else {
        if verb == "write" {
            ensure!(
                split.is_some() && !more,
                "{base}: unsupported BUFFER write arguments"
            );
        }
        let split =
            split.with_context(|| format!("{base}: unsupported BUFFER atomic arguments"))?;
        let first = src[first..split].trim();
        let rest = src[split + 1..end].trim();
        if verb == "write" {
            format!("dm_buffer_write({base}, {index}, {first}, {rest})")
        } else {
            format!(
                "(&{base}->e[0])[{index}].{verb}(dm_buffer_coord({base}, {index}, {first}), {rest})"
            )
        }
    };
    Ok((end + 1, out))
}

struct Pool {
    name: String,
    element: String,
    count: u64,
    marked: bool,
}

impl Pool {
    fn buffer(&self) -> bool {
        self.element.contains("texture_buffer<")
    }

    fn select(&self, base: &str, expr: &str) -> String {
        let mut index = format!("min(uint({expr}), {base}->n)");
        if self.marked {
            index = format!("dm_pool_mark({base}, {index})");
        }
        format!("(&{base}->e[0])[{index}]")
    }

    fn declare(&self, out: &mut String) -> Result<()> {
        let name = &self.name;
        let el = &self.element;
        let mut table = |kind: &str, ty: &str| {
            let bias = if ty.contains("texture_buffer<") {
                "    uint bias;\n"
            } else {
                ""
            };
            write!(
                out,
                "struct spvPool{kind}_{name}\n{{\n    uint n;\n{bias}    ulong seen;\n    array<{ty}, 1> e;\n}};\n\n"
            )
        };
        if row_fetch(name) {
            ensure!(
                pattern!(r"^texture2d<[a-z]+>$").is_match(el),
                "{name}: unexpected wrapped 1D texture type {el}"
            );
            table("Rows", el)?;
            table("Buffers", "texture_buffer<float>")?;
            table("UBuffers", "texture_buffer<uint>")?;
            table("SBuffers", "texture_buffer<int>")?;
            write!(
                out,
                "struct spvPool_{name}\n{{\n    uint n;\n    constant spvPoolRows_{name}* rows;\n    constant spvPoolBuffers_{name}* buffers;\n    constant spvPoolUBuffers_{name}* ubuffers;\n    constant spvPoolSBuffers_{name}* sbuffers;\n}};\n\n"
            )?;
        } else {
            table("", el)?;
        }
        Ok(())
    }

    fn rewrite_members(&self, src: &str) -> Result<String> {
        let name = &self.name;
        let mut out = String::with_capacity(src.len());
        let mut pos = 0;
        for (at, _) in src.match_indices(&format!(".{name}[")) {
            let start = member_prefix(&src[..at + 1]);
            if start < pos || start > at {
                continue;
            }
            let first = at + name.len() + 2;
            let end = first + index_end(&src[first..], name)?;
            out.push_str(&src[pos..start]);
            out.push_str(&self.select(&src[start..first - 1], &src[first..end - 1]));
            pos = end;
        }
        out.push_str(&src[pos..]);
        // Each use names the pool in the pointer and the bound, plus the
        // optional bitmap mark. Anything left besides its member is an escape.
        let pointers = out.matches(&format!(".{name}->e[0])[")).count() as isize;
        let left =
            words(&out, name).count() as isize - pointers * if self.marked { 3 } else { 2 } - 1;
        ensure!(
            left == 0,
            "{name}: {left} uses of the pool array the rewrite does not cover"
        );
        Ok(out)
    }
}

fn descriptor(src: &str) -> Option<Captures<'_>> {
    pattern!(r"(?s)struct spvDescriptorSetBuffer0\s*\{(.*?)\};").captures(src)
}

// The host allocates one argument ID per pointer and one per element of
// unchanged arrays. Preserve ordering and raster-order-group annotations.
fn renumber(src: &str) -> Result<String> {
    let mut id = 0u64;
    let mut out = String::new();
    let mut pos = 0;
    for c in pattern!(r"(?m)^(\s*)(.+?)\s+(\w+)\s*\[\[id\((\d+)\)((?:\s*,\s*\w+\(\d+\))*)\]\];")
        .captures_iter(src)
    {
        let span = c.get(0).unwrap();
        out.push_str(&src[pos..span.start()]);
        write!(out, "{}{} {} [[id({id}){}]];", &c[1], &c[2], &c[3], &c[5])?;
        let count = match pattern!(r"^array<.+, (\d+)>$").captures(c[2].trim()) {
            Some(array) => array[1].parse()?,
            None => 1,
        };
        id = id.checked_add(count).context("Pool argument ID overflow")?;
        pos = span.end();
    }
    out.push_str(&src[pos..]);
    Ok(out)
}

fn pointers(src: &str, t: &Templates) -> Result<(Vec<Pool>, String)> {
    let mut pools: Vec<Pool> = Vec::new();
    let mut result = String::new();
    let mut pos = 0;
    for c in pattern!(r"(?m)^(\s*)array<(.+), (\d+)> (\w+) \[\[id\(").captures_iter(src) {
        let count = c[3].parse()?;
        if count < t.minimum {
            continue;
        }
        let name = &c[4];
        let el = &c[2];
        let from_pool = fallback(name);
        if !from_pool {
            let key = name.strip_suffix("Smplr").unwrap_or(name);
            if crate::ryu_resources::run("uniform", &json!({"name": key}))?.is_null() {
                continue;
            }
            ensure!(
                !image(name),
                "{name}: a table of images from a uniform buffer"
            );
        }
        // UBO tables have no bitmap. Writable non-buffer images use the
        // bitmap to track which aliased textures received GPU writes.
        let track = if image(name) {
            !el.contains("texture_buffer<")
                && (el.contains("access::write") || el.contains("access::read_write"))
        } else {
            el != "sampler"
        };
        let entry = Pool {
            name: name.into(),
            element: el.into(),
            count,
            marked: from_pool && track && !row_fetch(name),
        };
        if let Some(pool) = pools.iter_mut().find(|p| p.name == name) {
            *pool = entry;
        } else {
            pools.push(entry);
        }
        let span = c.get(0).unwrap();
        result.push_str(&src[pos..span.start()]);
        write!(result, "{}constant spvPool_{name}* {name} [[id(", &c[1])?;
        pos = span.end();
    }
    if !pools.is_empty() {
        result.push_str(&src[pos..]);
    }
    Ok((pools, result))
}

fn word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn words<'a>(text: &'a str, name: &'a str) -> impl Iterator<Item = usize> + 'a {
    text.match_indices(name).filter_map(move |(pos, _)| {
        (!text[..pos].ends_with(word) && !text[pos + name.len()..].starts_with(word)).then_some(pos)
    })
}

fn member_prefix(before: &str) -> usize {
    if let Some(prefix) = before.strip_suffix('.') {
        let start = prefix.trim_end_matches(|c| word(c) || c == '.').len();
        if start < prefix.len() {
            return start;
        }
    }
    before.len()
}

fn arguments(code: &str, range: Range<usize>, types: bool) -> Result<Vec<Range<usize>>> {
    let mut args = Vec::new();
    let mut stack = Vec::new();
    let mut first = range.start;
    for at in range.clone() {
        let byte = code.as_bytes()[at];
        match byte {
            b'(' => stack.push(b')'),
            b'[' => stack.push(b']'),
            b'{' => stack.push(b'}'),
            b'<' if types => stack.push(b'>'),
            b')' | b']' | b'}' | b'>' if byte != b'>' || types => {
                ensure!(
                    stack.pop() == Some(byte),
                    "pool callable: unbalanced argument"
                );
            }
            b',' if stack.is_empty() => {
                args.push(first..at);
                first = at + 1;
            }
            _ => {}
        }
    }
    ensure!(stack.is_empty(), "pool callable: unbalanced argument");
    if !code[first..range.end].trim().is_empty() {
        args.push(first..range.end);
    }
    Ok(args)
}

struct Function<'a> {
    name: &'a str,
    args: Vec<Range<usize>>,
    body: Range<usize>,
    params: Vec<Option<&'a str>>,
}

fn callable_end(code: &str, first: usize, open: u8, close: u8) -> Result<usize> {
    Ok(first
        + closing(&code[first..], open, close).context("pool callable: unbalanced delimiters")?)
}

fn source_pool(text: &str, name: &str, at: usize, definitions: &[Function<'_>]) -> bool {
    if text == name {
        return definitions
            .iter()
            .any(|f| f.body.contains(&at) && f.params.contains(&Some(name)));
    }
    text.strip_suffix(name)
        .is_some_and(|prefix| !prefix.is_empty() && member_prefix(prefix) == 0)
}

// Validate whole-pool forwarding before changing any use. Restrict aliases to
// a uniquely defined function with an exactly matching constant array reference.
// All spans use byte positions in a same-length copy with comments masked.
fn callables(src: &str, pools: &[Pool]) -> Result<String> {
    let code = pattern!(r#"(?s)//[^\n]*|/\*.*?\*/|"(?:\\.|[^"\\])*""#).replace_all(
        src,
        |c: &Captures<'_>| {
            c[0].bytes()
                .map(|b| if b == b'\n' { '\n' } else { ' ' })
                .collect::<String>()
        },
    );
    let mut definitions = Vec::new();
    let mut calls = Vec::new();
    for c in pattern!(r"\b(\w+)\s*\(").captures_iter(&code) {
        let name = c.get(1).unwrap().as_str();
        if matches!(
            name,
            "if" | "for" | "while" | "switch" | "sizeof" | "alignof"
        ) {
            continue;
        }
        let first = c.get(0).unwrap().end();
        let end = callable_end(&code, first, b'(', b')')?;
        let rest = code[end + 1..].trim_start();
        let definition = rest.starts_with('{');
        let args = arguments(&code, first..end, definition)?;
        if definition {
            let start = code.len() - rest.len() + 1;
            let end = callable_end(&code, start, b'{', b'}')?;
            definitions.push(Function {
                name,
                params: vec![None; args.len()],
                args,
                body: start..end,
            });
        } else {
            calls.push((name, args));
        }
    }
    let descriptor = descriptor(&code).context("pool callable: missing descriptor definition")?;
    let member = descriptor.get(0).unwrap();
    let mut allowed = Vec::new();
    let mut edits = Vec::new();
    for p in pools {
        let name = p.name.as_str();
        for function in &mut definitions {
            for (i, arg) in function.args.iter().enumerate() {
                let text = code[arg.clone()].trim();
                if words(text, name).next().is_none() {
                    continue;
                }
                let valid = pattern!(r"^constant\s+array<(.+),\s*(\d+)>\s*&\s*(\w+)$")
                    .captures(text)
                    .is_some_and(|c| {
                        &c[3] == name
                            && c[2].parse::<u64>() == Ok(p.count)
                            && c[1]
                                .split_whitespace()
                                .flat_map(str::chars)
                                .eq(p.element.split_whitespace().flat_map(str::chars))
                    });
                ensure!(valid, "{name}: unsupported callable pool parameter");
                ensure!(
                    arg.start >= member.end(),
                    "{name}: pool callable precedes its descriptor definition"
                );
                function.params[i] = Some(name);
                allowed.push(arg.clone());
                edits.push((arg.clone(), format!("constant spvPool_{name}* {name}")));
            }
        }
        for at in words(member.as_str(), name) {
            let pos = member.start() + at;
            allowed.push(pos..pos + name.len());
        }
    }

    for (callee, args) in calls {
        for (i, arg) in args.iter().enumerate() {
            let text = code[arg.clone()].trim();
            let Some(c) = pattern!(r"^(?:[\w.]+\.)?(\w+)$").captures(text) else {
                continue;
            };
            let name = &c[1];
            if !pools.iter().any(|p| p.name == name) {
                continue;
            }
            let mut targets = definitions.iter().filter(|f| f.name == callee);
            ensure!(
                targets
                    .next()
                    .is_some_and(|f| f.args.len() == args.len() && f.params[i] == Some(name))
                    && targets.next().is_none()
                    && source_pool(text, name, arg.start, &definitions),
                "{name}: unsupported callable pool forwarding"
            );
            allowed.push(arg.clone());
        }
    }

    for p in pools {
        let name = p.name.as_str();
        // Both the uses and the validated ranges are traversed in source
        // order, avoiding a scan of the entire prefix for every identifier.
        allowed.sort_unstable_by_key(|r| r.start);
        let (mut next, mut reach) = (0, 0);
        let count = allowed.len();
        for at in words(&code, name) {
            while next < count && allowed[next].start <= at {
                reach = reach.max(allowed[next].end);
                next += 1;
            }
            if at < reach {
                continue;
            }
            let start = member_prefix(&code[..at]);
            let end = at + name.len();
            let rest = code[end..].trim_start();
            ensure!(
                rest.starts_with('[') && source_pool(&code[start..end], name, start, &definitions),
                "{name}: unsupported callable pool use or alias"
            );
            ensure!(
                !code[..start].trim_end().ends_with('&'),
                "{name}: taking a pool element address is unsupported"
            );
            let first = code.len() - rest.len() + 1;
            let last = callable_end(&code, first, b'[', b']')?;
            let range = start..last + 1;
            reach = range.end;
            allowed.push(range.clone());
            edits.push((range, p.select(&src[start..end], &src[first..last])));
        }
    }
    edits.sort_unstable_by_key(|(range, _)| range.start);
    let mut out = String::with_capacity(src.len());
    let mut pos = 0;
    for (range, replacement) in edits {
        ensure!(
            range.start >= pos,
            "pool callable: overlapping uses are unsupported"
        );
        out.push_str(&src[pos..range.start]);
        out.push_str(&replacement);
        pos = range.end;
    }
    out.push_str(&src[pos..]);
    Ok(out)
}

// Visit inner reads before wrapping the surrounding call. Positions before
// each edit stay valid, and fences never acquire a coordinate adjustment.
fn buffer_calls(src: &mut String, pools: &[Pool]) -> Result<()> {
    let mut offsets = Vec::new();
    for c in pattern!(r"\(&([\w.]+)->e\[0\]\)\[").captures_iter(src) {
        let base = c.get(1).unwrap();
        let name = base.as_str().rsplit('.').next().unwrap();
        if let Some(p) = pools
            .iter()
            .find(|p| p.name == name && (p.buffer() || row_fetch(name)))
        {
            offsets.push((c.get(0).unwrap().range(), base.range(), p));
        }
    }
    for (access, base, pool) in offsets.into_iter().rev() {
        let end = access.end + index_end(&src[access.end..], &pool.name)?;
        if src[end..].starts_with(')') && src[..access.start].ends_with("spvImageFence(") {
            continue;
        }
        let (len, replacement) = operation(
            &src[end..],
            &src[base],
            &src[access.end..end - 1],
            row_fetch(&pool.name),
        )?;
        src.replace_range(access.start..end + len, &replacement);
    }
    Ok(())
}

fn arrays(src: &str, t: &Templates) -> Result<String> {
    let Some(body) = descriptor(src) else {
        return Ok(src.into());
    };
    let (mut pools, mut members) = pointers(&body[1], t)?;
    if pools.is_empty() {
        return Ok(src.into());
    }
    // Stop at the first array reference. A later parameter on the same
    // line may refer to an unrelated non-pool array.
    let callable = pattern!(r"array<[^;\n]+?>\s*&\s*(\w+)\b")
        .captures_iter(src)
        .any(|c| pools.iter().any(|p| p.name == c[1]));
    let rewritten;
    let (src, body) = if callable {
        rewritten = callables(src, &pools)?;
        let body =
            descriptor(&rewritten).context("pool callable: descriptor definition was lost")?;
        (pools, members) = pointers(&body[1], t)?;
        (rewritten.as_str(), body)
    } else {
        (src, body)
    };

    let buffers = pools.iter().any(Pool::buffer);
    let rows = pools.iter().any(|p| row_fetch(&p.name));
    let marked = rows || pools.iter().any(|p| p.marked);
    let start = body.get(0).unwrap().start();
    let range = body.get(1).unwrap().range();
    let mut out = String::with_capacity(src.len());
    out.push_str(&src[..start]);
    if marked {
        out.push_str(&t.mark);
    }
    if rows {
        out.push_str(&t.row);
    }
    if buffers {
        out.push_str(&t.buffer);
    }
    for p in &pools {
        p.declare(&mut out)?;
    }
    out.push_str(&src[start..range.start]);
    out.push_str(&renumber(&members)?);
    out.push_str(&src[range.end..]);
    if !callable {
        for p in &pools {
            out = p.rewrite_members(&out)?;
        }
    }
    if buffers || rows {
        buffer_calls(&mut out, &pools)?;
    }
    // A host-owned mark must not change depth ordering on an otherwise
    // side-effect-free fragment. Preserve an existing early annotation.
    if marked && out.contains("fragment") {
        let own = without_helpers(&out, t);
        if !discard(&own) && !writes(&own) {
            return Ok(pattern!(r"(?m)^fragment\s")
                .replace_all(&out, "[[early_fragment_tests]] fragment ")
                .into_owned());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn templates() -> Templates {
        Templates {
            mark: "// mark\n".into(),
            row: "// row\n".into(),
            buffer: "// buffer\n".into(),
            minimum: 33,
        }
    }

    #[test]
    fn array_ref_before_an_unrelated_array() -> Result<()> {
        let src = "struct spvDescriptorSetBuffer0\n{\n    array<texture2d<float>, 64> fp_t_cb0_40000000 [[id(7)]];\n};\n\
            void f(constant array<texture2d<float>, 64>& fp_t_cb0_40000000, constant array<float, 4>& weights)\n\
            { fp_t_cb0_40000000[a[0]].read(p); }\n\
            kernel void main0() { f(d.fp_t_cb0_40000000, z); }";
        let out = arrays(src, &templates())?;
        assert!(out.contains("f(constant spvPool_fp_t_cb0_40000000* fp_t_cb0_40000000, constant array<float, 4>& weights)"));
        assert!(
            out.contains("dm_pool_mark(fp_t_cb0_40000000, min(uint(a[0]), fp_t_cb0_40000000->n))")
        );
        let err = arrays(&src.replace("f(d.", "unknown(d."), &templates()).unwrap_err();
        assert_eq!(
            err.to_string(),
            "fp_t_cb0_40000000: unsupported callable pool forwarding"
        );
        Ok(())
    }

    #[test]
    fn nested_buffer_operands_keep_their_own_commas() -> Result<()> {
        let (size, result) = operation(".write(uint4(a,b,c,d), idx[x(y,z)]);", "p", "k", false)?;
        assert_eq!(size, ".write(uint4(a,b,c,d), idx[x(y,z)])".len());
        assert_eq!(result, "dm_buffer_write(p, k, uint4(a,b,c,d), idx[x(y,z)])");
        assert!(operation(".write(a,b,c)", "p", "k", false).is_err());
        assert!(operation(".read(x)", "p", "k", true).is_err());
        Ok(())
    }

    #[test]
    fn marks_alone_allow_early_fragment_tests() -> Result<()> {
        let head = "struct spvDescriptorSetBuffer0\n{\n    array<texture2d<float>, 33> fp_t_cb0_40000000 [[id(9)]];\n};\n";
        let src = format!("{head}fragment float4 f() {{ return d.fp_t_cb0_40000000[0].read(x); }}");
        let helpers = templates();
        let out = arrays(&src, &helpers)?;
        assert!(out.contains("[[early_fragment_tests]] fragment"));
        assert_eq!(early_variant(&out, &helpers), None);
        let late = arrays(
            &src.replace("return", "discard_fragment(); return"),
            &helpers,
        )?;
        assert_eq!(early_variant(&late, &helpers), Some("read_only"));
        assert_eq!(early_variant(&(late + "img.write(v, p);"), &helpers), None);
        let slots = src.replace("33>", "32>");
        assert_eq!(arrays(&slots, &helpers)?, slots);
        Ok(())
    }
}
