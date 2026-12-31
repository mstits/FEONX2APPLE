//! Translation answer tables. The per-shader cache hashes the exact UTF-8
//! bytes of a sorted, compact row, including the final newline.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, value::RawValue};
use std::{
    collections::{BTreeMap, HashMap},
    fmt::Write,
    fs, io,
};

type Fields<'a> = BTreeMap<String, &'a RawValue>;
type Table<'a> = Vec<(&'a str, &'a RawValue)>;

// Keep the first insertion position and last value of repeated keys. Verify
// even overwritten rows. Python text mode accepts LF, CRLF and bare CR.
fn parse(source: &str) -> Result<Table<'_>> {
    let mut rows = Vec::new();
    let mut positions = HashMap::new();
    for line in source.split(['\r', '\n']) {
        if line.starts_with('#')
            || line
                .chars()
                .all(|c| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
        {
            continue;
        }
        let (key, data) = line
            .split_once('\t')
            .context("not enough values to unpack (expected 2, got 1)")?;
        let facts = serde_json::from_str::<&RawValue>(data)
            .with_context(|| format!("Invalid shader facts for {key}"))?;
        let slot = *positions.entry(key).or_insert(rows.len());
        if slot == rows.len() {
            rows.push((key, facts));
        } else {
            rows[slot] = (key, facts);
        }
    }
    Ok(rows)
}

// Transport one validated JSON document so nested insertion order, large
// integers and signed zero all survive the generic Value-based bridge.
fn document(rows: &Table<'_>) -> Result<String> {
    let mut out = String::from("{");
    for (i, (key, facts)) in rows.iter().enumerate() {
        if i != 0 {
            out.push(',');
        }
        out.push_str(&serde_json::to_string(key)?);
        out.push(':');
        out.push_str(facts.get());
    }
    out.push('}');
    Ok(out)
}

// The caller supplies unsorted JSON. Keep its numeric spellings verbatim,
// including the exponent sign and padding used by Python's float repr.
fn canonical(out: &mut String, value: &RawValue, depth: usize) -> Result<()> {
    ensure!(depth < 128, "Shader facts nested too deeply");
    let raw = value.get();
    match raw.as_bytes()[0] {
        b'{' => {
            out.push('{');
            for (i, (key, item)) in serde_json::from_str::<Fields>(raw)?.into_iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(&key)?);
                out.push(':');
                canonical(out, item, depth + 1)?;
            }
            out.push('}');
        }
        b'[' => {
            out.push('[');
            for (i, item) in serde_json::from_str::<Vec<&RawValue>>(raw)?
                .into_iter()
                .enumerate()
            {
                if i != 0 {
                    out.push(',');
                }
                canonical(out, item, depth + 1)?;
            }
            out.push(']');
        }
        b'"' => out.push_str(&serde_json::to_string(&serde_json::from_str::<String>(
            raw,
        )?)?),
        _ => out.push_str(raw),
    }
    Ok(())
}

fn row(key: &str, data: &str) -> Result<String> {
    let mut out = String::with_capacity(key.len() + data.len() + 2);
    out.push_str(key);
    out.push('\t');
    canonical(&mut out, serde_json::from_str(data)?, 0)?;
    out.push('\n');
    Ok(out)
}

fn truth(value: &RawValue) -> bool {
    let raw = value.get();
    match raw.as_bytes()[0] {
        b'n' | b'f' => false,
        b't' => true,
        b'"' => raw != "\"\"",
        b'[' | b'{' => !raw[1..raw.len() - 1].trim().is_empty(),
        _ => raw.parse::<f64>().is_ok_and(|n| n != 0.0),
    }
}

fn summary(rows: &Table<'_>) -> Result<String> {
    const NAMES: [&str; 6] = ["tex", "img", "attr", "fout", "local", "shared"];
    let mut counts = [0usize; NAMES.len()];
    for (_, facts) in rows {
        let fields = serde_json::from_str::<Fields>(facts.get())?;
        for (name, count) in NAMES.into_iter().zip(&mut counts) {
            if fields.get(name).is_some_and(|v| truth(v)) {
                *count += 1;
            }
        }
    }
    let mut out = format!("{} keys: ", rows.len());
    for (i, (name, count)) in NAMES.into_iter().zip(counts).enumerate() {
        if i != 0 {
            out.push_str(", ");
        }
        write!(out, "{name} {count}")?;
    }
    Ok(out)
}

pub(crate) fn run(action: &str, fields: &Value) -> Result<Value> {
    let field = |name: &str| {
        fields[name]
            .as_str()
            .with_context(|| format!("Missing facts {name}"))
    };
    Ok(Value::String(match action {
        "row" => row(field("key")?, field("data")?)?,
        "load" | "summary" => {
            let source = match fs::read_to_string(field("path")?) {
                Ok(s) => s,
                Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
                Err(e) => return Err(e.into()),
            };
            let rows = parse(&source)?;
            if action == "load" {
                document(&rows)?
            } else {
                summary(&rows)?
            }
        }
        _ => bail!("Unknown shader facts action {action}"),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_newlines_and_replacements() -> Result<()> {
        let rows =
            parse("# hi\r\nz\t{}\ra\t{\"local\":[ ],\"img\":true}\nz\t{\"tex\":{},\"shared\":1}")?;
        assert_eq!(
            document(&rows)?,
            r#"{"z":{"tex":{},"shared":1},"a":{"local":[ ],"img":true}}"#
        );
        assert_eq!(
            summary(&rows)?,
            "2 keys: tex 0, img 1, attr 0, fout 0, local 0, shared 1"
        );
        assert!(parse("x\tinvalid\nx\t{}").is_err());
        assert!(parse("broken").is_err());
        Ok(())
    }

    #[test]
    fn exact_bytes() -> Result<()> {
        assert_eq!(
            row(
                "p",
                r#"{"z": [{"\u03b2": -0.0, "a": 1e-07}], "a": 18446744073709551617}"#
            )?,
            "p\t{\"a\":18446744073709551617,\"z\":[{\"a\":1e-07,\"β\":-0.0}]}\n"
        );
        Ok(())
    }
}
