//! Select the shader outputs for publication and summarize compiler results.
//! The worker keeps its cache transactions, lazy blob loaders and image writer.
use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
    sync::LazyLock,
};

fn text<'a>(fields: &'a Value, name: &str) -> Result<&'a str> {
    fields[name]
        .as_str()
        .with_context(|| format!("Expected shader compiler field {name}"))
}

fn list(value: &Value) -> Result<&[Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .context("Expected compiler rows")
}

fn name(value: &Value) -> Result<&str> {
    value.as_str().context("Expected compiler name")
}

fn complete(dir: &Path, file: &str) -> bool {
    !file.starts_with('.') && !file.contains(".tmp") && dir.join(file).is_file()
}

/// Match completed files only. Filtering on the raw filename first avoids a
/// stat for every other shader currently in flight in the same directory.
fn files(directory: &str, prefix: &str, names: Option<&[Value]>) -> Result<Vec<String>> {
    let dir = Path::new(directory);
    let mut files = Vec::new();
    if directory.is_empty() || !dir.is_dir() {
        return Ok(files);
    }
    if let Some(names) = names {
        for value in names {
            let file = name(value)?;
            if complete(dir, file) {
                files.push(file.to_owned());
            }
        }
    } else {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let file = entry.file_name();
            if !file.as_encoded_bytes().starts_with(prefix.as_bytes()) {
                continue;
            }
            let file = file
                .into_string()
                .map_err(|_| anyhow::anyhow!("Invalid shader filename"))?;
            if complete(dir, &file) {
                files.push(file);
            }
        }
    }
    Ok(files)
}

fn stage(fields: &Value) -> Result<Value> {
    let prefix = format!("{}_", text(fields, "key")?);
    let names = (!fields["names"].is_null())
        .then(|| list(&fields["names"]))
        .transpose()?;
    let mut result = Vec::new();
    for root in list(&fields["roots"])? {
        result.push(files(name(root)?, &prefix, names)?);
    }
    Ok(serde_json::to_value(result)?)
}

fn retained(file: &str, wanted: &HashSet<&str>, rt: bool, stale: Option<&str>) -> bool {
    static OUTPUT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^([0-9a-f]{16}|rt_library(?:_[0-9a-f]{10})?)_b").unwrap());
    if stale == Some(file) {
        return false;
    }
    OUTPUT.captures(file).is_none_or(|captures| {
        let key = &captures[1];
        if key.starts_with("rt_library") {
            !rt
        } else {
            !wanted.contains(key)
        }
    })
}

fn short<'a>(value: &'a Value, prefix: &str) -> Result<&'a str> {
    name(value)?
        .strip_prefix(prefix)
        .context("Staged output outside the shader prefix")
}

/// A loose file takes precedence over both the staged blob and the prior
/// image. Source indices keep large shader payloads inside the worker.
/// shader_lib orders the image by encoded name and deduplicates within
/// each source using the original blob ID or the old image's offset/size.
fn overlay(fields: &Value) -> Result<Value> {
    let dir = text(fields, "dir")?;
    let scratch = text(fields, "scratch")?;
    let prefix = text(fields, "prefix")?;
    let wanted = list(&fields["want"])?
        .iter()
        .map(name)
        .collect::<Result<HashSet<_>>>()?;
    let rt = fields["rt"].as_bool().context("Missing RT ownership")?;
    let mut disk = HashMap::new();
    for file in files(dir, "", None)? {
        disk.insert(file, 0);
    }
    if scratch != dir {
        for file in files(scratch, "", None)? {
            disk.insert(file, 1);
        }
    }
    let staged = list(&fields["staged"])?;
    let mut blobs = Vec::with_capacity(staged.len());
    let old = list(&fields["old"])?;
    // The common full build has no prior image to mask.
    let mut covered = HashSet::new();
    for (i, value) in staged.iter().enumerate() {
        let file = short(value, prefix)?;
        if !disk.contains_key(file) {
            blobs.push(i);
            if !old.is_empty() {
                covered.insert(file);
            }
        }
    }
    let mut previous = Vec::new();
    for (i, value) in old.iter().enumerate() {
        let file = name(value)?;
        if !covered.contains(file)
            && !disk.contains_key(file)
            && retained(file, &wanted, rt, fields["stale"].as_str())
        {
            previous.push(i);
        }
    }
    Ok(json!((previous, blobs, disk)))
}

