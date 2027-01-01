//! In-process shader split coordination. Keep paths and argument strings
//! distinct for the driver's process hooks. The driver owns live profiles,
//! decoder callbacks, recoverable swaps and the final metadata callback.
#[path = "driver_split_shared.rs"]
mod shared;

use crate::{
    driver_build::{path_list, reply},
    shader_rows,
};
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use shared::{Command, Inspection, Prepare, Proofs, Report};
use std::{
    borrow::Cow,
    ffi::{CStr, c_char},
    path::{Path, PathBuf},
    ptr, slice,
};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Request {
    Begin {
        pkg: PathBuf,
        logs: PathBuf,
        provisional: bool,
        write_tables: Option<bool>,
        decoder: bool,
        damaged: bool,
        dlc: bool,
        compute: bool,
    },
    Proofs(Proofs),
    Command {
        repo: PathBuf,
        #[serde(flatten)]
        job: Prepare,
    },
    Report(Box<Review>),
    Empty {
        message: String,
        unknown: Vec<String>,
    },
}

#[derive(Deserialize)]
pub(crate) struct Review {
    pkg: PathBuf,
    keyed: bool,
    decoder: bool,
    mods: bool,
    play: bool,
    promoted: Option<String>,
    stamps: Vec<(String, PathBuf, Option<String>)>,
    #[serde(flatten)]
    report: Report,
}

fn command(repo: &Path, job: Prepare) -> Result<Value> {
    let Command(plain, message, args, outputs, extra, manifest) = job.plan(path_list)?;
    let tables = job.tmp.join("tables");
    let targets = std::iter::once(job.tmp.join("pkg"))
        .chain(outputs.iter().map(|name| tables.join(name)))
        .collect::<Vec<_>>();
    Ok(json!({
        "plain":plain, "message":message, "manifest":manifest,
        "script":repo.join("dm/gfx/tools/shader_split.py"),
        "args":args, "targets":targets, "extra":extra,
    }))
}

impl Review {
    fn plan(self) -> Result<Value> {
        let inspection = self.report.inspect()?;
        let (warning, bad, note, kind, copies, error) = match inspection {
            Inspection::Empty { warning, empty } => {
                return Ok(json!({"warning":warning,"empty":empty}));
            }
            Inspection::Ready {
                warning,
                bad,
                note,
                kind,
                copies,
                error,
            } => (warning, bad, note, kind, copies, error),
        };

        // Promotion after extraction changes the copy destinations and
        // invalidates every registered profile input used for the first key.
        let generated = self.report.profile.is_none() || !kind.is_empty();
        let copies = copies
            .into_iter()
            .map(|name| {
                let dest = (!generated).then(|| self.pkg.with_file_name(name));
                (self.report.tables.join(name), name, dest)
            })
            .collect::<Vec<_>>();
        let metadata = (self.keyed && error.is_none()).then(|| {
            json!({
                "provisional":self.report.provisional || !kind.is_empty(),
                "write_tables":generated, "allow_damaged":self.report.damaged,
                "oodle":self.decoder, "unreadable":bad,
                "has_mods":self.mods, "has_glslc_play":self.play,
            })
        });
        // A proof from before reuse remains valid on a rebuild even when
        // that rebuild no longer compares its now-generated tables.
        let promote = if kind.is_empty() {
            self.promoted.as_deref()
        } else {
            Some(kind)
        };
        let stamps = self
            .stamps
            .into_iter()
            .map(|(name, path, text)| {
                (
                    path,
                    text.filter(|s| Some(name.as_str()) == promote && !s.is_empty()),
                )
            })
            .collect::<Vec<_>>();
        Ok(json!({
            "warning":warning,"kind":kind,"copies":copies,"error":error,
            "note":note,"metadata":metadata,"stamps":stamps,
        }))
    }
}

