//! Strict reader for the shader ABI shared by the native host and compiler.
//! Return rows in declaration order because shader workers also iterate the
//! definitions while constructing requests and fingerprints.
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::{collections::HashSet, ffi::OsStr, fs, os::unix::ffi::OsStrExt, sync::LazyLock};

// Match the worker's splitlines() including legacy separators and CRLF.
static BREAK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\r\n|[\n\r\x0b\x0c\x1c-\x1e\x85\u{2028}\u{2029}]").unwrap());
static DEFINITION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"\A#define DMSH_([A-Z][A-Z0-9_]*)[ \t]+",
        r#"(0x[0-9A-Fa-f]+|[1-9][0-9]*|0|"[^"\\]*")"#,
        r"(?:[ \t]+//.*)?\z"
    ))
    .unwrap()
});

fn literal(token: &str) -> Value {
    if token.starts_with('"') {
        return Value::String(token[1..token.len() - 1].to_owned());
    }
    let integer = match token.strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16),
        None => token.parse::<u64>(),
    };
    match integer {
        Ok(n) => n.into(),
        // The grammar allows unbounded integers. Use a tagged, validated
        // spelling outside the JSON integer range to retain Python precision.
        Err(_) => json!({"integer":token}),
    }
}

fn parse(text: &str, path: &str) -> Result<Value> {
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    for (index, line) in BREAK.split(text).enumerate() {
        let line = line.trim_matches(|c: char| c.is_whitespace() || c == '\x1f');
        if line.is_empty() || line.starts_with("//") || line == "#pragma once" {
            continue;
        }
        let n = index + 1;
        let m = DEFINITION
            .captures(line)
            .with_context(|| format!("{path}:{n}: not a line dmsh_abi.py can read: {line}"))?;
        let name = m.get(1).unwrap().as_str();
        ensure!(
            seen.insert(name),
            "{path}:{n}: DMSH_{name} is defined twice"
        );
        rows.push(Value::Array(vec![name.into(), literal(&m[2])]));
    }
    ensure!(!rows.is_empty(), "{path}: no definitions");
    Ok(Value::Array(rows))
}

fn load(file: &[u8], label: &str) -> Result<Value> {
    ensure!(!file.contains(&0), "embedded null byte");
    let bytes = match fs::read(OsStr::from_bytes(file)) {
        Ok(data) => data,
        Err(error) => return Ok(json!({"errno":error.raw_os_error().unwrap_or(libc::EIO)})),
    };
    match std::str::from_utf8(&bytes) {
        Ok(text) => parse(text, label),
        // Let the bridge recreate the interpreter's precise UnicodeDecodeError.
        Err(_) => Ok(json!({"invalid_utf8":bytes})),
    }
}

pub(crate) fn run(action: &str, req: &Value) -> Result<Value> {
    let label = req["label"].as_str().context("Missing ABI header name")?;
    match action {
        "parse" => parse(
            req["text"].as_str().context("Missing ABI header text")?,
            label,
        ),
        "load" => load(
            &serde_json::from_value::<Vec<u8>>(req["file"].clone())?,
            label,
        ),
        _ => bail!("Unknown ABI action {action}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordered_integer_and_string_constants() -> Result<()> {
        let text = concat!(
            "// ABI\n#pragma once\r\n",
            "#define DMSH_Z 0xFFFFFFFFFFFFFFFF // first\r",
            "#define DMSH_A2 \"λ // a\"\n",
            "#define DMSH_EMPTY \"\"\n",
            "#define DMSH_BIG 18446744073709551616\n",
        );
        assert_eq!(
            parse(text, "source")?,
            json!([
                ["Z", u64::MAX], ["A2","λ // a"], ["EMPTY",""],
                ["BIG",{"integer":"18446744073709551616"}]
            ])
        );
        Ok(())
    }

    #[test]
    fn reject_bad_lines_before_loading_any_values() {
        for token in ["-1", "01", "0X42", "1u", "(1 + 2)", "\"x\\n\"", "0//suffix"] {
            let text = format!("// header\r\n#define DMSH_N 1\u{2028}  #define DMSH_V {token}  \n");
            assert_eq!(
                parse(&text, "abi.h").unwrap_err().to_string(),
                format!("abi.h:3: not a line dmsh_abi.py can read: #define DMSH_V {token}")
            );
        }
        let error = parse("#define DMSH_N 0\n#define DMSH_N 1", "abi.h").unwrap_err();
        assert_eq!(error.to_string(), "abi.h:2: DMSH_N is defined twice");
        assert_eq!(
            parse("// nothing", "abi.h").unwrap_err().to_string(),
            "abi.h: no definitions"
        );
    }
}