/// A failed image write leaves any previous library intact. Restore missing
/// loose files in scratch-then-cache order. Check existence at the point
/// of each write in the worker, as even distinct names can alias on APFS.
fn restore(fields: &Value) -> Result<Value> {
    let scratch = Path::new(text(fields, "scratch")?);
    let prefix = text(fields, "prefix")?;
    let mut from_disk = HashSet::new();
    let mut copies = Vec::new();
    for file in list(&fields["loose"])? {
        let file = name(file)?;
        if complete(scratch, file) {
            from_disk.insert(file);
            copies.push(file);
        }
    }
    let mut blobs = Vec::new();
    for entry in list(&fields["staged"])? {
        let file = short(entry, prefix)?;
        if !from_disk.contains(file) {
            blobs.push(file);
        }
    }
    Ok(json!((copies, blobs)))
}

fn failure(fields: &Value) -> Result<Value> {
    let image = text(fields, "image")?;
    let directory = text(fields, "dir")?;
    let error = text(fields, "error")?;
    let full = fields["full"].as_bool().context("Missing cache state")?;
    let space = fields["errno"] == libc::ENOSPC;
    let why = if let Some(second) = fields["second"].as_str() {
        format!(
            "could not write {image} ({error}) or restore the shaders into {directory} ({second})"
        )
    } else if space
        && fields["io"] == true
        && fields["old"] == false
        && !full
        && fields["staged"] == true
    {
        // A complete set of staged files can stay in the cache. Unpacking it
        // to the same full drive would spend time and space without helping.
        format!("could not write {image}: {error}")
    } else {
        return Ok(json!([
            false,
            format!(
                "[RED] could not write {image}, the library stays the folder {directory}: {error}"
            )
        ]));
    };
    let hint = if full {
        "The shader cache filled up earlier in this build, so only the shaders cached before that will be reused"
    } else {
        "The shaders compiled so far are in the shader cache, and a build again in this work folder takes them from there"
    };
    let action = if space || fields["second_errno"] == libc::ENOSPC {
        "free space on the drive and build again"
    } else {
        "fix the error and build again"
    };
    Ok(json!([true, format!("[RED] {why}. {hint}: {action}")]))
}

// Counter.most_common uses the first occurrence to break ties. Preserve this
// order when combining chunks, including for failures with identical counts.
#[derive(Default)]
struct Counter {
    values: HashMap<String, (usize, u64)>,
}

impl Counter {
    fn add(&mut self, key: &str, n: u64) {
        if let Some((_, count)) = self.values.get_mut(key) {
            *count += n;
        } else {
            self.values.insert(key.to_owned(), (self.values.len(), n));
        }
    }

    fn count(&self, key: &str) -> u64 {
        self.values.get(key).map_or(0, |x| x.1)
    }

    fn rows(&self, limit: Option<usize>) -> Vec<(&str, u64)> {
        let mut rows: Vec<_> = self.values.iter().collect();
        if let Some(n) = limit {
            let ranking = |(_, (order, count)): &(&String, &(usize, u64))| {
                (std::cmp::Reverse(*count), *order)
            };
            if n < rows.len() {
                rows.select_nth_unstable_by_key(n, ranking);
                rows.truncate(n);
            }
            rows.sort_unstable_by_key(ranking);
        } else {
            rows.sort_unstable_by_key(|(_, (order, _))| *order);
        }
        rows.into_iter()
            .map(|(s, (_, n))| (s.as_str(), *n))
            .collect()
    }
}

#[derive(Default)]
struct Counts(HashMap<String, Counter>);