impl Request {
    pub(crate) fn plan(self) -> Result<Value> {
        match self {
            Self::Begin {
                pkg,
                logs,
                provisional,
                write_tables,
                decoder,
                damaged,
                dlc,
                compute,
            } => {
                ensure!(pkg.file_name().is_some(), "Missing shader package name");
                let tmp = pkg.with_added_extension("partial");
                let write = write_tables.unwrap_or(provisional);
                Ok(json!({
                    "base":{"write_tables":write, "allow_damaged":damaged, "oodle":decoder},
                    "proof":!write && (dlc || compute),
                    "capabilities":{"dlc":dlc,"compute":compute},
                    "host":"building the Mac host for the game's own decoder",
                    "key":pkg.with_added_extension("key"),
                    "output":pkg.with_added_extension("outputs.key"),
                    "tmp":tmp,"staged":tmp.join("pkg"),"tables":tmp.join("tables"),
                    "log":logs.join("shader_split.log"),
                }))
            }
            Self::Proofs(job) => Ok(serde_json::to_value(job.plan())?),
            Self::Command { repo, job } => command(&repo, job),
            Self::Report(job) => job.plan().map_err(|error| anyhow::anyhow!("{error:#}")),
            Self::Empty {
                mut message,
                unknown,
            } => {
                if !unknown.is_empty() {
                    message.push_str("\nThe largest files of no common media format, by first four bytes and extension:");
                    for row in unknown {
                        message.push('\n');
                        message.push_str(&row);
                    }
                }
                Ok(Value::String(message))
            }
        }
    }
}

