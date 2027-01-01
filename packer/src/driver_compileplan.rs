//! Mac shader diagnostics and compiler inputs. Only counts and bounded
//! previews cross the bridge, never the selected shader list.
use crate::driver_lib::grouped;
use anyhow::{Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{fmt::Write, path::PathBuf};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Request {
    Selection {
        profile: String,
        selected: u64,
        counts: [u64; 6],
    },
    Toolchain,
    Metal {
        code: i32,
        stdout: String,
        stderr: String,
    },
    Regressions {
        chain: String,
        logs: PathBuf,
        report: (String, u64, String),
    },
}

fn selection(profile: &str, selected: u64, counts: [u64; 6]) -> Result<String> {
    let [known, listed, used, missing, gameplay, mods] = counts;
    ensure!(
        selected != 0,
        "none of the {} shaders in {profile} is in this version's shader map: build the whole map, without --seen-shaders",
        grouped(listed)
    );
    let mut line = format!(
        "partial shader library: {} of {} shaders ({} from the profile's playtests",
        grouped(selected),
        grouped(known),
        grouped(used)
    );
    for (n, source) in [
        (missing, "that earlier runs reported missing"),
        (gameplay, "from gameplay captures"),
        (mods, "from mods"),
    ] {
        if n != 0 {
            write!(line, ", {} {source}", grouped(n))?;
        }
    }
    line.push_str("); the rest will not draw, so areas the list does not cover draw incomplete until this script runs again");
    Ok(line)
}

fn metal(code: i32, stdout: &str, stderr: &str) -> Result<Value> {
    // Match Python str.strip(), including ASCII information separators.
    let space = |c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c);
    let note = stdout.trim_matches(space);
    if code == 0 {
        return Ok(json!(note));
    }
    let text = if note.is_empty() {
        stderr.trim_matches(space)
    } else {
        note
    };
    if text.is_empty() {
        bail!("own_compilers.py --check-metal exit code {code}");
    }
    bail!(
        "{}",
        text.strip_prefix("[RED] ").unwrap_or(text).replace(
            "set DM_ALLOW_OTHER_METAL=1 (the NSP script's --allow-other-metal)",
            "ALLOW_OTHER_METAL = True (--allow-other-metal)"
        )
    );
}

