// SPDX-License-Identifier: MIT
//! Resource sidecar encoding for dmsh_xlate, adapted from nxnative
//! Program.cs (Copyright (c) 2026 nxnative contributors).
//!
//! Keep the wire format stable for bytewise cache comparisons. JSON maps
//! have sorted keys in serde_json, but records here have a schema order.

use serde_json::Value;
use std::fmt::{self, Write};

fn fields(name: &str) -> &'static [&'static str] {
    match name {
        "" => &[
            "key",
            "stage",
            "notes",
            "cbufs",
            "sbufs",
            "textures",
            "images",
            "geometry_stride",
            "uses_frag_coord",
            "frag_out_map",
            "rt",
            "fetch1d",
            "first_store",
            "rt_shards",
        ],
        "cbufs" => &["binding", "slot", "fixed"],
        "sbufs" => &["binding", "slot", "cb_slot", "cb_offset", "flags"],
        "textures" | "images" => &[
            "binding",
            "type",
            "format",
            "cbuf_slot",
            "handle",
            "array",
            "separate",
            "flags",
            "tbx",
            "row_bias",
            "c2_slots",
        ],
        "rt" => &[
            "version",
            "scene_binding",
            "parameters_binding",
            "errors_binding",
            "instance_sbt_binding",
            "parameter_words",
            "image_class_base",
            "membership_base",
            "rodata_base",
            "rodata_targets",
            "local_bytes",
            "local_bias",
            "native_stack_bytes",
            "vft_dispatch",
            "core_offset",
            "descriptor_offset",
            "entries",
            "as_slots_by_module",
        ],
        "entries" => &["address", "id", "owner", "kind", "frame"],
        "first_store" => &["reg", "word", "value"],
        "rt_shards" => &["name", "file", "funcs"],
        _ => &[],
    }
}

fn string(out: &mut String, s: &str) -> fmt::Result {
    out.push('"');
    // System.Text.Json's default encoder escapes non-ASCII as UTF-16
    // code units and a small set of HTML-sensitive ASCII characters.
    for c in s.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\\' => out.push_str("\\\\"),
            ' '..='~' if !matches!(c, '"' | '&' | '\'' | '+' | '<' | '>' | '`') => out.push(c),
            _ => {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    write!(out, "\\u{unit:04X}")?;
                }
            }
        }
    }
    out.push('"');
    Ok(())
}

fn indent(out: &mut String, depth: usize) {
    out.push('\n');
    for _ in 0..depth {
        out.push_str("  ");
    }
}

fn item(out: &mut String, name: &str, value: &Value, depth: usize) -> fmt::Result {
    match value {
        Value::Object(map) => {
            out.push('{');
            let schema = fields(name);
            let mut written = 0;
            let mut field = |key: &str, child: &Value| -> fmt::Result {
                if written > 0 {
                    out.push(',');
                }
                indent(out, depth + 1);
                string(out, key)?;
                out.push_str(": ");
                item(out, key, child, depth + 1)?;
                written += 1;
                Ok(())
            };
            for &key in schema {
                if let Some(child) = map.get(key) {
                    field(key, child)?;
                }
            }
            if name == "as_slots_by_module" {
                // Module addresses are emitted in ascending numeric order.
                let mut entries: Vec<_> = map.iter().collect();
                entries.sort_by_key(|(address, _)| address.parse::<u64>().ok());
                for (key, child) in entries {
                    field(key, child)?;
                }
            } else {
                // Preserve any additional fields in a caller's RT entry.
                for (key, child) in map {
                    if !schema.contains(&key.as_str()) {
                        field(key, child)?;
                    }
                }
            }
            if !map.is_empty() {
                indent(out, depth);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (index, entry) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                indent(out, depth + 1);
                item(out, name, entry, depth + 1)?;
            }
            if !items.is_empty() {
                indent(out, depth);
            }
            out.push(']');
        }
        Value::String(text) => string(out, text)?,
        _ => write!(out, "{value}")?,
    }
    Ok(())
}

pub(super) fn encode(value: &Value) -> String {
    let mut out = String::with_capacity(1024);
    item(&mut out, "", value, 0).expect("writing to String is infallible");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn metadata_preserves_order_escaping_and_unknown_fields() {
        let mut encoded = String::new();
        string(&mut encoded, "\"&'+<>`ö🦀\n\t\u{8}").unwrap();
        assert_eq!(
            encoded,
            r#""\u0022\u0026\u0027\u002B\u003C\u003E\u0060\u00F6\uD83E\uDD80\n\t\b""#
        );
        for i in 0..256 {
            let value = json!({
                "stage":"cs","key":format!("key{}",char::from(i as u8)),
                "cbufs":[{"fixed":i*4,"slot":3,"binding":1}],
                "notes":[],"rt":{"entries":[{"owner":1,"address":i,"id":1,"frame":i,"kind":0}],"as_slots_by_module":{"0":[i],"16":[i],"32":[i],"112":[i]}},
                "textures":[{"format":"Unknown","binding":2,"type":i,"extension":true}],
                "fetch1d":[i],"first_store":[{"word":2,"value":i,"reg":1}],"extra":null
            });
            let text = encode(&value);
            assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), value);
            assert!(text.find("\"32\":").unwrap() < text.find("\"112\":").unwrap());
            assert!(text.is_ascii() && text.starts_with("{\n  \"key\": "));
            assert!(
                text.contains("{\n      \"binding\": 1,\n      \"slot\": 3,\n      \"fixed\": ")
            );
            assert!(text.ends_with("\n  \"extra\": null\n}"));
        }
    }
}
