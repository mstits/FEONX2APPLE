//! Lift the translator's adjacent low/high RG32Uint updates to a single
//! native Metal operation. Mixed-width accesses cannot share the ulong view.
use anyhow::{Context, Result, bail, ensure};
use regex::{Captures, Regex};
use serde_json::Value;
use std::{fmt::Write, sync::LazyLock};

static EMULATED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\bspvImage2DAtomicCoord\b|device\s+atomic_u?int\s*\*\s*\w+_atomic\b").unwrap()
});
static DECLARATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\btexture(?:2d|2d_array|3d)<(uint), access::read_write>(?:,\s*\d+>)?\s+(\w+_rg32ui)\b",
    )
    .unwrap()
});
static UPDATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^([ \t]*)(?:uint _\d+ = )?",
        r"([\w.]*?\b(\w+_rg32ui)(?:\[[^\]]+\])?)",
        r"\.atomic_fetch_(max|min)\((.*)\)(?:\.x)?;[ \t]*$"
    ))
    .unwrap()
});

// The final operand is the data word. Coordinates and array indices may
// themselves include function calls with more than one argument.
fn arguments(text: &str) -> Vec<&str> {
    let mut items = Vec::new();
    let (mut start, mut depth) = (0, 0isize);
    for (i, byte) in text.bytes().enumerate() {
        match byte {
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth -= 1,
            b',' if depth == 0 => {
                items.push(text[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    items.push(text[start..].trim());
    items
}

fn member_uses<'a>(source: &'a str, name: &'a str) -> impl Iterator<Item = (usize, &'a str)> {
    fn word(c: char) -> bool {
        c.is_alphanumeric() || c == '_'
    }
    source.match_indices(name).filter_map(move |(pos, _)| {
        let tail = &source[pos + name.len()..];
        if source[..pos].ends_with(word) || tail.starts_with(word) {
            return None;
        }
        if let Some(index) = tail.strip_prefix('[')
            && let Some((expr, member)) = index.split_once(']')
            && !expr.is_empty()
        {
            return Some((pos, member));
        }
        Some((pos, tail))
    })
}

fn check_uses(source: &str, name: &str) -> Result<()> {
    const ALLOWED: [&str; 6] = [
        ".atomic_max(",
        ".atomic_min(",
        ".get_width()",
        ".get_height()",
        ".get_depth()",
        ".get_array_size()",
    ];
    // One permitted member consumes its entire array index expression.
    // Only the declaration may remain after excluding those expressions.
    let (mut uses, mut consumed) = (0isize, 0);
    for (at, tail) in member_uses(source, name) {
        if at < consumed {
            continue;
        }
        if ALLOWED.iter().any(|prefix| tail.starts_with(prefix)) {
            consumed = source.len() - tail.len();
        } else {
            uses += 1;
        }
    }
    ensure!(
        uses == 1,
        "{name}: {} accesses of a 64-bit atomic image besides its atomics and size queries",
        uses - 1
    );
    Ok(())
}

fn update<'a>(line: &'a str, name: &str) -> Option<Captures<'a>> {
    if !line.contains(".atomic_fetch_") {
        return None;
    }
    UPDATE
        .captures(line)
        .filter(|captures| &captures[3] == name)
}

fn combine(source: &str, name: &str) -> Result<String> {
    let mut out = String::with_capacity(source.len());
    let mut lines = source.split('\n').enumerate();
    while let Some((index, line)) = lines.next() {
        if index != 0 {
            out.push('\n');
        }
        let Some(low) = update(line, name) else {
            out.push_str(line);
            continue;
        };
        let high = lines.next()
            .and_then(|(_, next)| update(next, name))
            .filter(|other| other[2] == low[2] && other[4] == low[4])
            .with_context(|| format!("{name}: a 32-bit atomic on a 64-bit image that is not the translator's low / high pair"))?;
        let x = arguments(&low[5]);
        let y = arguments(&high[5]);
        ensure!(
            x.len() >= 2 && x.len() == y.len() && x[..x.len() - 1] == y[..y.len() - 1],
            "{name}: the two halves of a 64-bit atomic name different texels"
        );
        let last = x.len() - 1;
        write!(
            out,
            "{}{}.atomic_{}({}, ulong4(as_type<ulong>(uint2({}, {}))));",
            &low[1],
            &low[2],
            &low[4],
            x[..last].join(", "),
            x[last],
            y[last]
        )?;
    }
    check_uses(&out, name)?;
    let ty = DECLARATION
        .captures_iter(&out)
        .find(|cap| &cap[2] == name)
        .context("Missing RG32Uint image declaration")?
        .get(1)
        .unwrap()
        .range();
    out.replace_range(ty, "ulong");
    Ok(out)
}

fn transform(source: &str, check: bool) -> Result<String> {
    if check && source.contains("tomic") && EMULATED.is_match(source) {
        bail!(
            "image atomics emulated through a raw pointer; they must be native texture atomics (MSL 3.1)"
        );
    }
    let mut out = source.to_owned();
    if source.contains("_rg32ui") && source.contains(".atomic_") {
        for declaration in DECLARATION.captures_iter(source) {
            let name = &declaration[2];
            if member_uses(&out, name).any(|(_, tail)| tail.starts_with(".atomic_")) {
                out = combine(&out, name)?;
            }
        }
    }
    Ok(out)
}

pub(crate) fn run(action: &str, req: &Value) -> Result<Value> {
    let source = req["source"].as_str().context("Missing Metal source")?;
    match action {
        "check_msl" | "wide_atomics" => {
            Ok(Value::String(transform(source, action == "check_msl")?))
        }
        "_split_args" => Ok(serde_json::to_value(arguments(source))?),
        _ => bail!("Unknown image atomic action {action}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paired_words_keep_order_and_texel() -> Result<()> {
        let src = "texture2d<uint, access::read_write> t_rg32ui;\n uint _1 = d.t_rg32ui.atomic_fetch_max(uint2(x, y), low).x;\n d.t_rg32ui.atomic_fetch_max(uint2(x, y), hi[z[1]]);\n";
        let expected = "texture2d<ulong, access::read_write> t_rg32ui;\n d.t_rg32ui.atomic_max(uint2(x, y), ulong4(as_type<ulong>(uint2(low, hi[z[1]]))));\n";
        assert_eq!(transform(src, true)?, expected);
        assert_eq!(transform(expected, true)?, expected);
        assert!(transform(&src.replacen("max", "min", 1), true).is_err());
        assert!(transform(&src.replacen("x, y", "x, z", 1), true).is_err());
        assert!(transform(&format!("{src}d.t_rg32ui.read(i);"), true).is_err());
        Ok(())
    }

    #[test]
    fn raw_image_atomic_emulation_is_rejected() -> Result<()> {
        for src in [
            "device atomic_int* p_atomic;",
            "spvImage2DAtomicCoord(p, tex)",
        ] {
            assert!(transform(src, true).is_err());
            assert_eq!(transform(src, false)?, src);
        }
        Ok(())
    }
}