impl Request {
    pub(crate) fn plan(self) -> Result<Value> {
        match self {
            Self::Selection {
                profile,
                selected,
                counts,
            } => Ok(json!(selection(&profile, selected, counts)?)),
            // The driver resolves spirv-cross on its own PATH. Preserve the
            // order and tag of each fingerprint input, including SDK build.
            Self::Toolchain => Ok(json!([
                ["cmd", ["xcodebuild", "-version"]],
                ["files", null],
                ["tool", ["xcrun", "-sdk", "macosx", "metal", "--version"]],
                ["tool", ["xcrun", "-sdk", "macosx", "metallib", "--version"]],
                ["tool", ["xcrun", "-sdk", "macosx", "--show-sdk-version"]],
                [
                    "tool",
                    ["xcrun", "-sdk", "macosx", "--show-sdk-build-version"]
                ]
            ])),
            Self::Metal {
                code,
                stdout,
                stderr,
            } => metal(code, &stdout, &stderr),
            Self::Regressions {
                chain,
                logs,
                report: (previous, count, mut preview),
            } => {
                let path = logs.join("shader_regressions.log");
                let log = path.display();
                if count > 10 {
                    write!(preview, "\n... {} more in {log}", count - 10)?;
                }
                let cause = format!(
                    "{count} shaders that translated in {previous} fail in b-{chain}: a change to the translation chain broke them"
                );
                // Both variants follow the progress preview. Resolve the
                // live override after that callback, as in the pinned driver.
                Ok(json!([
                    preview,
                    format!("[RED] {cause}; going on (ALLOW_SHADER_REGRESSIONS)"),
                    format!(
                        "{cause} (list: {log}). Please report it at https://github.com/seedds/nxnative/issues with that list; ALLOW_SHADER_REGRESSIONS = True (--allow-shader-regressions) packs the app without those shaders"
                    )
                ]))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_messages_distinguish_missing_played_and_modded() -> Result<()> {
        for i in 0..256_u64 {
            let counts = [125001, 1000 + i, i, i & 1, i & 2, i & 4];
            let line = selection("fixture", i + 1, counts)?;
            assert!(line.starts_with(&format!(
                "partial shader library: {} of 125,001 shaders ({i} ",
                i + 1
            )));
            assert_eq!(line.contains("earlier runs"), i & 1 != 0);
            assert_eq!(line.contains("gameplay captures"), i & 2 != 0);
            assert_eq!(line.contains("from mods"), i & 4 != 0);
            let err = selection("fixture", 0, counts).unwrap_err().to_string();
            assert!(err.starts_with(&format!("none of the 1,{i:03} shaders in fixture")));
        }
        Ok(())
    }

    #[test]
    fn compiler_notes_and_failures_keep_precedence() -> Result<()> {
        for i in 1..=256 {
            let message = format!("tool {i} ü");
            assert_eq!(
                metal(0, &format!("\u{1f}{message}\u{2003}"), "other")?,
                message
            );
            let source = format!(
                "[RED] {message} set DM_ALLOW_OTHER_METAL=1 (the NSP script's --allow-other-metal)"
            );
            let error = format!("{message} ALLOW_OTHER_METAL = True (--allow-other-metal)");
            for (stdout, stderr) in [(source.as_str(), "unused"), (" \n", source.as_str())] {
                assert_eq!(metal(i, stdout, stderr).unwrap_err().to_string(), error);
            }
            assert_eq!(
                metal(-i, "", "").unwrap_err().to_string(),
                format!("own_compilers.py --check-metal exit code -{i}")
            );
        }
        Ok(())
    }

    #[test]
    fn reports_preview_only_the_first_ten_and_keep_the_log_path() -> Result<()> {
        for i in 1..=256 {
            let response = Request::Regressions {
                chain: format!("chain-{i}"),
                logs: format!("logs {i}").into(),
                report: (format!("prev-{i}"), i, "first".into()),
            }
            .plan()?;
            let path = format!("logs {i}/shader_regressions.log");
            assert_eq!(
                response[0],
                if i <= 10 {
                    "first".to_string()
                } else {
                    format!("first\n... {} more in {path}", i - 10)
                }
            );
            assert!(response[1].as_str().unwrap().starts_with(&format!(
                "[RED] {i} shaders that translated in prev-{i} fail in b-chain-{i}"
            )));
            assert!(
                response[2]
                    .as_str()
                    .unwrap()
                    .contains(&format!("(list: {path})"))
            );
        }
        Ok(())
    }

    fn library(job: Value) -> Result<Value> {
        crate::driver_lib::Session::default()
            .request(serde_json::from_value(job)?, |_: ()| unreachable!())
    }

    #[test]
    fn nvn_watch_and_cleanup_follow_the_initial_library_plan() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        for i in 0..256 {
            let sh = tmp.path().join(format!("round {i}"));
            let chain = format!("{i:012x}");
            let partial = i % 2 == 0;
            let mut state = library(json!({
                "op":"nvn","sh":sh,"chain":chain,"partial":partial,
                "key":format!("inputs {i}"),"xlate":"translate","other_metal":i%3==0
            }))?;
            let env = state.as_object_mut().unwrap().remove("env").unwrap();
            let progress = sh.join("progress.json");
            assert_eq!(env["DMSH_PROGRESS"], json!(progress));
            assert_eq!(state["phase"], "inspect");
            state["op"] = json!("advance");
            let reply = serde_json::from_value::<crate::driver_nvn::Request>(state)?.plan()?;
            assert_eq!(reply[0], "compiled");
            let operations = reply[1].as_array().unwrap();
            assert_eq!(operations[0][0], "compile");
            let job = &operations[0][1];
            assert_eq!(job["watch"], json!(progress));
            if partial {
                assert_eq!(
                    job["clear"],
                    json!([sh.join("partial/key"), sh.join("partial"), progress])
                );
                assert_eq!(job["image"], Value::Null);
                assert_eq!(operations.len(), 1);
            } else {
                assert_eq!(
                    job["clear"],
                    json!([sh.join(format!("mac-b-{chain}.key")), progress])
                );
                assert_eq!(job["image"], json!(sh.join(format!("cache/b-{chain}"))));
                assert_eq!(operations[1], json!(["tables", null]));
            }
            assert!(!sh.exists());
        }
        Ok(())
    }

    #[test]
    fn only_new_layer_translations_schedule_cleanup() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        for i in 0..256 {
            let api = if i & 1 == 0 { "vk" } else { "gl" };
            let out = tmp.path().join(format!("layer {i}"));
            let folder = out.join(api);
            let key = format!("round {i}");
            let stamp = out.join(format!("{api}.key"));
            let log = out.join(format!("{api}_shaders.log"));
            std::fs::create_dir_all(&folder)?;
            for (bit, ext) in [(2, "tsv"), (4, "metallib")] {
                if i & bit != 0 {
                    std::fs::write(folder.join(format!("{api}_shaders.{ext}")), b"test")?;
                }
            }
            if i & 8 != 0 {
                std::fs::write(&stamp, format!("{key}\nnote\n"))?;
            }
            let mut query = json!({"op":"layer","finish":false,"input":{
                "api":api,"name":api,"out":out,"key":key,"from_seed":false,"logs":out
            }});
            let legacy = library(query.clone())?;
            query["schedule"] = json!(true);
            let reply = library(query)?;
            assert_eq!(legacy[0], reply[0]);
            assert_eq!(legacy[1], json!(log));
            assert_eq!(legacy[2], reply[1]);
            if i & 14 == 14 {
                assert_eq!(reply, json!([stamp, "note", null]));
            } else {
                assert_eq!(
                    reply,
                    json!([stamp,null,{"step":"translating","clear":[stamp,folder],"log":log}])
                );
            }
            assert_eq!(stamp.is_file(), i & 8 != 0);
            assert!(folder.is_dir());
        }
        Ok(())
    }
}
