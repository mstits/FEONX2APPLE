//! Shared Mac shader-capture setup and completion. The driver keeps the
//! process handles, live profile, RomFS provider and interruption-safe swaps.
//! Only environment additions cross the bridge, never the caller's environment.
use anyhow::{Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{fs, path::PathBuf};

#[derive(Deserialize)]
pub(crate) struct Glslc {
    output: PathBuf,
    partial: PathBuf,
    run: PathBuf,
    log: PathBuf,
    supplemental: Option<PathBuf>,
    observation: Option<(PathBuf, String)>,
    total: Option<usize>,
    note: String,
}

#[derive(Deserialize)]
pub(crate) struct Sources {
    api: String,
    env: String,
    what: String,
    folder: PathBuf,
    logs: PathBuf,
    required: usize,
    complete: bool,
    python: String,
    msl: Option<String>,
    aoc: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Request {
    Boot {
        host: String,
        patched: String,
        group: bool,
    },
    Glslc {
        work: PathBuf,
        plan: Box<Glslc>,
        route: Option<(String, String)>,
        keys: String,
    },
    Sources {
        work: PathBuf,
        repo: PathBuf,
        spec: Box<Sources>,
    },
    Renderer {
        code: i32,
        stdout: String,
        stderr: String,
    },
    Poll {
        required: usize,
        done: usize,
        elapsed: f64,
        compiler: Option<PathBuf>,
    },
    Finish {
        required: usize,
        count: usize,
        matched: usize,
        table: String,
        log: PathBuf,
        pending: bool,
        exited: bool,
    },
}

fn glslc(work: PathBuf, plan: Glslc, route: Option<(String, String)>, defaults: String) -> Value {
    let mut env = json!({
        "DM_GLSLC_CAPTURE": plan.partial, "DM_SAVE": plan.run.join("save"),
        "DM_TEMP": plan.run.join("temp"), "DM_MSL_DIR": plan.run.join("msl"),
        "DM_KEYS": defaults,
    });
    // Keep seconds as decimal text. Python's duration accepts Unicode decimal
    // digits and integers larger than a machine word.
    let seconds = if let Some((seconds, inputs)) = route {
        let (keys, keyboard) = inputs.split_once('\t').unwrap_or((&inputs, ""));
        if seconds == "0" || keys.is_empty() {
            return json!({"error":"glslc_capture_route needs seconds, DM_KEYS and optional keyboard text in separate columns"});
        }
        env["DM_KEYS"] = json!(keys);
        if !keyboard.is_empty() {
            env["DM_KBD"] = json!(keyboard);
        }
        Some(seconds)
    } else {
        None
    };
    let mut remove = vec![&plan.partial, &plan.run];
    let mut create = Vec::new();
    if let Some(extra) = &plan.supplemental {
        remove.push(extra);
        create.push(extra.clone());
        env["DM_GL_CAPTURE"] = json!(extra);
    }
    create.extend([plan.run.join("save"), plan.run.join("temp")]);
    json!({
        "host": work.join("tools/dmhost"), "partial": plan.partial, "output": plan.output,
        "run": plan.run, "log": plan.log, "supplemental": plan.supplemental,
        "remove": remove, "create": create, "observation": plan.observation,
        "env": env, "seconds": seconds, "total": plan.total, "note": plan.note,
        "renderer": null, "map": true, "options": {},
    })
}

fn sources(work: PathBuf, repo: PathBuf, spec: Sources) -> Result<Value> {
    let api = spec.api;
    ensure!(
        matches!(api.as_str(), "gl" | "vk"),
        "Unknown shader capture API {api}"
    );
    let output = spec.folder.join(format!("{api}_capture"));
    if spec.required != 0 && spec.complete {
        return Ok(
            json!({"reuse":format!("reusing the captured run-time shaders: {}",output.display()), "output":output}),
        );
    }
    let cap = spec.folder.join(format!("{api}_capture.partial"));
    let run = work.join(format!("tmp/{api}_run"));
    let mut env = json!({
        "DM_SAVE": run.join("save"), "DM_TEMP": run.join("temp"),
        "DM_MSL_DIR": run.join("msl"), (spec.env): cap,
    });
    if let Some(msl) = &spec.msl {
        env["DM_MSL_DIR"] = json!(msl);
    }
    if let Some(aoc) = spec.aoc {
        env["DM_AOC_DIR"] = json!(aoc);
    }
    let renderer = (api == "gl").then(|| {
        let tools = repo.join("dm/gfx/tools");
        env["DM_GL_CAPTURE_COMPILER"] = json!(tools.join("gl_shaders.py"));
        env["DM_GL_CAPTURE_PYTHON"] = json!(spec.python);
        json!({"prefix":[spec.python, tools.join("idtech4_programs.py"), spec.folder.join("ExeFS/main")],
            "job":run.join("renderprogs.job")})
    });
    Ok(json!({
        "host": work.join("tools/dmhost"), "partial": cap, "output": output,
        "run": run, "log": spec.logs.join(format!("{api}_capture.log")), "supplemental": null,
        "remove": [&cap, &run], "create": [cap, run.join("save"), run.join("temp"), run.join("msl")],
        "env": env, "renderer": renderer, "map": spec.msl.is_some(), "observation": null,
        "options": {"group": api == "gl"},
        "total": (spec.required > 0).then_some(spec.required),
        "note": format!("booting the game in the Mac host to capture the {} at run time → {}",spec.what,output.display()),
    }))
}

fn renderer(code: i32, stdout: String, stderr: String) -> Result<Value> {
    // Python str.strip also treats ASCII information separators as spaces.
    let whitespace = |c: char| c.is_whitespace() || matches!(c, '\x1c'..='\x1f');
    match code {
        0 => Ok(json!(format!(
            "id Tech 4 render programs: {}",
            stdout.trim_matches(whitespace)
        ))),
        1 => Ok(Value::Null),
        _ => {
            let both = stdout + &stderr;
            let text = both.trim_matches(whitespace);
            let start = text.char_indices().rev().nth(399).map_or(0, |(at, _)| at);
            bail!("idtech4_programs.py failed: {}", &text[start..])
        }
    }
}

impl Request {
    pub(crate) fn plan(self) -> Result<Value> {
        match self {
            Self::Boot {
                host,
                patched,
                group,
            } => {
                // The grouped compiler owns shutdown for all descendants.
                // Only a single host uses the local SIGTERM grace period.
                Ok(json!([[host, patched], 0.25, (!group).then_some(5)]))
            }
            Self::Glslc {
                work,
                plan,
                route,
                keys,
            } => Ok(glslc(work, *plan, route, keys)),
            Self::Sources { work, repo, spec } => sources(work, repo, *spec),
            Self::Renderer {
                code,
                stdout,
                stderr,
            } => renderer(code, stdout, stderr),
            Self::Poll {
                required,
                done,
                elapsed,
                compiler,
            } => {
                // Listed inputs finish immediately. Unlisted GL inputs must
                // also wait for every compiler job to leave the directory.
                let complete = if required > 0 {
                    done == required
                } else {
                    done > 0
                        && elapsed > 20.0
                        && !compiler.is_some_and(|cap| {
                            fs::read_dir(cap).is_ok_and(|entries| {
                                entries.flatten().any(|entry| {
                                    entry.file_name().as_encoded_bytes().ends_with(b".tmp")
                                })
                            })
                        })
                };
                Ok(json!(complete))
            }
            Self::Finish {
                required,
                count,
                matched,
                table,
                log,
                pending,
                exited,
            } => {
                if pending && required == 0 {
                    bail!(
                        "GL capture stopped during shader compilation (host output: {})",
                        log.display()
                    );
                }
                let complete = required != 0 && matched == required;
                let need = if required == 0 {
                    String::new()
                } else {
                    format!(", the profile needs {required}")
                };
                let error = (count == 0 || required != matched).then(|| {
                    format!(
                        "captured only {count} run-time shaders{need} (host output: {})",
                        log.display()
                    )
                });
                let extra = (complete && count > required).then(|| {
                    format!(
                        "[RED] captured shaders the profile's {table} does not list: {}",
                        count - required
                    )
                });
                Ok(
                    json!({"stopped": exited && !complete, "error": error, "extra": extra,
                    "observed": null, "summary": format!("{count} shaders")}),
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(value: Value) -> Result<Value> {
        serde_json::from_value::<Request>(value)?.plan()
    }

    #[test]
    fn lifecycle_and_routes() -> Result<()> {
        for i in 0..256 {
            let host = format!("work λ {i}/tools/dmhost");
            let patched = format!("work λ {i}/patched");
            let group = i % 2 == 0;
            let boot = plan(json!({"op":"boot", "host":host, "patched":patched, "group":group}))?;
            assert_eq!(boot[0], json!([host, patched]));
            assert_eq!(boot[1], 0.25);
            assert_eq!(boot[2].is_null(), group);
            if !group {
                assert_eq!(boot[2], 5);
            }

            let extra = (i & 1 != 0).then_some("d/gl_capture.partial");
            let keys = format!("start-{i}");
            let keyboard = format!("λ {i}\tcolumn");
            let route = match i % 5 {
                0 => Value::Null,
                1 => json!(["0", keys]),
                2 => json!(["42", "\tno keys"]),
                3 => json!([i.to_string(), keys]),
                _ => json!([i.to_string(), format!("{keys}\t{keyboard}")]),
            };
            let config = plan(json!({
                "op":"glslc", "work":format!("work λ {i}"), "keys":"defaults", "route":route,
                "plan": {"output":"d/glslc_capture", "partial":"d/glslc_capture.partial",
                    "run":"work/run", "log":"logs/host", "supplemental":extra,
                    "total": (i > 0).then_some(i), "note":"starting"}
            }))?;
            if matches!(i % 5, 1 | 2) {
                assert!(
                    config["error"]
                        .as_str()
                        .unwrap()
                        .starts_with("glslc_capture_route needs")
                );
                continue;
            }
            assert_eq!(config["host"], host);
            assert_eq!(config["seconds"].is_null(), i % 5 == 0);
            assert_eq!(
                config["env"]["DM_KEYS"],
                if i % 5 == 0 { "defaults" } else { &keys }
            );
            assert_eq!(config["env"]["DM_GL_CAPTURE"], json!(extra));
            assert_eq!(
                config["env"]["DM_KBD"],
                json!((i % 5 == 4).then_some(keyboard))
            );
            assert_eq!(
                config["create"].as_array().unwrap().len(),
                2 + usize::from(extra.is_some())
            );
        }
        Ok(())
    }

    #[test]
    fn source_setup_and_compiler_results() -> Result<()> {
        for i in 0..256 {
            let api = if i & 1 != 0 { "gl" } else { "vk" };
            let folder = format!("current/{i}");
            let required = i % 7;
            let complete = i % 3 == 0;
            let msl = (i & 2 != 0).then_some("existing library");
            let aoc = (i & 4 != 0).then_some("extra");
            let key = format!("DM_{}_CAPTURE", api.to_uppercase());
            let p = plan(
                json!({"op":"sources", "work":"build", "repo":"repo", "spec":{
                    "api":api, "env":key, "what":"fixtures", "folder":folder, "logs":"logs",
                    "required":required, "complete":complete, "python":"python", "msl":msl,"aoc":aoc
                }}),
            )?;
            assert_eq!(p["output"], format!("{folder}/{api}_capture"));
            if complete && required != 0 {
                assert!(p.get("reuse").is_some() && p.get("remove").is_none());
            } else {
                assert_eq!(p["env"][key], format!("{folder}/{api}_capture.partial"));
                assert_eq!(p["options"]["group"], api == "gl");
                assert_eq!(p["map"], msl.is_some());
                assert_eq!(p["env"]["DM_AOC_DIR"], json!(aoc));
                assert_eq!(p["renderer"].is_null(), api == "vk");
                assert_eq!(p["create"].as_array().unwrap().len(), 4);
            }
            let line = "λ".repeat(265 + i);
            let code = i % 4;
            let result = renderer(code as i32, format!(" \x1f{line}"), "尾\n".into());
            match code {
                0 => assert_eq!(result?, format!("id Tech 4 render programs: {line}")),
                1 => assert_eq!(result?, Value::Null),
                _ => assert_eq!(
                    result.unwrap_err().to_string(),
                    format!(
                        "idtech4_programs.py failed: {}尾",
                        "λ".repeat((265 + i).min(399))
                    )
                ),
            }
        }
        Ok(())
    }

    #[test]
    fn polling_and_publication() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::write(dir.path().join("compiler.tmp"), b"")?;
        for i in 0..256 {
            let required = i % 5;
            let count = (i / 2) % 7;
            let matched = count.min(required);
            let done = if required == 0 { count } else { matched };
            let elapsed = 20.0 + ((i % 3) as f64 - 1.0) / 4.0;
            let pending = i & 1 == 0;
            let exited = i & 2 != 0;
            let poll = plan(json!({"op":"poll", "required":required, "done":done,
                "elapsed":elapsed, "compiler":pending.then_some(dir.path())}))?;
            let listed = required > 0 && count >= required;
            assert_eq!(
                poll,
                listed || (required == 0 && count > 0 && !pending && elapsed > 20.0)
            );
            let result = plan(
                json!({"op":"finish","required":required,"count":count,"matched":matched,
                "table":"gl_capture.tsv","log":"build/log","exited":exited,"pending":pending}),
            );
            if pending && required == 0 {
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("during shader compilation")
                );
            } else {
                let result = result?;
                assert_eq!(result["stopped"], exited && !listed);
                assert_eq!(result["error"].is_string(), count == 0 || count < required);
                assert_eq!(result["extra"].is_string(), listed && count > required);
            }
        }
        Ok(())
    }
}