/// Compare shader tables in the calling process. Keep the potentially large
/// raw bytes out of JSON and borrow them for this call only.
///
/// # Safety
/// The caller keeps the NUL-terminated JSON argument list and the buffer
/// of len bytes alive and immutable until return. Release a non-null reply
/// exactly once with feo_driver_build_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_driver_shader_rows(
    args: *const c_char,
    bytes: *const u8,
    len: usize,
) -> *mut c_char {
    if args.is_null() || bytes.is_null() || len > isize::MAX as usize {
        return ptr::null_mut();
    }
    // SAFETY: ctypes holds the request and both byte strings throughout.
    let args = unsafe { CStr::from_ptr(args) }.to_bytes();
    let bytes = unsafe { slice::from_raw_parts(bytes, len) };
    reply(|| {
        let names: Vec<PathBuf> = serde_json::from_slice(args)?;
        let output = shader_rows::evaluate(&names, || Ok(Cow::Borrowed(bytes)))
            .map_err(|e| anyhow::anyhow!("{e:#}"))?;
        Ok(serde_json::to_value(output)?)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(request: Value) -> Result<Value> {
        serde_json::from_value::<Request>(request)?.plan()
    }

    #[test]
    fn command_arguments_preserve_path_boundaries() -> Result<()> {
        let tree = tempfile::tempdir()?;
        for index in 0..256 {
            let tmp = tree.path().join(format!("split {index}, 🦀.partial"));
            let flag = |bit| index & bit != 0;
            let list = |bit, name| {
                if flag(bit) {
                    vec![format!("/{name} {index},\"\\\n漢")]
                } else {
                    vec![]
                }
            };
            let (siblings, mods, dlc, play) = (
                list(1, "sib"),
                list(2, "mod"),
                list(4, "dlc"),
                list(8, "play"),
            );
            let command = plan(json!({
                "op":"command","repo":tree.path(),"tmp":tmp,
                "roms":[tree.path().join("empty/RomFS")],"mains":["main"],
                "siblings":siblings,"mods":mods,"dlc":dlc,"play":play,
                "provisional":flag(16),"decoder":flag(32),"nro":flag(64),"capture":flag(128),
                "experimental":true,
            }))?;
            assert_eq!(command["plain"], index == 0);
            assert_eq!(command["message"].is_null(), index == 0);
            assert_eq!(
                command["script"],
                json!(tree.path().join("dm/gfx/tools/shader_split.py"))
            );
            let args = command["args"].as_array().unwrap();
            assert_eq!(args[0], "--json-paths");
            let mut at = 1;
            for (name, paths) in [("--sibling-roms", &siblings), ("--mods", &mods)] {
                if !paths.is_empty() {
                    assert_eq!(args[at], name);
                    assert_eq!(
                        serde_json::from_str::<Vec<String>>(args[at + 1].as_str().unwrap())?,
                        *paths
                    );
                    at += 2;
                }
            }
            assert_eq!(args.len(), at + 2);
            assert_eq!(args[at + 1], r#"["main"]"#);
            let targets = command["targets"].as_array().unwrap();
            assert_eq!(targets.len(), 5);
            assert_eq!(targets[0], json!(tmp.join("pkg")));
            assert_eq!(targets[4], json!(tmp.join("tables/pso_pairs.tsv")));
            let extra = command["extra"].as_array().unwrap();
            assert_eq!(
                extra.len(),
                usize::from(!dlc.is_empty() || !play.is_empty()) + usize::from(!play.is_empty())
            );
            if !extra.is_empty() {
                assert_eq!(
                    serde_json::from_str::<Vec<String>>(extra[0].as_str().unwrap())?,
                    dlc
                );
            }
            assert_eq!(command["manifest"].is_null(), play.is_empty());
            if !play.is_empty() {
                assert_eq!(extra[1], json!(tmp.join("glslc_play.json")));
                assert_eq!(command["manifest"][0], extra[1]);
                assert_eq!(
                    serde_json::from_str::<Vec<String>>(command["manifest"][1].as_str().unwrap())?,
                    play
                );
            }
        }
        Ok(())
    }

    #[test]
    fn stamps_and_metadata_follow_the_selected_proof() -> Result<()> {
        let tree = tempfile::tempdir()?;
        for index in 0..256 {
            let flag = |bit| index & bit != 0;
            let pkg = tree.path().join(format!("漢 {index}.pkg"));
            let input = format!("proof-{index}");
            let paths =
                ["dlc", "compute"].map(|kind| pkg.with_added_extension(format!("{kind}.key")));
            for (n, path) in paths.iter().enumerate() {
                std::fs::write(
                    path,
                    if flag(4 << n) {
                        format!("{input}\r\nverified\n")
                    } else {
                        "stale\n".to_owned()
                    },
                )?;
            }
            let stamps =
                plan(json!({"op":"proofs","pkg":pkg,"key":input,"dlc":flag(1),"compute":flag(2)}))?;
            let kind = if flag(1) && flag(4) {
                Some("dlc")
            } else if flag(2) && flag(8) {
                Some("compute")
            } else {
                None
            };
            assert_eq!(stamps[0], json!(kind));
            let mut text = format!("shaders: {} (synthetic)", 1000 + index);
            if flag(16) {
                text.push_str("\n[RED] 2 file(s) could not be read");
            }
            let report = plan(json!({
                "op":"report","pkg":pkg,"keyed":flag(32),"decoder":flag(64),
                "mods":flag(128),"play":flag(1),"promoted":stamps[0],"stamps":stamps[1],
                "log":"unused.log","text":text,"tables":tree.path(),"profile":null,
                "provisional":true,"damaged":false,"id":"sample","dlc":flag(1),"compute":flag(2),
            }))?;
            for (n, name) in ["dlc", "compute"].iter().enumerate() {
                assert_eq!(report["stamps"][n][0], json!(paths[n]));
                assert_eq!(report["stamps"][n][1].is_null(), kind != Some(*name));
            }
            assert_eq!(report["copies"].as_array().unwrap().len(), 5);
            assert_eq!(report["metadata"].is_null(), !flag(32));
            if flag(32) {
                let metadata = &report["metadata"];
                assert_eq!(metadata["unreadable"], flag(16));
                assert_eq!(metadata["oodle"], flag(64));
                assert_eq!(metadata["has_mods"], flag(128));
                assert_eq!(metadata["has_glslc_play"], flag(1));
            }
        }
        Ok(())
    }
}
