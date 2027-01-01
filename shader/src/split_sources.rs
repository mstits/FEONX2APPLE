//! Resolve the source of each shader key without reading the worker's spool.
//! Duplicate checks are returned in scan order and run against the actual
//! payloads before publishing any selected key. Adapted from shader_split.py.
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};

#[derive(Clone, Copy, PartialOrd, Ord, PartialEq, Eq)]
enum Tier {
    Base,
    Additional,
    Mod,
    Capture,
}

fn tier(label: &str) -> Tier {
    if label.starts_with("/glslc_play/") {
        Tier::Capture
    } else if label.starts_with("/mods/") {
        Tier::Mod
    } else if label.starts_with("/aoc/") || label.starts_with("/program/") {
        Tier::Additional
    } else {
        Tier::Base
    }
}

struct Source<'a> {
    key: &'a str,
    label: &'a str,
    stage: &'a str,
    registered: bool,
    variation: Option<&'a str>,
}

impl<'a> Source<'a> {
    fn parse(row: &'a Value) -> Result<Self> {
        Ok(Self {
            key: row[0].as_str().context("Missing split key")?,
            label: row[1].as_str().context("Missing split label")?,
            stage: row[2].as_str().context("Missing split stage")?,
            registered: row[3] == true,
            variation: row[4].as_str().filter(|v| !v.is_empty()),
        })
    }

    fn same_owner(&self, other: &Self) -> bool {
        let own = tier(self.label);
        own != Tier::Capture
            && own == tier(other.label)
            && self.label.starts_with("/aoc/") == other.label.starts_with("/aoc/")
    }
}

// A program stores only the last occurrence of each stage in its variation.
// Keep BAHS pairs distinct from BNSH pairs, even for identical keys.
fn pairs(sources: &[Source<'_>]) -> Value {
    let mut variants: HashMap<&str, HashMap<&str, &str>> = HashMap::new();
    for source in sources {
        if let Some(name) = source.variation {
            variants
                .entry(name)
                .or_default()
                .insert(source.stage, source.key);
        }
    }
    let mut result = BTreeSet::new();
    for (name, stages) in variants {
        let vertex = stages.get("vs").copied();
        let mesh = stages.get("ms").copied();
        let pixel = stages.get("ps").copied();
        if let Some(ps) = pixel {
            for st in [vertex, mesh].into_iter().flatten() {
                let mut row = vec![st, ps];
                if name.contains("#BAHS#prog") {
                    row.push("prog");
                }
                result.insert(row);
            }
        }
        if let (Some(vs), Some(gs)) = (vertex, stages.get("gs")) {
            result.insert(vec![vs, *gs, "geo"]);
        }
        if let Some(ms) = mesh {
            result.insert(vec![
                stages.get("ts").copied().unwrap_or("-"),
                ms,
                pixel.unwrap_or("-"),
                "mesh",
            ]);
        }
    }
    json!(result)
}

pub(crate) fn run(action: &str, fields: &Value) -> Result<Value> {
    let sources = fields["sources"]
        .as_array()
        .context("Missing shader sources")?
        .iter()
        .map(Source::parse)
        .collect::<Result<Vec<_>>>()?;
    if action == "variations" {
        return Ok(pairs(&sources));
    }
    let merge = action == "merge";
    let mut slots = HashMap::<&str, usize>::new();
    let mut owners = Vec::<usize>::new();
    let mut preferred = HashMap::<usize, usize>::new();
    let mut checks = Vec::new();
    for (i, row) in sources.iter().enumerate() {
        let Some(&slot) = slots.get(row.key) else {
            slots.insert(row.key, owners.len());
            owners.push(i);
            continue;
        };
        let old = owners[slot];
        let first = &sources[old];
        checks.push([old, i]);
        if merge && tier(row.label) < tier(first.label) {
            owners[slot] = i;
        } else if row.registered && row.label != first.label && (merge || row.stage == first.stage)
        {
            preferred.entry(slot).or_insert(i);
        }
    }
    // Decide registered labels only after all copies have resolved their
    // precedence. A later primary source can supersede an earlier add-on.
    for (slot, i) in preferred {
        let first = &sources[owners[slot]];
        let candidate = &sources[i];
        if !merge || first.stage == candidate.stage && first.same_owner(candidate) {
            owners[slot] = i;
        }
    }
    let variations = if fields["pairs"] == true {
        pairs(&sources)
    } else {
        Value::Array(Vec::new())
    };
    Ok(json!([owners, checks, variations]))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capture_never_supplants_a_copy_and_comparisons_follow_ownership() -> Result<()> {
        let metadata = json!({"sources":[
            ["a","/glslc_play/1","vs",false,null],
            ["b","/program/1","ps",false,null],
            ["a","/mods/1","vs",false,null],
            ["a","/aoc/1","vs",true,null],
            ["b","/aoc/2","ps",true,null],
            ["a","main","vs",false,null],
            ["a","main2","vs",true,null]
        ]});
        assert_eq!(
            run("merge", &metadata)?,
            json!([[6, 1], [[0, 2], [2, 3], [1, 4], [3, 5], [5, 6]], []])
        );
        Ok(())
    }

    #[test]
    fn variation_replaces_stage_and_preserves_task_and_geometry() -> Result<()> {
        let rows = json!({"sources":[
            ["a","x","vs",false,"#BAHS#prog"],
            ["b","x","ms",false,"#BAHS#prog"],
            ["c","x","ps",false,"#BAHS#prog"],
            ["d","x","gs",false,"#BAHS#prog"],
            ["e","x","ps",false,"#BAHS#prog"],
            ["f","x","ts",false,"#BAHS#prog"]
        ]});
        assert_eq!(
            run("variations", &rows)?,
            json!([
                ["a", "d", "geo"],
                ["a", "e", "prog"],
                ["b", "e", "prog"],
                ["f", "b", "e", "mesh"]
            ])
        );
        Ok(())
    }
}