impl Counts {
    fn table(&self, key: &str) -> &Counter {
        static EMPTY: LazyLock<Counter> = LazyLock::new(Counter::default);
        self.0.get(key).unwrap_or(&EMPTY)
    }

    fn increment(&mut self, table: &str, item: &str) {
        if let Some(counter) = self.0.get_mut(table) {
            counter.add(item, 1);
        } else {
            self.0.entry(table.to_owned()).or_default().add(item, 1);
        }
    }

    fn merge(&mut self, chunks: &Value) -> Result<()> {
        for chunk in list(chunks)? {
            for (key, entries) in chunk.as_object().context("Missing compiler statistics")? {
                let table = self.0.entry(key.clone()).or_default();
                for entry in list(entries)? {
                    table.add(
                        name(&entry[0])?,
                        entry[1].as_u64().context("Invalid statistic")?,
                    );
                }
            }
        }
        // The worker reports binding details in two passes over the shaders,
        // first those with missing registers, then those with unknown types.
        // A shader with both issues contributes to both passes.
        if let Some(extra) = self.0.remove("unknown details") {
            let all = self.0.entry("binding details".into()).or_default();
            for (key, n) in extra.rows(None) {
                all.add(key, n);
            }
        }
        Ok(())
    }

    fn bindings(&mut self, rows: &[Value], slots: &HashSet<&str>, unknown: &str) -> Result<()> {
        let (mut missing, mut unrecognized, mut fetch) = (false, false, false);
        let mut issues = Vec::new();
        for row in rows {
            // kind, register, Metal name, 1D fetch, 1D size query
            let kind = name(&row[0])?;
            let undecoded = slots.contains(kind) && row[1].is_null();
            missing |= undecoded;
            unrecognized |= kind == unknown;
            if undecoded || kind == unknown {
                let id = name(&row[2])?.chars().take(28).collect::<String>();
                issues.push(format!("{kind} {id}"));
            }
            if row[3] == true {
                fetch = true;
                self.increment("metrics", "fetch");
                if row[4] == true {
                    self.increment("metrics", "size");
                }
            }
        }
        if fetch {
            self.increment("metrics", "fetch shaders");
        }
        for (present, metric, table) in [
            (missing, "missing", "binding details"),
            (unrecognized, "unknown", "unknown details"),
        ] {
            if present {
                self.increment("metrics", metric);
                for issue in &issues {
                    self.increment(table, issue);
                }
            }
        }
        Ok(())
    }

    fn reflection(&mut self, row: &Value, slots: &HashSet<&str>, unknown: &str) -> Result<()> {
        let reads = list(&row[2])?;
        if !reads.is_empty() {
            self.increment("metrics", "reads");
            for bank in ["0", "2"] {
                if reads.iter().any(|x| x == bank) {
                    self.increment("metrics", bank);
                }
            }
        }
        let bad = list(&row[3])?;
        if !bad.is_empty() {
            self.increment("metrics", "unfillable");
            for reason in bad {
                self.increment("unfillable", name(reason)?);
            }
        }
        self.bindings(list(&row[4])?, slots, unknown)?;
        let mut seen = HashSet::new();
        for note in list(&row[5])? {
            let note = name(note)?;
            if let Some(msg) = note.strip_prefix("translator: ") {
                self.increment("translator", msg);
                if seen.insert(msg) {
                    self.increment("shaders", msg);
                }
            } else {
                self.increment("queries", note.split_once(" (").map_or(note, |(s, _)| s));
            }
        }
        Ok(())
    }
}

fn count(fields: &Value) -> Result<Value> {
    let slots = list(&fields["slots"])?
        .iter()
        .map(name)
        .collect::<Result<HashSet<_>>>()?;
    let unknown = text(fields, "unknown")?;
    let mut stats = Counts::default();
    for row in list(&fields["rows"])? {
        let status = name(&row[0])?;
        stats.increment("status", status);
        if status == "ok" {
            stats.reflection(row, &slots, unknown)?;
        } else {
            stats.increment(&format!("error:{status}"), name(&row[1])?);
        }
    }
    let mut block = serde_json::Map::new();
    for (table, counts) in stats.0 {
        block.insert(table, serde_json::to_value(counts.rows(None))?);
    }
    Ok(Value::Object(block))
}

