//! Select extraction inputs once per build. Keep profile order for the shader
//! tables and first-seen order for equal versions with distinct spellings.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    io::{self, Read},
    path::PathBuf,
};

struct Request {
    have: Vec<String>,
    requested: Option<String>,
    profile: Option<Profile>,
    // A cached survey may not be repurposed for a different build.
    provisional: Option<String>,
    reason_only: bool,
}

struct Profile {
    id: String,
    title: u64,
    alias: Option<u64>,
    builds: Vec<(String, String)>,
    need: Vec<String>,
    covers: Vec<String>,
    mapped: bool,
}

// Compare decimal strings directly. Even a very long version in the folder
// name can't overflow a machine integer or alias another version.
fn key(version: &str) -> (usize, &str) {
    let digits = version.trim_start_matches('v').trim_start_matches('0');
    (digits.len(), digits)
}

fn validate(version: &str) -> Result<()> {
    ensure!(
        version
            .strip_prefix('v')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit())),
        "Invalid version tag"
    );
    Ok(())
}

impl Profile {
    fn registered(&self, version: &str) -> bool {
        self.builds.iter().any(|(v, _)| v == version)
    }

    fn reason(&self, version: &str, have: &[String]) -> Option<String> {
        let id = &self.id;
        if !self.registered(version) {
            let builds = self
                .builds
                .iter()
                .map(|(v, d)| format!("{v} {d}"))
                .collect::<Vec<_>>()
                .join(", ");
            return Some(format!(
                "{version} is not a version game profile {id} registers ({builds})"
            ));
        }
        if self.mapped {
            let mut covered: Vec<_> = self
                .need
                .iter()
                .chain(&self.covers)
                .map(String::as_str)
                .collect();
            if !covered.contains(&version) {
                let mut seen = std::collections::HashSet::new();
                covered.retain(|v| seen.insert(*v));
                covered.sort_by_key(|v| key(v));
                return Some(format!(
                    "game profile {id}'s shader tables cover {}, not {version}",
                    covered.join(", ")
                ));
            }
            let missing: Vec<_> = self
                .need
                .iter()
                .filter(|v| !have.contains(v))
                .map(String::as_str)
                .collect();
            if !missing.is_empty() {
                return Some(format!(
                    "the folder has no {}, whose files game profile {id}'s shader tables were made from",
                    missing.join(", ")
                ));
            }
        }
        self.alias.map(|app| {
            format!(
                "title {app:016X} is not game profile {id}'s title {:016X}",
                self.title
            )
        })
    }
}

fn request(mut input: Value) -> Result<Request> {
    ensure!(
        input.is_object() && (input["profile"].is_null() || input["profile"].is_object()),
        "Invalid version request"
    );
    use serde_json::from_value;
    let profile = match input["profile"].take() {
        Value::Null => None,
        mut p => Some(Profile {
            id: from_value(p["id"].take())?,
            title: from_value(p["title"].take())?,
            alias: from_value(p["alias"].take())?,
            builds: from_value(p["builds"].take())?,
            need: from_value(p["need"].take())?,
            covers: from_value(p["covers"].take())?,
            mapped: from_value(p["mapped"].take())?,
        }),
    };
    Ok(Request {
        have: from_value(input["have"].take())?,
        requested: from_value(input["requested"].take())?,
        profile,
        provisional: from_value(input["provisional"].take())?,
        reason_only: from_value::<Option<bool>>(input["reason_only"].take())?.unwrap_or(false),
    })
}

pub(crate) const LIMIT: u64 = 8 << 20;

pub(crate) fn plan(input: Value) -> Result<Value> {
    let Request {
        have,
        requested,
        profile,
        provisional,
        reason_only,
    } = request(input)?;
    for v in &have {
        validate(v)?;
    }
    let newest = || have.iter().rev().max_by_key(|v| key(v)).map(String::as_str);
    let version = requested
        .as_deref()
        .filter(|v| !v.is_empty())
        .or_else(newest)
        .context("No versions in the input folder")?;
    if !reason_only && !have.iter().any(|v| v == version) {
        let mut available: Vec<_> = have.iter().map(String::as_str).collect();
        available.sort_by_key(|v| key(v));
        let list = available.join(", ");
        if provisional.is_some() || profile.is_none() {
            bail!("requested version {version} is not in the input folder; available: {list}");
        }
        bail!("the version to pack (-p / PACKAGE) is not in the folder, which holds {list}");
    }
    validate(version)?;
    let mut reason = None;
    let mut versions = Vec::new();
    if let Some(p) = &profile {
        for v in p.need.iter().chain(&p.covers) {
            validate(v)?;
        }
        if let Some(root) = provisional {
            if !p.registered(version) {
                let builds = p
                    .builds
                    .iter()
                    .map(|(v, _)| v.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                bail!(
                    "cached provisional profile describes {builds}, but inputs select {version}. Preserving the existing profile at {root}. Use --profile-out with a new empty folder to survey this update, or explicitly select an available registered version with --package. Refusing to silently pack an older version"
                );
            }
        } else {
            reason = p.reason(version, &have);
        }
        if reason.is_none() && p.mapped {
            versions.extend(p.need.iter().map(String::as_str));
        }
    } else {
        ensure!(provisional.is_none() && !reason_only, "Profile required");
    }
    if !versions.contains(&version) {
        versions.push(version);
    }
    Ok(json!([
        version,
        reason.map(Value::String).unwrap_or(Value::Bool(false)),
        versions
    ]))
}

pub fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(
        args.is_empty(),
        "Expected a version request on standard input"
    );
    let mut bytes = Vec::new();
    io::stdin().lock().take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LIMIT, "Oversized version request");
    println!("{}", plan(serde_json::from_slice(&bytes)?)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_order_ties_and_stale_surveys() -> Result<()> {
        for n in 1..=256 {
            let last = format!("v{}", n - 1);
            let new = format!("v0{n}");
            let have = json!([last, new, format!("v{n}")]);
            let request = |selected: &str, cache: Option<&str>| {
                plan(json!({
                    "have":have, "requested":selected, "provisional":cache,
                    "profile":{"id":"test","title":0,"builds":[[last,"?"]],"need":[last],"covers":[],"mapped":true}
                }))
            };
            assert_eq!(request("", None)?[0], new);
            assert!(request("", Some("survey")).is_err());
            assert_eq!(
                request(&last, Some("survey"))?,
                json!([last, false, [last]])
            );
        }
        Ok(())
    }

    #[test]
    fn repeated_coverage_preserves_distinct_spellings() -> Result<()> {
        let answer = plan(json!({
            "have":["v2"], "profile":{"id":"fixture","title":0,
            "builds":[["v2","2"]],"need":["v1","v01"],"covers":["v1"],"mapped":true}
        }))?;
        assert_eq!(
            answer[1],
            "game profile fixture's shader tables cover v1, v01, not v2"
        );
        Ok(())
    }

    #[test]
    fn reject_unsafe_tags() {
        for v in ["", "v", "v../9", "v-1", "9", "v1\0", "vv1"] {
            assert!(validate(v).is_err());
        }
    }
}
