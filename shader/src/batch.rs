//! Keep the shader phases ordered, and send only cache misses to the translator.
//! A later cache eviction is handled by the single-job path in the worker.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet};

fn strings(value: &Value) -> Result<Vec<&str>> {
    value
        .as_array()
        .context("Expected shader list")?
        .iter()
        .map(|key| key.as_str().context("Expected shader key"))
        .collect()
}

fn select(fields: &Value) -> Result<Value> {
    let locations = strings(&fields["locations"])?;
    let wanted = strings(&fields["want"])?;
    if wanted.is_empty() {
        let mut all = locations;
        all.sort_unstable();
        return Ok(json!(all));
    }
    let available: HashSet<_> = locations.into_iter().collect();
    let mut selected = BTreeSet::new();
    for key in wanted {
        selected.insert(key);
        if let Some(partners) = fields["pairs"].get(key) {
            for pixel in strings(partners)? {
                if available.contains(pixel) {
                    selected.insert(pixel);
                }
            }
        }
    }
    Ok(json!(selected))
}

// Emit indices instead of copying the same keys into several large lists.
// Job generation happens in input order, even when dispatch order differs.
fn schedule(fields: &Value) -> Result<Value> {
    let workers = fields["workers"]
        .as_u64()
        .context("Expected worker count")?;
    ensure!(workers > 0, "Shader translation needs positive concurrency");
    let workers = usize::try_from(workers)?;
    let limit = workers
        .checked_mul(4)
        .context("Invalid shader batch size")?;
    let flags = fields["flags"]
        .as_array()
        .context("Expected shader state")?;
    let mut phases = [Vec::new(), Vec::new()];
    let mut miss_count = 0;
    for (i, flag) in flags.iter().enumerate() {
        // bit 0: paired vertex pass, bit 1: expected cache hit
        let state = flag
            .as_u64()
            .filter(|v| *v < 4)
            .context("Invalid shader state")?;
        phases[(state & 1) as usize].push((i, state & 2 == 0));
    }
    let mut batches = Vec::new();
    for (phase, rows) in phases.iter().enumerate() {
        for (number, chunk) in rows.chunks(limit).enumerate() {
            let batch: Vec<_> = chunk.iter().map(|&(i, _)| i).collect();
            let misses: Vec<_> = chunk
                .iter()
                .filter_map(|&(i, miss)| miss.then_some(i))
                .collect();
            let mut lanes = vec![Vec::new(); workers.min(misses.len())];
            for (index, &i) in misses.iter().enumerate() {
                lanes[index % workers].push(i);
            }
            let barrier = phase == 1 && number == 0 && !phases[0].is_empty();
            miss_count += misses.len();
            batches.push((batch, misses, lanes, barrier));
        }
    }
    Ok(json!((miss_count, batches)))
}

fn diagnostics(stderr: &str) -> Value {
    let mut messages = serde_json::Map::new();
    // Match Python's splitlines() even with CR-only progress messages.
    for line in stderr.split([
        '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
    ]) {
        let Some((key, message)) = line.strip_prefix("[RED] ").and_then(|s| s.split_once(": "))
        else {
            continue;
        };
        if !key.is_empty() && key.chars().all(|c| c.is_alphanumeric() || c == '_') {
            messages.insert(
                key.into(),
                Value::String(message.chars().take(160).collect()),
            );
        }
    }
    Value::Object(messages)
}

pub(crate) fn run(action: &str, fields: &Value) -> Result<Value> {
    match action {
        "select" => select(fields),
        "schedule" => schedule(fields),
        "errors" => Ok(diagnostics(
            fields["stderr"]
                .as_str()
                .context("Expected translator diagnostics")?,
        )),
        _ => bail!("Unknown shader batch action {action}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_pixels_before_vertices() -> Result<()> {
        assert_eq!(
            schedule(&json!({"workers":2, "flags":[1, 2, 0, 3, 0, 0]}))?,
            json!([
                4,
                [
                    [[1, 2, 4, 5], [2, 4, 5], [[2, 5], [4]], false],
                    [[0, 3], [0], [[0]], true]
                ]
            ])
        );
        assert_eq!(
            schedule(&json!({"workers":1, "flags":[3]}))?,
            json!([0, [[[0], [], [], false]]])
        );
        for data in [
            json!({"workers":0, "flags":[]}),
            json!({"workers":1, "flags":[4]}),
            json!({"workers":u64::MAX, "flags":[]}),
        ] {
            assert!(schedule(&data).is_err());
        }
        Ok(())
    }

    #[test]
    fn last_message_wins() {
        assert_eq!(
            diagnostics("[RED] bad-name: ignore\r[RED] foo_42: first\n[RED] foo_42: last"),
            json!({"foo_42":"last"})
        );
    }
}
