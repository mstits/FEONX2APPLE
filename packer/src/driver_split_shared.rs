//! The command-line worker and in-process split driver use the same
//! promotion proofs, extractor arguments and table reconciliation rules.
use crate::{
    driver_lib::reused,
    shader_rows::{TABLES, reconcile},
};
use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::LazyLock,
};

#[derive(Deserialize)]
pub(crate) struct Proofs {
    pub(crate) pkg: PathBuf,
    pub(crate) key: Option<String>,
    pub(crate) dlc: bool,
    pub(crate) compute: bool,
}

type Proof = (&'static str, PathBuf, Option<String>);

impl Proofs {
    pub(crate) fn plan(self) -> (Option<&'static str>, Vec<Proof>) {
        let Self {
            pkg,
            key,
            dlc,
            compute,
        } = self;
        // Both proofs bind the same registered tables, extractor
        // inputs and verifier. Prefer optional content if both match.
        let mut kind = None;
        let mut stamps = Vec::new();
        for (name, enabled, note) in [
            ("dlc", dlc, "Optional shader content"),
            ("compute", compute, "Newly decoded compute kernels"),
        ] {
            let path = pkg.with_added_extension(format!("{name}.key"));
            let proof = key.as_deref().filter(|s| enabled && !s.is_empty());
            if kind.is_none() && proof.is_some() && reused(&path, proof).is_some() {
                kind = Some(name);
            }
            stamps.push((name, path, proof.map(|k| format!("{k}\n{note}\n"))));
        }
        (kind, stamps)
    }
}

#[derive(Deserialize)]
pub(crate) struct Prepare {
    pub(crate) tmp: PathBuf,
    roms: Vec<String>,
    mains: Vec<String>,
    siblings: Vec<String>,
    mods: Vec<String>,
    dlc: Vec<String>,
    play: Vec<String>,
    provisional: bool,
    decoder: bool,
    nro: bool,
    capture: bool,
    experimental: bool,
}

fn has_capture(rom: &str) -> bool {
    let root = Path::new(rom).parent().unwrap_or(Path::new("."));
    [
        ("glslc_capture", ".glslc"),
        ("ue_shaders", ".ushaderbytecode"),
    ]
    .into_iter()
    .any(|(dir, suffix)| {
        root.join(dir).read_dir().is_ok_and(|mut files| {
            files.any(|entry| {
                entry.is_ok_and(|e| {
                    e.file_name()
                        .as_encoded_bytes()
                        .ends_with(suffix.as_bytes())
                })
            })
        })
    })
}

// Preserve the worker's six-field response for existing clients.
#[derive(Serialize)]
pub(crate) struct Command(
    pub(crate) bool,
    pub(crate) Option<&'static str>,
    pub(crate) Vec<String>,
    pub(crate) &'static [&'static str],
    pub(crate) Vec<String>,
    pub(crate) Option<(PathBuf, String)>,
);

impl Prepare {
    pub(crate) fn plan(&self, paths: fn(&[String]) -> Result<String>) -> Result<Command> {
        let plain = !self.provisional
            && !self.decoder
            && !self.nro
            && self.siblings.is_empty()
            && self.dlc.is_empty()
            && self.mods.is_empty()
            && self.play.is_empty()
            && !self.roms.iter().any(|r| self.capture || has_capture(r));
        let note = (!plain && self.experimental).then_some(
            "shader split: a provisional or derived profile, DLC, sibling RomFS, run-time captures, mods or a game decoder is not supported yet, the standard builder runs it");
        let mut args = vec![String::from("--json-paths")];
        for (flag, values) in [("--sibling-roms", &self.siblings), ("--mods", &self.mods)] {
            if !values.is_empty() {
                args.extend([flag.to_owned(), paths(values)?]);
            }
        }
        args.extend([paths(&self.roms)?, paths(&self.mains)?]);
        // geo_pairs.tsv is generated beside shader_pairs.tsv, never an
        // additional positional argument to the extractor.
        let mut extra = Vec::new();
        if !self.dlc.is_empty() || !self.play.is_empty() {
            extra.push(paths(&self.dlc)?);
        }
        let manifest = if self.play.is_empty() {
            None
        } else {
            let path = self.tmp.join("glslc_play.json");
            extra.push(
                path.to_str()
                    .context("Invalid play manifest path")?
                    .to_owned(),
            );
            Some((path, paths(&self.play)?))
        };
        Ok(Command(plain, note, args, &TABLES[..4], extra, manifest))
    }
}

