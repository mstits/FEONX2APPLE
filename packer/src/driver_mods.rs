//! Shader overlays have two distinct cache boundaries. A change in any mod
//! folder rechecks the scan. Only a reported shader digest affects the split.
//! An incomplete scan also depends on the host that attempted to read it.
use crate::{
    driver_build::path_list, driver_fingerprint::Request as Fingerprint, regular::regular,
};
use anyhow::{Context, Result};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    sync::LazyLock,
};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Request {
    Unread {
        note: String,
    },
    Inputs {
        pkg: PathBuf,
        mods: Vec<PathBuf>,
    },
    Lookup {
        stamp: PathBuf,
        key: Option<String>,
    },
    Prepare {
        repo: PathBuf,
        logs: PathBuf,
        roms: Vec<String>,
        mains: Vec<String>,
        mods: Vec<String>,
        dlc: Vec<String>,
    },
    Report {
        log: PathBuf,
        failed: bool,
        keyed: bool,
    },
    Publish {
        pkg: PathBuf,
        key: String,
        note: String,
    },
    Split {
        stamp: PathBuf,
        digest: Option<String>,
    },
}

// Python's \d includes all Unicode decimal digits. Outside ASCII, each
// contiguous run consists of one or more ordered blocks of ten digits.
fn nonzero(digit: char) -> bool {
    if digit.is_ascii() {
        return digit != '0';
    }
    static DECIMAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d").unwrap());
    let offset = (0..u32::from(digit))
        .rev()
        .map_while(char::from_u32)
        .take_while(|c| DECIMAL.is_match(c.encode_utf8(&mut [0; 4])))
        .count();
    !offset.is_multiple_of(10)
}

fn unread(note: &str) -> bool {
    // Only the first complete count is authoritative. Avoid overflowing
    // an integer on a long count, including a long sequence of zeroes.
    static COUNT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?:^|[^\p{L}\p{N}_])unread: (\d+)").unwrap());
    COUNT
        .captures(note)
        .is_some_and(|m| m[1].chars().any(nonzero))
}

// The process may report intermediate counts. Match the last complete
// summary, honoring read_text's CR, LF and CRLF line endings.
fn summary(log: &Path) -> Result<Option<String>> {
    let mut input = BufReader::new(regular(log)?);
    let mut row = Vec::new();
    let mut last = None;
    while input.read_until(b'\n', &mut row)? != 0 {
        for line in row.split(|&b| b == b'\r' || b == b'\n') {
            if line.starts_with(b"mod shaders: ") {
                last = Some(String::from_utf8_lossy(line).into_owned());
            }
        }
        row.clear();
    }
    Ok(last)
}

fn report(note: &str, keyed: bool) -> Value {
    let (message, digest) = match note.rsplit_once("; digest: ") {
        Some((message, digest))
            if !digest.is_empty()
                && digest
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) =>
        {
            (message, Some(digest))
        }
        _ => (note, None),
    };
    // The host dependency can change after a rescan. The live profile and
    // files must be fingerprinted again before publishing the full note.
    json!({
        "message": message,
        "digest": digest,
        "save": keyed.then(|| (note, unread(note))),
    })
}

impl Request {
    pub(crate) fn plan(self) -> Result<Value> {
        match self {
            Self::Unread { note } => Ok(json!(unread(&note))),
            Self::Inputs { pkg, mods } => {
                let stamp = pkg.with_added_extension("mods.key");
                let previous = Fingerprint::LastNote {
                    path: stamp.clone(),
                }
                .plan()?;
                let mut stats = Vec::with_capacity(mods.len() * 2);
                for (index, folder) in mods.into_iter().enumerate() {
                    stats.push(json!(["mod", index]));
                    stats.push(json!(["stat", folder]));
                }
                Ok(json!([
                    stamp,
                    stats,
                    unread(previous.as_str().context("Missing mod cache note")?)
                ]))
            }
            Self::Lookup { stamp, key } => {
                let Some(key) = key.filter(|s| !s.is_empty()) else {
                    return Ok(Value::Null);
                };
                let cached = Fingerprint::Reused {
                    path: stamp,
                    key: Some(key),
                }
                .plan()?;
                // The empty string is a cache hit too.
                Ok(cached
                    .as_str()
                    .map_or(Value::Null, |note| report(note, false)))
            }
            Self::Prepare {
                repo,
                logs,
                roms,
                mains,
                mods,
                dlc,
            } => {
                let mut args = vec![
                    String::from("--check-mods"),
                    path_list(&roms)?,
                    path_list(&mains)?,
                    path_list(&mods)?,
                ];
                if !dlc.is_empty() {
                    args.extend([String::from("--dlc"), path_list(&dlc)?]);
                }
                Ok(json!([
                    "reading the mod folders",
                    logs.join("mod_shaders.log"),
                    repo.join("dm/gfx/tools/shader_split.py"),
                    args,
                ]))
            }
            Self::Report { log, failed, keyed } => {
                // A failed tool can leave a valid-looking summary in the log.
                if !failed && let Some(note) = summary(&log)? {
                    return Ok(report(&note, keyed));
                }
                Ok(json!({
                    "message": format!("the mod folders could not be read for shaders, the build goes on without them (see {})", log.display()),
                    "digest": null,
                    "save": null,
                }))
            }
            Self::Publish { pkg, key, note } => {
                // A cache hit requires both lines. Publish them together so
                // an interrupted write cannot masquerade as a shaderless mod.
                let parent = pkg.parent().context("Missing mod scan folder")?;
                let mut temp = tempfile::NamedTempFile::new_in(parent)?;
                writeln!(temp, "{key}\n{note}")?;
                temp.persist(pkg.with_added_extension("mods.key"))?;
                Ok(Value::Null)
            }
            Self::Split { stamp, digest } => {
                // The main split uses a different diagnostic from the scan,
                // and must not inherit a host dependency from mod files.
                let previous = Fingerprint::LastNote { path: stamp }.plan()?;
                let host = previous
                    .as_str()
                    .context("Missing shader split note")?
                    .contains("unreadable");
                let extra = digest.filter(|s| !s.is_empty()).map(|s| ("mods", s));
                Ok(json!([extra, host]))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unread_counts_use_the_first_complete_field() {
        for note in [
            "unread: 0; unread: 8",
            "nounread: 1",
            "_unread: 2",
            "unread: ٠０",
            "unread: -1",
        ] {
            assert!(!unread(note), "{note}");
        }
        for note in [
            "unread: 0007",
            "1, unread: ٠۰٣",
            "unread: 𝟙",
            "unread: ? unread: 9",
        ] {
            assert!(unread(note), "{note}");
        }
    }

    #[test]
    fn digest_is_an_exact_lowercase_suffix() {
        let hit = report("mod shaders: 2; unread: 0; digest: f00d", true);
        assert_eq!(hit["digest"], "f00d");
        assert_eq!(hit["message"], "mod shaders: 2; unread: 0");
        assert_eq!(hit["save"][1], false);
        for rejected in ["", "ABC", "abc ", "123x", "ab; invalid"] {
            let note = format!("mod shaders: 1; digest: {rejected}");
            let result = report(&note, false);
            assert_eq!(result["message"], note);
            assert!(result["digest"].is_null());
            assert!(result["save"].is_null());
        }
    }
}
