//! GLSLC capture lifecycle and supplemental GLSL stage publication.
//! Read inventories in place using the same rules as the capture reader.
use crate::{capture_plan, regular::regular};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashSet, VecDeque},
    fs,
    io::{self, BufRead, BufReader},
    path::{Path, PathBuf},
};

const OBSERVATION_MAP: &str = "# GLSLC capture: observe submitted shaders\n";

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Request {
    Schedule {
        dirs: Vec<(String, PathBuf)>,
        package: String,
        want: HashSet<String>,
        work: PathBuf,
        logs: PathBuf,
        supplemental: bool,
    },
    Poll {
        cap: PathBuf,
        want: HashSet<String>,
    },
    Finish {
        cap: PathBuf,
        want: HashSet<String>,
        log: PathBuf,
        exited: bool,
        explicit: bool,
    },
    Diagnostic {
        log: PathBuf,
        stopped: Option<(i32, f64)>,
    },
    Supplemental {
        cap: PathBuf,
        folder: PathBuf,
    },
    Record {
        cap: PathBuf,
        reason: String,
    },
    Coverage {
        observed: BTreeSet<String>,
        available: HashSet<String>,
    },
}

// Without a target list, one complete file is enough for reuse, but
// polling must run the full window to allow for additional submissions.
fn count(cap: &Path, want: &HashSet<String>) -> usize {
    let mut done = 0;
    capture_plan::visit("glslc", cap, |name| {
        done += usize::from(want.is_empty() || want.contains(&name));
    });
    done
}

fn schedule(
    dirs: Vec<(String, PathBuf)>,
    package: &str,
    want: &HashSet<String>,
    work: &Path,
    logs: &Path,
    supplemental: bool,
) -> Result<Value> {
    let mut outputs = Vec::new();
    let mut missing = Vec::new();
    for (version, dir) in dirs {
        let output = dir.join("glslc_capture");
        if count(&output, want) < want.len().max(1) {
            missing.push((version, dir));
        }
        outputs.push(output);
    }
    if missing.is_empty() {
        let list = outputs
            .iter()
            .map(|p| p.to_string_lossy())
            .collect::<Vec<_>>()
            .join(", ");
        return Ok(json!({"reuse":format!("reusing the captured run-time shaders: {list}")}));
    }
    if missing.len() != 1 || missing[0].0 != package {
        let other = missing
            .into_iter()
            .map(|(v, _)| v)
            .filter(|v| v != package)
            .collect::<Vec<_>>()
            .join(", ");
        bail!(
            "the run-time shader capture runs the packed version {package}'s code; {other} needs a capture of its own"
        );
    }
    let dir = &missing[0].1;
    let output = dir.join("glslc_capture");
    let run = work.join("tmp/glslc_run");
    let observation = want
        .is_empty()
        .then(|| (run.join("shader_map.tsv"), OBSERVATION_MAP));
    Ok(json!({
        "reuse": null,
        "output": output,
        "partial": dir.join("glslc_capture.partial"),
        "supplemental": supplemental.then(|| dir.join("gl_capture.partial")),
        "run": run, "log": logs.join("glslc_capture.log"),
        "observation": observation,
        "total": (!want.is_empty()).then_some(want.len()),
        "note": format!("booting the game in the Mac host to capture the shaders it compiles at run time → {}", output.display())
    }))
}

// A truncated output still counts as evidence of a capture failure. Only
// an empty run, with no profile requirements or compiler errors, can be
// deferred to the offline split.
fn has_output(cap: &Path) -> bool {
    fs::read_dir(cap).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|e| e.file_name().as_encoded_bytes().ends_with(b".glslc"))
    })
}

