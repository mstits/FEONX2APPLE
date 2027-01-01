//! Shader-bearing resource archives. File I/O stays with the worker's
//! RomFS layer. Adapted from nxnative's resource readers (MIT).
mod idtech;
mod tiger;

use anyhow::{Context, Result, bail};
use serde_json::Value;

pub(crate) fn run(d: &[u8], f: &Value) -> Result<(Value, Vec<u8>)> {
    let label = f["label"].as_str().unwrap_or_default();
    match f["op"]
        .as_str()
        .context("Missing resource operation")?
        .split_once('.')
    {
        Some(("id", op)) => idtech::run(op, d, label, f),
        Some(("tiger", op)) => tiger::run(op, d, label, f),
        _ => bail!("Unknown resource reader"),
    }
}
