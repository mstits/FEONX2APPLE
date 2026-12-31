//! Shader artifact identities and cache policy. Storage stays on the existing
//! Store/Remote connection, which also owns transactions and cache recovery.
use anyhow::{Context, Result, bail, ensure};
use regex::bytes::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet, fmt::Write, panic::catch_unwind, path::Path, slice, sync::LazyLock,
};

const INPUTS: usize = 9;

// The byte stream is a persistent format. Feed each slice directly to the
// accelerated SHA-256 implementation, including any embedded NULs.
fn fingerprints(parts: [&[u8]; INPUTS]) -> [u8; 64] {
    let [
        record,
        row,
        conflicts,
        facts,
        tools,
        code,
        rule,
        profile,
        pairs,
    ] = parts;
    let mut shader = Sha256::new();
    for field in [
        b"record\0".as_slice(),
        record,
        b"\0map\0",
        row,
        conflicts,
        b"\0pc\0",
        facts,
        b"\0tools\0",
        tools,
        b"\0code\0",
        code,
        b"\0rule\0",
        rule,
        b"\0profile\0",
        profile,
        b"\0pairs\0",
        pairs,
    ] {
        shader.update(field);
    }
    let mut out = [0; 64];
    out[..32].copy_from_slice(&shader.finalize());
    out[32..].copy_from_slice(
        &Sha256::new()
            .chain_update(rule)
            .chain_update(pairs)
            .finalize(),
    );
    out
}

/// # Safety
/// Both input arrays contain INPUTS entries. Each pointer has its indicated
/// number of readable bytes until return. The output has 64 writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_shader_cache_key(
    pointers: *const [*const u8; INPUTS],
    lengths: *const [usize; INPUTS],
    out: *mut [u8; 64],
) -> bool {
    if pointers.is_null() || lengths.is_null() || out.is_null() {
        return false;
    }
    // SAFETY: the caller owns both complete arrays for this call.
    let (pointers, lengths) = unsafe { (&*pointers, &*lengths) };
    let mut fields: [&[u8]; INPUTS] = [&[]; INPUTS];
    for (i, field) in fields.iter_mut().enumerate() {
        let n = lengths[i];
        if pointers[i].is_null() || n > isize::MAX as usize {
            return false;
        }
        // SAFETY: the worker keeps every byte string alive until return.
        *field = unsafe { slice::from_raw_parts(pointers[i], n) };
    }
    let Ok(bytes) = catch_unwind(|| fingerprints(fields)) else {
        return false;
    };
    // SAFETY: the caller reserved a 64-byte buffer.
    unsafe { out.write(bytes) };
    true
}

/// Match only the first chain string in cached reflection. Old entries may
/// use different JSON formatting, which must survive the update verbatim.
///
/// # Safety
/// Data must point to len readable bytes until return. Span must point to
/// two writable size_t values. A false result leaves the original intact.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_shader_cache_chain(
    data: *const u8,
    len: usize,
    span: *mut [usize; 2],
) -> bool {
    if data.is_null() || len > isize::MAX as usize || span.is_null() {
        return false;
    }
    // SAFETY: the worker owns the reflection for the duration of this call.
    let data = unsafe { slice::from_raw_parts(data, len) };
    let Ok(Some(bounds)) = catch_unwind(|| chain_span(data)) else {
        return false;
    };
    // SAFETY: the worker provides a pair of size_t values.
    unsafe { span.write(bounds) };
    true
}

fn chain_span(data: &[u8]) -> Option<[usize; 2]> {
    static CHAIN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#""chain"(?-u:\s*:\s*"([^"]*)")"#).unwrap());
    let value = CHAIN.captures(data)?.get(1)?;
    Some([value.start(), value.end()])
}

fn text<'a>(fields: &'a Value, name: &str) -> Result<&'a str> {
    fields[name]
        .as_str()
        .with_context(|| format!("Missing cache field {name}"))
}

fn pair(fields: &Value) -> Result<Value> {
    let mut hash = Sha256::new()
        .chain_update(text(fields, "digest")?)
        .chain_update([0]);
    for (index, pixel) in fields["pixels"]
        .as_array()
        .context("Missing paired shaders")?
        .iter()
        .enumerate()
    {
        if index != 0 {
            hash.update(b",");
        }
        hash.update(pixel.as_str().context("Invalid paired shader digest")?);
    }
    let mut digest = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(digest, "{byte:02x}")?;
    }
    Ok(Value::String(digest))
}