fn finish(
    cap: &Path,
    want: &HashSet<String>,
    log: &Path,
    exited: bool,
    explicit: bool,
) -> Result<Value> {
    let mut n = 0;
    let mut extras = Vec::new();
    capture_plan::visit("glslc", cap, |name| {
        n += 1;
        if !want.is_empty() && !want.contains(&name) {
            extras.push(name);
        }
    });
    let complete = !want.is_empty() && n - extras.len() == want.len();
    let stopped = exited && !complete;
    if !explicit && want.is_empty() && n == 0 && !exited && !has_output(cap) {
        let observed = capture_plan::inspect("observed", log)?;
        let n = observed
            .as_array()
            .context("Invalid shader observations")?
            .len();
        if n != 0 {
            return Ok(json!({
                "stopped": false, "error": null, "extra": null, "observed": observed,
                "summary": format!("no run-time outputs captured, {n} submitted shader keys to check against the offline split"),
                "note": "the GLSL/import heuristic can also select a compiler used only on cache misses. The build continues only if the offline split covers every shader observed in this boot. Later gameplay is unverified"
            }));
        }
    }
    if n == 0 || (!want.is_empty() && !complete) {
        let need = if want.is_empty() {
            String::new()
        } else {
            format!(", the profile needs {}", want.len())
        };
        let error = format!(
            "captured only {n} run-time shaders{need} (host output: {})",
            log.display()
        );
        return Ok(json!({"stopped": stopped, "error": error}));
    }
    extras.sort_unstable();
    let extra = (!extras.is_empty()).then(|| {
        format!(
            "[RED] captured files the profile's shader map does not name: {}",
            extras.join(", ")
        )
    });
    Ok(
        json!({"stopped":stopped, "error":null, "extra":extra, "observed":null, "summary":format!("{n} shaders")}),
    )
}

fn supplemental(cap: &Path, folder: &Path) -> Result<Value> {
    let names = capture_plan::scan("stages", cap);
    let n = names.len();
    if n == 0 {
        return Ok(Value::Null);
    }
    let output = folder.join("gl_capture");
    let plural = if n == 1 { "" } else { "s" };
    let note = format!(
        "captured {n} supplemental GLSL shader{plural} during GLSLC boot → {}",
        output.display()
    );
    // Preserve arbitrary file names (including non-UTF-8 leftovers) for
    // the driver's existing interruption-safe cleanup and directory swap.
    let mut remove = Vec::new();
    for entry in fs::read_dir(cap)? {
        let name = entry?.file_name();
        if name
            .to_str()
            .is_none_or(|name| names.binary_search_by(|s| s.as_str().cmp(name)).is_err())
        {
            remove.push(name.into_encoded_bytes());
        }
    }
    Ok(json!({"names":names, "remove":remove, "output":output, "note":note}))
}

fn record(cap: &Path, reason: &str) -> Value {
    let names = capture_plan::scan("stages", cap);
    let text = (!names.is_empty()).then(|| {
        format!("# GLSL shader stages captured {reason} (scripts/build_ipa_from_nsp.py)\n# <key>.vert / <key>.frag, key = sha256(GLSL)[:16]\n{}\n", names.join("\n"))
    });
    json!([names, text])
}

// Read only the requested tail into the result. The host may emit CR,
// LF or CRLF and malformed UTF-8, even in the middle of its last line.
fn diagnostic(log: &Path, stopped: Option<(i32, f64)>) -> Result<Value> {
    let (limit, prefix) = match stopped {
        Some((rc, secs)) => (
            12,
            format!(
                "[RED] the game stopped after {secs:.0} s in the Mac host (exit {rc}): its shaders are incomplete and the app will not get further; "
            ),
        ),
        None => (40, String::new()),
    };
    let mut tail = VecDeque::with_capacity(limit);
    for line in BufReader::new(regular(log)?).split(b'\n') {
        let line = line?;
        let line = line.strip_suffix(b"\r").unwrap_or(&line);
        for row in line.split(|&b| b == b'\r') {
            if tail.len() == limit {
                tail.pop_front();
            }
            tail.push_back(String::from_utf8_lossy(row).into_owned());
        }
    }
    let text = tail.make_contiguous().join("\n");
    Ok(json!(format!(
        "{prefix}---- last lines of {} ----\n{}",
        log.display(),
        text.trim_end_matches('\n')
    )))
}

