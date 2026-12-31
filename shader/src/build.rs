//! Input indexes and partial-build ownership for the offline shader builder.
use anyhow::{Context, Result, bail, ensure};
use regex::bytes::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fmt::Write,
    fs::File,
    io,
    os::{fd::FromRawFd, unix::fs::FileExt},
    sync::LazyLock,
};

// Python also treats the ASCII record separators as whitespace.
fn space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

fn targets(fields: &Value) -> Result<Value> {
    let source = fields["source"].as_bool().context("Missing source mode")?;
    let ios = fields["ios"].as_bool().context("Missing output flag")?;
    ensure!(
        !source || !ios,
        "[RED] source-only translation produces one set of sources without IOSOUT"
    );
    let requested = fields["requested"]
        .as_str()
        .context("Missing compiler targets")?;
    let requested = match requested {
        "" if ios => "mac,ios",
        "" => "mac",
        other => other,
    };
    let targets: BTreeSet<_> = requested
        .split(',')
        .map(|name| name.trim_matches(space))
        .filter(|name| !name.is_empty())
        .collect();
    if targets.is_empty() || targets.iter().any(|&name| !matches!(name, "mac" | "ios")) {
        let list = if targets.is_empty() {
            "empty".to_owned()
        } else {
            targets.into_iter().collect::<Vec<_>>().join(",")
        };
        bail!("[RED] DMSH_TARGETS takes mac and/or ios: {list}");
    }
    ensure!(
        ios || !targets.contains("ios"),
        "[RED] DMSH_TARGETS asks for iOS libraries without IOSOUT"
    );
    Ok(json!((targets, fields["pull"] != "0")))
}

type Record = (String, usize, usize);

/// A package can exceed 4 GiB. Keep only the index and a fixed-size buffer.
/// Look ahead far enough to include the key of a marker in the last byte
/// of a block. As in the splitter, marker matches do not overlap.
fn index(
    size: usize,
    block: usize,
    mut read_at: impl FnMut(&mut [u8], u64) -> io::Result<()>,
) -> Result<Vec<Record>> {
    static MARKER: LazyLock<Regex> = LazyLock::new(|| Regex::new("BTCDBTCD").unwrap());
    let mut bytes = vec![0; size.min(block + 15)];
    let mut rows: Vec<Record> = Vec::new();
    let mut resume: usize = 0;
    for base in (0..size).step_by(block) {
        let n = bytes.len().min(size - base);
        read_at(&mut bytes[..n], base as u64)?;
        let skip = resume.saturating_sub(base);
        for hit in MARKER.find_iter(&bytes[skip..n]) {
            let pos = skip + hit.start();
            if pos >= block {
                break;
            }
            let start = base + pos;
            if let Some(last) = rows.last_mut() {
                last.2 = start;
            }
            let mut key = String::with_capacity(16);
            for b in &bytes[pos + 8..n.min(pos + 16)] {
                write!(key, "{b:02x}")?;
            }
            rows.push((key, start, size));
            resume = start + 8;
        }
    }
    Ok(rows)
}

fn records(fields: &Value) -> Result<Value> {
    let fd = i32::try_from(
        fields["fd"]
            .as_u64()
            .context("Missing package descriptor")?,
    )?;
    // SAFETY: fcntl validates the descriptor and returns a new one owned by
    // this call. Positional reads preserve the worker's offset, and a rename
    // between indexing and lookup cannot switch the file under the worker.
    let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
    if copy < 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: the successful duplication above transfers exclusive ownership.
    let file = unsafe { File::from_raw_fd(copy) };
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "Expected a regular shader package");
    let rows = index(
        usize::try_from(metadata.len())?,
        1 << 20,
        |bytes, offset| file.read_exact_at(bytes, offset),
    )?;
    Ok(serde_json::to_value(rows)?)
}

// The cache hashes the first raw row, even when the corresponding record
// is absent. Return byte ranges into the original buffer to retain CRLFs,
// UTF-8 and any missing final newline without a second copy over the bridge.
fn cache_rows(text: &str, conflicts: bool) -> Vec<(&str, usize, usize)> {
    let mut seen = HashSet::new();
    let mut offset = 0;
    let mut rows = Vec::new();
    for raw in text.split_inclusive('\n') {
        let start = offset;
        offset += raw.len();
        if conflicts && (raw.starts_with('#') || raw.starts_with("dm_")) {
            continue;
        }
        let mut fields = raw.split('\t');
        if let Some(key) = fields.nth(if conflicts { 0 } else { 3 })
            && fields.next().is_some()
            && seen.insert(key)
        {
            rows.push((key, start, offset));
        }
    }
    rows
}