fn outputs(fields: &Value) -> Result<Value> {
    let key = text(fields, "key")?;
    let label = text(fields, "label")?;
    ensure!(
        matches!(label, "mac" | "ios"),
        "Invalid shader cache target"
    );
    let mac = label == "mac";
    let compile = fields["compile"]
        .as_bool()
        .context("Missing cache target")?;
    let directory = Path::new(text(fields, "directory")?);
    let prefix = text(fields, "prefix")?;
    // Strip only the exact prefix. Never turn unknown cache entries into paths.
    let entries: Option<HashSet<_>> = fields["entries"].as_array().map(|list| {
        list.iter()
            .filter_map(|name| name.as_str()?.strip_prefix(prefix))
            .collect()
    });
    let exists = |name: &str| match &entries {
        Some(set) => set.contains(name),
        None => directory.join(name).exists(),
    };

    let mut files = vec![format!("{key}_b.json")];
    // Mac analysis still needs the source during an iOS-only compile.
    if mac || fields["rt"] == true {
        files.push(format!("{key}_b.metal"));
    }
    if compile {
        files.push(format!("{key}_b.metallib"));
    }
    if !files.iter().all(|name| exists(name)) {
        return Ok(Value::Null);
    }
    if entries.as_ref().is_some_and(|set| set.len() == files.len()) {
        return Ok(json!(files));
    }
    // Side outputs are optional. Keep the original transfer order so a
    // concurrent prune leaves exactly the same partial restore on disk.
    for suffix in [
        "_bg0", "_bg1", "_bg2", "_bg3", "_bg4", "_bgv", "_bl0", "_bl1", "_bl3",
    ] {
        for (ext, enabled) in [(".metallib", compile), (".json", true), (".metal", mac)] {
            if enabled {
                let name = format!("{key}{suffix}{ext}");
                if exists(&name) {
                    files.push(name);
                }
            }
        }
    }
    Ok(json!(files))
}

fn miss(fields: &Value) -> Result<Value> {
    let previous = &fields["old"];
    ensure!(
        previous.is_null() || previous.is_object(),
        "Invalid shader cache metadata"
    );
    let reason = if previous.is_null() || previous.as_object().is_some_and(|o| o.is_empty()) {
        "new key"
    } else if previous["code_fp"] != fields["code"] {
        "code fingerprint changed: all rebuilt"
    } else if previous["rule_fp"] != fields["rule"] {
        "rule changed"
    } else {
        "new key"
    };
    Ok(json!(reason))
}

pub(crate) fn run(action: &str, fields: &Value) -> Result<Value> {
    match action {
        // Transfer the stable layout once. Python's existing JSON encoder
        // preserves key order, Unicode and number spelling in the database.
        "layout" => Ok(json!([
            "index/{}.json",
            "shader/{}",
            ["digest", "rule_fp", "code_fp"],
            [
                "fetch",
                "vin",
                "pull",
                "bias_depth",
                "alpha",
                "logic",
                "entry_u_side",
                "chain_metal_cut",
                "per_vertex",
                "per_vertex_lib",
                "pvm"
            ]
        ])),
        "outputs" => outputs(fields),
        "miss" => miss(fields),
        "pair" => pair(fields),
        _ => bail!("Unknown shader cache action {action}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_whole_cache_entries() -> Result<()> {
        let mut fields = json!({
            "key":"k", "label":"mac", "compile":false, "directory":"", "prefix":"m/",
            "entries":["m/k_b.json","m/k_b.metal","m/k_bg1.json","m/k_b.metallib","m/k_bx.metal"]
        });
        assert_eq!(
            outputs(&fields)?,
            json!(["k_b.json", "k_b.metal", "k_bg1.json"])
        );
        fields["entries"][1] = json!("other/k_b.metal");
        assert_eq!(outputs(&fields)?, Value::Null);
        fields["label"] = json!("ios");
        assert_eq!(outputs(&fields)?, json!(["k_b.json", "k_bg1.json"]));
        fields["rt"] = json!(true);
        assert_eq!(outputs(&fields)?, Value::Null);
        Ok(())
    }

    #[test]
    fn chain_preserves_other_fields() {
        let data = b"\xff\"chain\" \t: \"old\xff\", \"chain\":\"keep\"";
        let [start, end] = chain_span(data).unwrap();
        assert_eq!(&data[start..end], b"old\xff");
        assert_eq!(chain_span(br#"{"chain":false}"#), None);
    }

    #[test]
    fn code_change_takes_precedence() -> Result<()> {
        assert_eq!(
            miss(&json!({"old":{"code_fp":"c","rule_fp":"r"},"code":"x","rule":"y"}))?,
            "code fingerprint changed: all rebuilt"
        );
        assert_eq!(miss(&json!({"old":{},"code":"x","rule":"y"}))?, "new key");
        Ok(())
    }
}