fn ordered_items(values: &Value) -> Result<String> {
    let mut labels = Vec::new();
    for row in list(values)? {
        labels.push(format!("{} {}", name(&row[0])?, row[1]));
    }
    Ok(if labels.is_empty() {
        "none".to_owned()
    } else {
        labels.join(", ")
    })
}

fn report(fields: &Value) -> Result<Value> {
    let mut stats = Counts::default();
    stats.merge(&fields["chunks"])?;
    let statuses = stats.table("status").rows(None);
    let total: u64 = statuses.iter().map(|(_, n)| n).sum();
    let mut results = Vec::new();
    let mut details = Vec::new();
    for (level, count) in statuses {
        if level == "ok" {
            continue;
        }
        results.push(format!("{level} {count}"));
        for (msg, n) in stats.table(&format!("error:{level}")).rows(Some(10)) {
            details.push(format!("  [{level}] {n:5}  {msg}"));
        }
    }
    let c = |group: &str, key: &str| fields[group][key].as_i64().unwrap_or_default();
    let mut intro = vec![
        format!(
            "shaders {total}: ok {}, {}",
            stats.table("status").count("ok"),
            results.join(", ")
        ),
        format!(
            "shader cache: hit {}, rebuilt {}",
            c("cache", "hit"),
            c("cache", "miss")
        ),
    ];
    for reason in [
        "new key",
        "rule changed",
        "code fingerprint changed: all rebuilt",
    ] {
        let count = c("cache", reason);
        if count != 0 {
            intro.push(format!("  {reason} {count}"));
        }
    }
    intro.extend([
        format!("readable-tile versions (<key>_bf, dmsh_fetch.py): {} generated, {} failed to compile",
                c("fetch","generated"), c("fetch","failed")),
        format!("shadow-input libraries (<key>_bv, dmsh_vin.py): {} generated, {} failed to compile, {} not generated; {} integer inputs shadowed, {} of them with no other-sign shadow (attribute indices ran out)",
                c("vin","generated"), c("vin","failed"), c("vin","not generated"), c("vin","inputs"), c("vin","float only")),
        format!("alpha test and logic operation libraries (<key>_bx, dmsh_side.py): {} generated, {} failed to compile, {} pixel shaders without either",
                c("side","generated"), c("side","failed"), c("side","not generated")),
        format!("pulling libraries (<key>_bp, dmsh_pull.py): {} generated, {} failed to compile, {} not generated, {} vertex shaders without stage inputs (none needed); {} vertex shaders' libraries cut from one compile (dmsh_side.vs_unit), {} compiled each from its own source instead",
                c("pull","generated"), c("pull","failed"), c("pull","not generated"), c("pull","no stage input"), c("pull","unit"), c("pull","unit failed")),
        format!("bias-clamp depth libraries (<key>_bd, dmsh_side.py): {} generated, {} not generated",
                c("bias","generated"), c("bias","not generated")),
        format!("mesh libraries (<vertex>_<geometry>_m3, dmsh_mesh.py): {}", ordered_items(&fields["mesh"])?),
    ]);
    if fields["pixel"].as_object().is_some_and(|v| !v.is_empty())
        || !list(&fields["vertex"])?.is_empty()
    {
        intro.push(format!("pre-Apple10 per-vertex libraries (<key>_bpv / <key>_bm, dmsh_pvm.py): pixel {} generated, {} failed; vertex mesh {}",
                c("pixel","generated"), c("pixel","failed"), ordered_items(&fields["vertex"])?));
    }

    let m = |key| stats.table("metrics").count(key);
    details.push(format!("shaders reading driver segments at run time {} (c0 {}, c2 {}); reading what the replay layer cannot fill {}",
            m("reads"), m("0"), m("2"), m("unfillable")));
    for (reason, n) in stats.table("unfillable").rows(Some(15)) {
        details.push(format!("  cannot fill {n:5}  {reason}"));
    }
    details.push(format!("1D integer fetches read as 2D rows of 16384 texels (a texture buffer there is bound as rows, nvn_mtl.m tbuf_as_2d): {} bindings in {} shaders, {} of them also size-queried",
            m("fetch"), m("fetch shaders"), m("size")));
    details.push(format!("shaders with a binding whose slot was not decoded {}, with an unrecognized binding kind {} (loading them at run time prints [RED] lines)",
            m("missing"), m("unknown")));
    for (issue, n) in stats.table("binding details").rows(Some(8)) {
        details.push(format!("  {n:5}  {issue}"));
    }
    for (msg, n) in stats.table("queries").rows(Some(8)) {
        details.push(format!("  queries without an answer {n:5}  {msg}"));
    }
    for (msg, n) in stats.table("translator").rows(Some(12)) {
        details.push(format!(
            "  translator {n:6} in {:5} shaders  {msg}",
            stats.table("shaders").count(msg)
        ));
    }
    Ok(json!((intro, details)))
}