fn shader_map(fields: &Value) -> Result<Value> {
    let map = fields["source"].as_str().context("Missing shader map")?;
    let conflicts = fields["conflicts"]
        .as_str()
        .context("Missing conflict table")?;
    // Text-mode rows use universal newlines. Last conflict wins for the
    // paired program, independently of which raw row entered the cache key.
    let mut overrides = HashMap::new();
    for line in conflicts.split(['\r', '\n']) {
        if line.starts_with('#') || line.starts_with("dm_") {
            continue;
        }
        let mut parts = line.split('\t');
        if let (Some(key), Some(pc)) = (parts.next(), parts.next()) {
            overrides.insert(key, pc);
        }
    }
    let mut rows = Vec::new();
    let mut rt = Vec::new();
    for line in map.split(['\r', '\n']) {
        let mut parts = line.split('\t');
        let [Some(name), Some(number), Some(stage), Some(key), Some(pc)] =
            std::array::from_fn(|_| parts.next())
        else {
            continue;
        };
        if !name.ends_with(".bin") {
            continue;
        }
        if matches!(stage, "rt" | "raytracing") {
            rt.push(key);
        }
        // Include duplicates so the adapter validates every Python integer.
        rows.push((key, name, number, overrides.get(key).copied().unwrap_or(pc)));
    }
    Ok(json!((
        cache_rows(map, false),
        cache_rows(conflicts, true),
        rows,
        rt
    )))
}

fn pairs(fields: &Value) -> Result<Value> {
    let tables = fields["tables"]
        .as_array()
        .context("Missing shader pair tables")?;
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    for table in tables {
        let source = table.as_str().context("Expected shader pair text")?;
        for line in source.split(['\r', '\n']) {
            if line.starts_with('#') {
                continue;
            }
            let mut parts = line.split(space).filter(|s| !s.is_empty());
            let Some(vertex) = parts.next() else { continue };
            let Some(pixel) = parts.next() else {
                bail!("not enough values to unpack (expected 2, got 1)");
            };
            let extra = parts.count();
            ensure!(
                extra == 0,
                "too many values to unpack (expected 2, got {})",
                extra + 2
            );
            if seen.insert((vertex, pixel)) {
                rows.push((vertex, pixel));
            }
        }
    }
    Ok(serde_json::to_value(rows)?)
}

fn ownership(fields: &Value) -> Result<Value> {
    let catalog = fields["catalog"]
        .as_bool()
        .context("Missing RT catalog flag")?;
    let partial = fields["partial"]
        .as_bool()
        .context("Missing partial build flag")?;
    let requested = fields["requested"]
        .as_bool()
        .context("Missing RT request flag")?;
    let build = catalog && (!partial || requested);
    let stamps = fields["stamps"]
        .as_object()
        .context("Missing output stamps")?;
    let current = fields["current"]
        .as_str()
        .context("Missing shader input stamp")?;
    let mut owned = serde_json::Map::new();
    for (target, stamp) in stamps {
        // Reuse an unrequested catalog only for an unchanged, stamped target.
        owned.insert(
            target.clone(),
            Value::Bool(build || !catalog || stamp != current),
        );
    }
    Ok(json!((build, owned)))
}

pub(crate) fn run(action: &str, fields: &Value) -> Result<Value> {
    match action {
        "targets" => targets(fields),
        "records" => records(fields),
        "map" => shader_map(fields),
        "pairs" => pairs(fields),
        "ownership" => ownership(fields),
        _ => bail!("Unknown shader build action {action}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boundary_markers_and_truncated_keys() -> Result<()> {
        let package = b"XBTCDBTCDBTCDabcd!BTCDBTCD\x01\x02";
        for block in 1..=package.len() {
            let rows = index(package.len(), block, |bytes, offset| {
                let start = offset as usize;
                bytes.copy_from_slice(&package[start..start + bytes.len()]);
                Ok(())
            })?;
            assert_eq!(
                rows,
                [("4254434461626364".into(), 1, 18), ("0102".into(), 18, 28)]
            );
        }
        Ok(())
    }

    #[test]
    fn raw_cache_and_text_records_are_distinct() -> Result<()> {
        let fields = json!({
            "source":"\u{03bb}.bin\t2\tvs\tkey\tfirst\r\nb.bin\t1\trt\tkey\tsecond",
            "conflicts":"key\tone\nkey\ttwo"
        });
        let data = run("map", &fields)?;
        assert_eq!(data[0], json!([["key", 0, 23]]));
        assert_eq!(data[1], json!([["key", 0, 8]]));
        assert_eq!(
            data[2],
            json!([["key", "λ.bin", "2", "two"], ["key", "b.bin", "1", "two"]])
        );
        assert_eq!(data[3], json!(["key"]));
        Ok(())
    }

    #[test]
    fn target_specific_stamps() -> Result<()> {
        let state = json!({"catalog":true, "partial":true, "requested":false,
                            "stamps":{"mac":"new","ios":null}, "current":"new"});
        assert_eq!(
            run("ownership", &state)?,
            json!([false, {"mac":false,"ios":true}])
        );
        Ok(())
    }

    #[test]
    fn rejects_invalid_inputs() {
        for command in ["targets", "records", "map", "pairs", "ownership", "other"] {
            assert!(run(command, &Value::Null).is_err());
        }
        assert!(run("records", &json!({"fd":i32::MAX})).is_err());
        assert!(run("pairs", &json!({"tables":["one two three"]})).is_err());
    }
}