impl Request {
    pub(crate) fn plan(self) -> Result<Value> {
        match self {
            Self::Schedule {
                dirs,
                package,
                want,
                work,
                logs,
                supplemental,
            } => schedule(dirs, &package, &want, &work, &logs, supplemental),
            Self::Poll { cap, want } => {
                let n = count(&cap, &want);
                Ok(json!([n, !want.is_empty() && n == want.len()]))
            }
            Self::Finish {
                cap,
                want,
                log,
                exited,
                explicit,
            } => finish(&cap, &want, &log, exited, explicit),
            Self::Diagnostic { log, stopped } => {
                // Preserve the driver's ordinary file errors, including a log
                // disappearing between the host callback and the diagnostic.
                diagnostic(&log, stopped).or_else(|err| {
                    if let Some(errno) = err
                        .downcast_ref::<io::Error>()
                        .and_then(io::Error::raw_os_error)
                    {
                        Ok(json!(errno))
                    } else {
                        Err(err)
                    }
                })
            }
            Self::Supplemental { cap, folder } => supplemental(&cap, &folder),
            Self::Record { cap, reason } => Ok(record(&cap, &reason)),
            Self::Coverage {
                observed,
                available,
            } => {
                ensure!(
                    !observed.is_empty(),
                    "no submitted shader keys to validate after the empty GLSLC capture"
                );
                let missing = observed
                    .iter()
                    .filter(|name| !available.contains(*name))
                    .map(String::as_str)
                    .collect::<Vec<_>>();
                ensure!(
                    missing.is_empty(),
                    "no run-time GLSLC outputs and {} observed shaders absent from the offline split: {}",
                    missing.len(),
                    missing.join(", ")
                );
                Ok(json!(format!(
                    "the offline split covers all {} shaders observed during the GLSLC capture boot (later gameplay unverified)",
                    observed.len()
                )))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_runs_need_positive_evidence() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let log = dir.path().join("capture.log");
        fs::write(
            &log,
            "[RED] shader 0000000000000001 is not in the shader map\n",
        )?;
        let mut header = [0; 0x48];
        header[..4].copy_from_slice(&[0x91, 0x68, 0x86, 0x19]);
        header[0x44..].copy_from_slice(&0x48_u32.to_le_bytes());
        let files = ["a.glslc", "b.glslc", "extra.glslc"];

        for mask in 0..16u32 {
            let cap = dir.path().join(mask.to_string());
            fs::create_dir(&cap)?;
            for (i, name) in files.iter().enumerate() {
                if mask & (1 << i) != 0 {
                    fs::write(cap.join(name), header)?;
                }
            }
            if mask & 8 != 0 {
                fs::write(cap.join("pending.glslc"), &header[..0x47])?;
            }
            for state in 0..16u32 {
                let required = state & 3;
                let want = files
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| required & (1 << i) != 0)
                    .map(|(_, name)| name.to_string())
                    .collect::<HashSet<_>>();
                let exited = state & 4 != 0;
                let explicit = state & 8 != 0;
                let ready = required != 0 && required & mask == required;
                let have = (mask & 7) != 0 && (required == 0 || ready);
                let deferred = mask == 0 && state == 0;
                let result = finish(&cap, &want, &log, exited, explicit)?;
                assert_eq!(result["stopped"], exited && !ready);
                assert_eq!(result["error"].is_null(), have || deferred);
                assert_eq!(result["observed"].is_array(), deferred);
                let expected = if required == 0 {
                    mask & 7
                } else {
                    mask & required
                };
                assert_eq!(count(&cap, &want), expected.count_ones() as usize);
            }
        }
        Ok(())
    }
}
