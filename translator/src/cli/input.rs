// SPDX-License-Identifier: MIT
//! Input contract for the offline translator. Adapted from nxnative
//! dmsh_xlate/Program.cs (Copyright (c) 2026 nxnative contributors).

use anyhow::{Error, Result, anyhow, bail, ensure};
use serde_json::Value;
use std::{
    fs, io,
    path::{self, Path},
};

/// Keep type failures identifiable in the batch log, including the distinction
/// between absent optional properties and explicit nulls inside arrays.
pub(crate) fn conversion_error(value: &Value, expected: &str) -> Error {
    let kind = match value {
        Value::Null => {
            return anyhow!(
                "NullReferenceException: Object reference not set to an instance of an object."
            );
        }
        Value::Array(_) | Value::Object(_) => {
            return anyhow!("InvalidOperationException: The node must be of type 'JsonValue'.");
        }
        Value::Bool(true) => "True",
        Value::Bool(false) => "False",
        Value::String(_) => "String",
        Value::Number(_) => "Number",
    };
    anyhow!(
        "InvalidOperationException: An element of type '{kind}' cannot be converted to a 'System.{expected}'."
    )
}

pub(super) fn string(value: &Value) -> Result<&str> {
    value
        .as_str()
        .ok_or_else(|| conversion_error(value, "String"))
}

pub(crate) fn integer(value: &Value) -> Result<i32> {
    value
        .as_i64()
        .and_then(|n| i32::try_from(n).ok())
        .ok_or_else(|| conversion_error(value, "Int32"))
}

pub(super) fn validate(job: &Value) -> Result<()> {
    for field in ["debug", "reduced", "softfloat64"] {
        let value = &job[field];
        if !value.is_null() && !value.is_boolean() {
            return Err(conversion_error(value, "Boolean"));
        }
    }
    for field in ["stage", "arch"] {
        if !job[field].is_null() {
            string(&job[field])?;
        }
    }
    // Global memory lowering always consults stage_memory. The Ampere
    // layout and spilled input dimensions are validated only on use.
    if let Some(values) = job["stage_memory"].as_array() {
        for value in values {
            integer(value)?;
        }
    }
    Ok(())
}

pub(super) fn file_stem(stem: &str) -> Result<()> {
    ensure!(
        !stem.is_empty() && !stem.contains(['/', '\0']),
        "Invalid shader output name"
    );
    Ok(())
}

pub(super) fn read_code(job: &Value) -> Result<Vec<u8>> {
    let path = Path::new(string(&job["code"])?);
    match fs::read(path) {
        Ok(code) => Ok(code),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let absolute = path::absolute(path)?;
            let name = absolute.display();
            if absolute.parent().is_some_and(Path::is_dir) {
                bail!("FileNotFoundException: Could not find file '{name}'.");
            }
            bail!("DirectoryNotFoundException: Could not find a part of the path '{name}'.");
        }
        Err(error) => Err(error.into()),
    }
}

fn digit(c: u8) -> Result<u8> {
    match c {
        b'0'..=b'9' => Ok(c - b'0'),
        b'a'..=b'f' => Ok(c - b'a' + 10),
        b'A'..=b'F' => Ok(c - b'A' + 10),
        _ => bail!(
            "FormatException: The input is not a valid hex string as it contains a non-hex character."
        ),
    }
}

/// The C1 segment is a byte image. In particular, indirect jump tables
/// retain little-endian word order, leading zeros and any trailing bytes.
pub(crate) fn constants(job: &Value) -> Result<Vec<u8>> {
    if job["c1"].is_null() {
        return Ok(Vec::new());
    }
    let text = string(&job["c1"])?;
    let len = if text.is_ascii() {
        text.len()
    } else {
        text.encode_utf16().count()
    };
    ensure!(
        len.is_multiple_of(2),
        "FormatException: The input is not a valid hex string as its length is not a multiple of 2."
    );
    text.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&[hi, lo]| Ok(digit(hi)? << 4 | digit(lo)?))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fmt::Write;

    #[test]
    fn c1_roundtrips_byte_order_and_reports_invalid_text() {
        let mut text = String::new();
        let mut bytes = Vec::new();
        assert_eq!(constants(&json!({})).unwrap(), bytes);
        assert_eq!(constants(&json!({"c1":""})).unwrap(), bytes);
        for k in 0..=255u8 {
            let n = k.wrapping_mul(67);
            if k.is_multiple_of(2) {
                write!(text, "{n:02x}").unwrap();
            } else {
                write!(text, "{n:02X}").unwrap();
            }
            bytes.push(n);
            assert_eq!(constants(&json!({"c1":text})).unwrap(), bytes);
            for invalid in ["x", "0x", "g0", "  ", "xx", "🦀"] {
                let error = constants(&json!({"c1":format!("{text}{invalid}")}))
                    .unwrap_err()
                    .to_string();
                assert!(error.starts_with("FormatException:"));
                assert_eq!(error.contains("multiple of 2"), invalid == "x");
            }
        }
    }

    #[test]
    fn optional_fields_preserve_typed_job_contract() {
        assert!(validate(&json!({})).is_ok());
        assert!(validate(&json!({"stage_input_words":false, "nvn2_cs":[null]})).is_ok());
        assert!(read_code(&json!({"code":false})).is_err());
        for i in 0..256 {
            let mut job = json!({
                "arch": "sm86", "stage":"cs", "debug": i % 2 == 0,
                "reduced": i % 3 == 0, "softfloat64": i % 5 == 0,
                "stage_memory":[i, i16::MIN, i32::MAX], "stage_input_words":i,
                "nvn2_cs":[0, i, -i, 8192]
            });
            assert!(validate(&job).is_ok());
            let field = [
                "debug",
                "reduced",
                "softfloat64",
                "arch",
                "stage",
                "stage_memory",
            ][i as usize % 6];
            job[field] = match field {
                "stage_memory" => json!([i, i64::from(i) + i64::from(i32::MAX) + 1]),
                _ => json!(i),
            };
            assert!(
                validate(&job)
                    .unwrap_err()
                    .to_string()
                    .starts_with("InvalidOperationException:")
            );
        }
        for valid in ["a", "p-1", "sm86__γ.0", "ABC123"] {
            assert!(file_stem(valid).is_ok());
        }
        for invalid in ["", "../job", "/root", "a/b", "\0"] {
            assert!(file_stem(invalid).is_err());
        }
    }
}
