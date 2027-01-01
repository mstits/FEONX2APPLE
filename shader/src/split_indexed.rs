//! Native readers for shader-bearing archives. RomFS owns the file mappings
//! and numbered-part lookups. Only selected records cross the worker ABI.
//! Adapted from nxnative's ttdat.py, mvgl.py and lspk.py (MIT).
mod kt;
mod lspk;
mod mvgl;
mod ttdat;

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

fn range(at: usize, len: usize, end: usize, what: &str) -> Result<()> {
    ensure!(
        at <= end && len <= end - at,
        "{what}: range {at:#x}+{len:#x} exceeds {end:#x} bytes"
    );
    Ok(())
}

fn number(fields: &Value, name: &str) -> Result<usize> {
    Ok(fields[name]
        .as_u64()
        .with_context(|| format!("Missing {name}"))? as usize)
}

// Unlike the exact-size archive codecs, both callers need the actual
// decoded length for diagnostics. Grow only as valid data arrives and
// check the final-literal rules against the declared output capacity.
fn lz4(data: &[u8], size: usize, prefix: &str) -> Result<Vec<u8>> {
    if size == 0 && (data.is_empty() || data == [0]) {
        return Ok(Vec::new());
    }
    ensure!(
        size <= data.len().saturating_mul(255),
        "{prefix}an LZ4 block of {} bytes that would expand to {size} (exceeds 255 to 1)",
        data.len()
    );
    let invalid = |pos: usize| {
        anyhow::anyhow!(
            "{prefix}invalid LZ4 block: Decompression failed: corrupt input or insufficient space in destination buffer. Error code: {}",
            pos + 1
        )
    };
    ensure!(size != 0, invalid(0));
    let length = |mut n: usize, at: &mut usize| -> Result<usize> {
        if n == 15 {
            loop {
                let extra = *data.get(*at).ok_or_else(|| invalid(*at))?;
                *at += 1;
                n += usize::from(extra);
                if extra != 255 {
                    break;
                }
            }
        }
        Ok(n)
    };
    let mut out = Vec::with_capacity(size.min(data.len()).min(1 << 20));
    let mut pos = 0;
    loop {
        let token = *data.get(pos).ok_or_else(|| invalid(pos))?;
        pos += 1;
        let literal = length(usize::from(token >> 4), &mut pos)?;
        let end = pos + literal;
        if end == data.len() && out.len() + literal <= size {
            out.extend_from_slice(&data[pos..]);
            return Ok(out);
        }
        // A match needs a two-byte distance and the input must reserve
        // another token followed by at least five final literal bytes.
        ensure!(
            end + 8 <= data.len() && out.len() + literal + 12 <= size,
            invalid(pos)
        );
        out.extend_from_slice(&data[pos..end]);
        let distance = usize::from(u16::from_le_bytes([data[end], data[end + 1]]));
        pos = end + 2;
        let count = length(usize::from(token & 15), &mut pos)? + 4;
        ensure!(
            distance > 0
                && distance <= out.len()
                && out.len() + count + 5 <= size
                && pos + 6 <= data.len(),
            invalid(pos)
        );
        crate::split_aplib::repeat(&mut out, distance, count);
    }
}

pub(crate) fn run(d: &[u8], fields: &Value) -> Result<(Value, Vec<u8>)> {
    let label = fields["label"].as_str().unwrap_or_default();
    let op = fields["op"].as_str().context("Missing archive operation")?;
    match op.split_once('.') {
        Some(("tt", op)) => ttdat::run(op, d, fields, label),
        Some(("mv", op)) => mvgl::run(op, d, fields, label),
        Some(("kt", op)) => kt::run(op, d, fields, label),
        Some(("ls", op)) => lspk::run(op, d, fields, label),
        _ => bail!("Unknown archive operation {op}"),
    }
}