pub(crate) fn run(action: &str, fields: &Value) -> Result<Value> {
    match action {
        "stage" => stage(fields),
        "count" => count(fields),
        "report" => report(fields),
        "overlay" => overlay(fields),
        "restore" => restore(fields),
        "failure" => failure(fields),
        _ => bail!("Unknown shader compiler action {action}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_keeps_unrelated_variants() -> Result<()> {
        let fields = json!({
            "dir":"", "scratch":"", "prefix":"stage/", "rt":true,
            "old":["aaaaaaaaaaaaaaaa_b.metal", "aaaaaaaaaaaaaaaa_bl1.json",
                   "aaaaaaaaaaaaaaaa_m3.metallib", "rt_library_b_index.json",
                   "rt_library_fedcba0123_b.metallib", "rt_library_not_an_id_b.json",
                   "inputs.tsv", "staged", "retained"],
            "staged":["stage/staged", "stage/new"], "stale":"inputs.tsv",
            "want":["aaaaaaaaaaaaaaaa"]
        });
        assert_eq!(run("overlay", &fields)?, json!([[2, 5, 8], [0, 1], {}]));
        Ok(())
    }

    #[test]
    fn full_disk_skips_unpack_only_when_staged() -> Result<()> {
        let mut data = json!({
            "dir":"target", "image":"file.img", "full":false, "io":true,
            "old":false, "staged":true, "error":"no room", "errno":libc::ENOSPC
        });
        assert_eq!(run("failure", &data)?[0], true);
        data["old"] = json!(true);
        assert_eq!(run("failure", &data)?[0], false);
        data["second"] = json!("restore error");
        let result = run("failure", &data)?;
        assert_eq!(result[0], true);
        assert!(name(&result[1])?.contains("free space"));
        Ok(())
    }

    #[test]
    fn ranked_counts_respect_first_occurrence_across_chunks() -> Result<()> {
        let mut stats = Counts::default();
        stats.merge(&json!([
            {"status":[["z",1],["a",2]],"binding details":[["a",1]],"unknown details":[["b",1]]},
            {"status":[["c",3],["z",1]],"binding details":[["b",1]],"unknown details":[["a",1]]}
        ]))?;
        assert_eq!(stats.table("status").rows(Some(2)), [("c", 3), ("z", 2)]);
        assert_eq!(
            stats.table("binding details").rows(Some(2)),
            [("a", 2), ("b", 2)]
        );
        Ok(())
    }

    #[test]
    fn invalid_rows_fail_closed() {
        assert!(
            run(
                "restore",
                &json!({
                    "scratch":"", "loose":[], "staged":["other/file"], "prefix":"stage/"
                })
            )
            .is_err()
        );
        for action in [
            "stage", "overlay", "restore", "failure", "count", "report", "unknown",
        ] {
            assert!(run(action, &Value::Null).is_err());
        }
    }
}