#[derive(Deserialize)]
pub(crate) struct Report {
    log: PathBuf,
    text: Option<String>,
    pub(crate) provisional: bool,
    pub(crate) damaged: bool,
    pub(crate) tables: PathBuf,
    pub(crate) profile: Option<[PathBuf; 5]>,
    id: String,
    dlc: bool,
    compute: bool,
}

fn grouped(value: &str) -> String {
    let digits = value.trim_start_matches('0');
    if digits.is_empty() {
        return "0".into();
    }
    let mut result = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.char_indices() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            result.push(',');
        }
        result.push(c);
    }
    result
}

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum Inspection {
    Empty {
        warning: Option<String>,
        empty: &'static str,
    },
    Ready {
        warning: Option<String>,
        bad: bool,
        note: String,
        kind: &'static str,
        copies: Vec<&'static str>,
        error: Option<String>,
    },
}

impl Report {
    pub(crate) fn inspect(&self) -> Result<Inspection> {
        static COUNT: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"shaders: ([0-9]+) \(").unwrap());
        static BAD: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?m)^\[RED\] ([0-9]+) file\(s\) could not be read.*$").unwrap()
        });
        let log = self.log.display();
        let contents;
        let text = if let Some(s) = self.text.as_deref() {
            s
        } else {
            let bytes = fs::read(&self.log).with_context(|| format!("Reading {log}"))?;
            let s = String::from_utf8_lossy(&bytes);
            contents = if s.contains('\r') {
                s.replace("\r\n", "\n").replace('\r', "\n")
            } else {
                s.into_owned()
            };
            &contents
        };
        let count = COUNT
            .captures(text)
            .and_then(|m| m.get(1))
            .map(|s| s.as_str());
        let unread = BAD.captures(text);
        let mut note = count
            .map(|n| format!("{} shaders", grouped(n)))
            .unwrap_or_default();
        let mut warning = None;
        if let Some(bad) = &unread {
            ensure!(
                self.provisional || self.damaged,
                "{}; some game files could not be read (each file in {log})",
                &bad[0][6..]
            );
            warning = Some(format!(
                "{}; the app goes without them (each file in {log})",
                &bad[0]
            ));
            note.push_str(&format!(", {} file(s) unreadable", &bad[1]));
        }
        if count == Some("0") {
            return Ok(Inspection::Empty {
                warning,
                empty: "the shader split found no shaders in main or the RomFS: the game keeps them in a form shader_split.py does not read; locate them (docs/agents) and add a reader",
            });
        }
        // A registered profile compares all core tables plus the side
        // tables it owns. Missing side tables are copied beside the package
        // even on mismatch, but a promoted profile takes every table.
        let mut copies = Vec::new();
        let mut error = None;
        let mut kind = "";
        if let Some(profile) = &self.profile {
            let flag = |b| PathBuf::from(if b { "1" } else { "0" });
            let mut args = vec![flag(self.dlc), flag(self.compute), self.tables.clone()];
            args.extend_from_slice(profile);
            for (i, name) in TABLES.iter().enumerate() {
                if i < 3 || profile[i].is_file() {
                    args.push(name.into());
                } else {
                    copies.push(*name);
                }
            }
            match reconcile(&args, text) {
                Ok((promote, rows)) => {
                    kind = promote;
                    if !rows.is_empty() {
                        error = Some(format!(
                            "the split shader tables differ from game profile {}'s:\n{rows}\nEither these game files are not the versions the profile registers, or shader_split.py now reads them differently and the profile's tables were not split again (the split's tables: {})",
                            self.id,
                            self.tables.display()
                        ));
                    }
                }
                Err(e) => {
                    // The warning is emitted before a table read failure.
                    copies.clear();
                    error = Some(format!("{e:#}"));
                }
            }
        }
        if self.profile.is_none() || !kind.is_empty() {
            copies = TABLES.to_vec();
        }
        Ok(Inspection::Ready {
            warning,
            bad: unread.is_some(),
            note,
            kind,
            copies,
            error,
        })
    }
}
