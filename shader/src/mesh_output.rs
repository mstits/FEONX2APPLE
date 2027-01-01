// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Prepare a complete mesh library in one worker call. Keep the composed
//! source on this side of the ABI through the final storage rewrites.
use crate::{mesh, pvm, storage};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

fn text<'a>(v: &'a Value, name: &str) -> Result<&'a str> {
    v[name]
        .as_str()
        .with_context(|| format!("Missing mesh output field {name}"))
}

fn per_vertex(req: &Value) -> Result<std::result::Result<(String, Value), &'static str>> {
    let locations = match pvm::run("select", req) {
        Ok(locations) => locations,
        Err(_) => return Ok(Err("not generated")),
    };
    if locations.as_array().is_none_or(Vec::is_empty) {
        return Ok(Err("no scalar budget"));
    }
    let mut result = pvm::run(
        "variant",
        &json!({
            "msl":req["msl"],"slot":req["slot"],"base":req["base"],"locs":locations,
        }),
    )?;
    let parts = &mut result[0];
    if parts.is_null() {
        return Ok(Err("not generated"));
    }
    let mut source = match parts[2].take() {
        Value::String(text) => text,
        _ => bail!("Missing per-vertex shader source"),
    };
    if let Some(wide) = parts[1].as_bool() {
        let prefix = parts[0].as_str().context("Missing vertex preamble")?;
        let fetch = text(req, "fetch")?;
        let helpers = if wide { text(req, "wide")? } else { "" };
        source = [prefix, fetch, helpers, &source].concat();
    }
    if source.is_empty() || !result[1].is_array() {
        return Ok(Err("not generated"));
    }
    Ok(Ok((source, result[1].take())))
}

pub(crate) fn run(action: &str, req: &Value) -> Result<Value> {
    let key = text(req, "vertex")?;
    let (stem, mut source, info) = match action {
        "pair" => {
            let geometry = text(req, "geometry")?;
            let source = match mesh::run("compose", req) {
                Ok(Value::String(s)) => s,
                Ok(_) => bail!("Missing mesh shader source"),
                Err(e) => return Ok(json!({"error":e.to_string()})),
            };
            (format!("{key}_{geometry}_m3"), source, Value::Null)
        }
        "vertex" => match per_vertex(req)? {
            Ok((source, info)) => (format!("{key}_bm"), source, info),
            Err(reason) => return Ok(json!({"skip":reason})),
        },
        _ => bail!("Unknown mesh product {action}"),
    };
    if source.contains("dmsh_raw_find") {
        source = storage::raw_inline(&source, text(req, "gmem")?)?;
    }
    if source.contains("dmsh_raw_find(") {
        source = storage::raw_cache(&source)?;
    }
    if source.contains("dmsh_sparse_storage_") {
        source = storage::sparse_inline(&source, true, text(req, "sparse")?)?;
    }
    let targets = req["targets"]
        .as_array()
        .context("Expected mesh target list")?;
    let mut labels = Vec::with_capacity(2);
    if targets.iter().any(|v| v == "mac") {
        labels.push("mac")
    }
    // A passthrough geometry library follows IOSOUT even for a partial
    // rebuild. The fallback per-vertex library follows its target set.
    if req["ios"] == true && (action == "pair" || targets.iter().any(|v| v == "ios")) {
        labels.push("ios");
    }
    let mut result =
        json!({"path":format!("{stem}.metal"),"name":format!("{stem}.metallib"),"targets":labels});
    result["source"] = Value::String(source);
    result["info"] = info;
    Ok(result)
}
