//! Decisions for provisional heap and address-region checks. The driver
//! supplies profile_guess observations and applies ordered edits atomically.
use anyhow::{Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, sync::LazyLock};

const HEAP: &str = "# heap check: ";
const REGIONS: &str = "# address regions: ";
const CAP_REASON: &str = "from the address region check";
const MAIN: &str = ">>> nnMain";
const OOM: &str = "SetHeapSize OOM";
const EARLY: &str = "the host stopped before";
const TIMEOUT: &str = "no nnMain within";

type Signal = (String, (String, String));

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct History {
    outcomes: Vec<String>,
    keys: Vec<String>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Request {
    Rewrite {
        patched: PathBuf,
    },
    Cache {
        lines: Vec<String>,
        rid: Option<String>,
        mac_only: bool,
    },
    Setup {
        heap: bool,
        work: PathBuf,
        logs: PathBuf,
        romfs: String,
        map: String,
        alias: Option<String>,
        aoc: Option<String>,
        limit: u64,
        window: u64,
    },
    Poll {
        heap: bool,
        log: PathBuf,
        started: Option<f64>,
        now: f64,
        window: f64,
    },
    Heap {
        text: String,
        rc: Option<i32>,
        #[serde(default)]
        history: History,
        rounds: usize,
        signals: Vec<(String, (String, String), String)>,
        depth: Vec<Signal>,
    },
    Invalidate {
        lines: Vec<String>,
    },
    HeapStamp {
        profile: String,
        day: String,
        history: History,
        log: String,
        tail: Option<String>,
    },
    Region {
        ran: String,
        rc: Option<i32>,
        rows: bool,
        checked: bool,
        current: u64,
    },
    Cap {
        current: u64,
        need: Option<u64>,
        path: String,
    },
    RegionStamp {
        profile: String,
        day: String,
        rid: String,
        mac_stamp: bool,
        empty: Option<String>,
        found: Vec<(bool, String)>,
    },
}

fn incomplete(outcome: &str) -> bool {
    outcome.contains(EARLY) || outcome.contains(TIMEOUT)
}

fn heap_seen(line: &str) -> bool {
    line.starts_with(HEAP) && !incomplete(line)
}

fn cache(lines: &[String], rid: Option<String>, mac_only: bool) -> Value {
    let regions = rid.is_some_and(|id| {
        let both = format!("(rewrite {id})");
        let mac = format!("(rewrite {id}, Mac only)");
        lines.iter().any(|line| {
            line.starts_with(REGIONS)
                && (line.ends_with(&both) || (mac_only && line.ends_with(&mac)))
        })
    });
    let prefix = format!("# {CAP_REASON}");
    let cap = lines
        .array_windows::<2>()
        .any(|[why, key]| why.starts_with(&prefix) && key.starts_with("stdalloc_cap\t"));
    json!({"heap":lines.iter().any(|line| heap_seen(line)), "regions":regions, "cap":cap})
}

// Poll on the Rust side so a growing host log is never serialized on
// every tick. A temporarily unavailable log does not end the observation.
fn poll(heap: bool, log: PathBuf, started: Option<f64>, now: f64, window: f64) -> Value {
    let Ok(bytes) = fs::read(log) else {
        return json!([false, started]);
    };
    let text = String::from_utf8_lossy(&bytes);
    if heap && (text.contains(OOM) || text.contains("[mem] heap ")) {
        return json!([true, started]);
    }
    let started = started.or_else(|| text.contains(MAIN).then_some(now));
    json!([started.is_some_and(|t| now - t > window), started])
}

fn stopped(rc: i32, reached: bool) -> String {
    let when = if reached {
        "the end of the check window"
    } else {
        "nnMain"
    };
    format!("{EARLY} {when} (exit {rc})")
}

fn outcome(text: &str, rc: Option<i32>) -> (String, bool) {
    static HEAP_SIZE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\[mem\] heap ([0-9.]+ GB)").unwrap());
    static POOL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\[mem\] SetHeapSize \S+ > app pool \S+ less used memory").unwrap()
    });
    let reached = text.contains(MAIN);
    let size = HEAP_SIZE.captures(text);
    let oom = text.contains(OOM);
    let how = if oom {
        "the heap request did not fit".to_owned()
    } else if POOL.is_match(text) {
        "the heap did not fit the app pool less used memory".to_owned()
    } else if let Some(size) = &size {
        format!("heap {}", &size[1])
    } else if let Some(rc) = rc {
        stopped(rc, reached)
    } else if reached {
        "no heap set".to_owned()
    } else {
        format!("{TIMEOUT} the time limit")
    };
    (how, !oom && !reached && size.is_none())
}

// The order of the first observation of each key is visible in the stamp.
fn heap_round(
    text: String,
    rc: Option<i32>,
    mut history: History,
    rounds: usize,
    mut changes: Vec<Signal>,
    depth: Vec<Signal>,
) -> Value {
    for signal in depth {
        if let Some(old) = changes.iter_mut().find(|s| s.0 == signal.0) {
            *old = signal;
        } else {
            changes.push(signal);
        }
    }
    let mut messages = Vec::new();
    let mut resized = false;
    for (key, (value, reason)) in &changes {
        resized |= matches!(key.as_str(), "mem_alias" | "mem_reserve");
        messages.push(format!("heap check: {key} {value}: {reason}"));
        if !history.keys.contains(key) {
            history.keys.push(key.clone());
        }
    }
    let (how, inspect) = outcome(&text, rc);
    history.outcomes.push(how);
    let warn = inspect || history.outcomes.iter().any(|how| incomplete(how));
    let again = resized && history.outcomes.len() < rounds;
    let tail = (!again && warn).then(|| {
        // Last twenty physical lines, including any blank lines at the end.
        let mut rows = text.rsplit_terminator('\n').take(20).collect::<Vec<_>>();
        rows.reverse();
        rows.join("\n").trim_end_matches('\n').to_owned()
    });
    json!({"history":history, "changes":changes, "messages":messages, "again":again, "tail":tail})
}

fn heap_stamp(
    profile: &str,
    day: &str,
    history: History,
    log: &str,
    tail: Option<String>,
) -> Value {
    let how = history.outcomes.join(", then ");
    let suffix = if history.keys.is_empty() {
        String::new()
    } else {
        format!("; set {}", history.keys.join(", "))
    };
    let stamp = format!("{HEAP}{day}, {how}{suffix}");
    let mut replaced = false;
    let mut updated = profile
        .split('\n')
        .map(|line| {
            if line.starts_with(HEAP) {
                replaced = true;
                stamp.as_str()
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    if !replaced {
        updated.push_str(&format!("\n{stamp}\n"));
    }
    let unseen = !updated.lines().any(heap_seen);
    let warning = tail.map(|tail| {
        let retry = if unseen {
            ": the next build checks again"
        } else {
            ""
        };
        format!("[RED] heap check: {how}{retry}; ---- last lines of {log} ----\n{tail}")
    });
    json!({"profile":updated, "how":how, "suffix":suffix, "warning":warning, "unseen":unseen})
}

fn cap(current: u64, need: Option<u64>, path: &str) -> Value {
    if need == (current != 0).then_some(current) {
        return json!([current, null, null]);
    }
    let value = need.filter(|n| *n != 0);
    let reason = format!(
        "{CAP_REASON}: the regions made after the StandardAllocator region need more room than the 256 MB the host leaves them"
    );
    let message = match value {
        Some(n) => format!(
            "address regions: stdalloc_cap {n:#x} ({:.2} GB) set in {path}",
            n as f64 / (1u64 << 30) as f64
        ),
        None => {
            "address regions: the stdalloc_cap an earlier check set is no longer needed: removed"
                .to_owned()
        }
    };
    json!([value.unwrap_or(0), {"stdalloc_cap":[value.map(|n| format!("{n:#x}")),reason]}, message])
}

impl Request {
    pub(crate) fn plan(self) -> Result<Value> {
        Ok(match self {
            Self::Rewrite { patched } => {
                let mut key = patched.into_os_string();
                key.push(".key");
                match fs::read(key) {
                    Ok(bytes) => json!(
                        std::str::from_utf8(&bytes)?
                            .chars()
                            .take_while(|c| !matches!(c, '\r' | '\n'))
                            .take(12)
                            .collect::<String>()
                    ),
                    Err(_) => json!(""),
                }
            }
            Self::Cache {
                lines,
                rid,
                mac_only,
            } => cache(&lines, rid, mac_only),
            Self::Setup {
                heap,
                work,
                logs,
                romfs,
                map,
                alias,
                aoc,
                limit,
                window,
            } => {
                let name = if heap { "heap" } else { "region" };
                let run = work.join(format!("tmp/{name}_run"));
                let table = (!heap).then(|| logs.join("regions.tsv"));
                let mut env = json!({"DM_ROMFS":romfs, "DM_SAVE":run.join("save"), "DM_TEMP":run.join("temp"),
                                     "DM_MSL_DIR":run.join("msl"), "DM_NVN_SHMAP":map});
                if heap {
                    env["DM_ALIAS_SIZE"] = json!(alias);
                } else {
                    env["DM_KEEP_ALIAS_CUTS"] = json!("1");
                    env["DM_REGIONS"] = json!(table);
                    if let Some(aoc) = aoc {
                        env["DM_AOC_DIR"] = json!(aoc);
                    }
                }
                let seconds = if heap {
                    limit
                } else {
                    limit.checked_add(window).context("Invalid region window")?
                };
                json!({"host":work.join("tools/dmhost"), "run":run, "log":logs.join(format!("{name}_check.log")),
                       "table":table, "env":env, "seconds":seconds})
            }
            Self::Poll {
                heap,
                log,
                started,
                now,
                window,
            } => poll(heap, log, started, now, window),
            Self::Heap {
                text,
                rc,
                history,
                rounds,
                signals,
                depth,
            } => {
                let changes = signals
                    .into_iter()
                    .filter_map(|(k, v, old)| (v.0 != old).then_some((k, v)))
                    .collect();
                heap_round(text, rc, history, rounds, changes, depth)
            }
            Self::Invalidate { mut lines } => {
                lines.retain(|line| !line.starts_with(REGIONS));
                json!(lines)
            }
            Self::HeapStamp {
                profile,
                day,
                history,
                log,
                tail,
            } => heap_stamp(&profile, &day, history, &log, tail),
            Self::Region {
                ran,
                rc,
                rows,
                checked,
                current,
            } => {
                let reached = ran.contains(MAIN);
                let reason = rc.map(|rc| stopped(rc, reached)).or_else(|| {
                    (!reached)
                        .then(|| "the host never reached nnMain within the time limit".to_owned())
                });
                let empty = (!rows).then(|| match (rc, reached) {
                    (Some(rc), false) => stopped(rc, false),
                    _ => "no region table (the sdk has no region gates)".to_owned(),
                });
                // Only a previous region check can revoke its own cap.
                let have = if checked { 0 } else { current };
                json!({"stopped":reason, "empty":empty, "have":have, "calculate":have == 0 && rows})
            }
            Self::Cap {
                current,
                need,
                path,
            } => cap(current, need, &path),
            Self::RegionStamp {
                profile,
                day,
                rid,
                mac_stamp,
                empty,
                found,
            } => {
                let how = empty
                    .as_deref()
                    .or_else(|| found.last().map(|(_, text)| text.as_str()))
                    .unwrap_or("no address regions");
                let ok = !found.iter().any(|(red, _)| *red);
                let messages = found
                    .iter()
                    .map(|(red, text)| {
                        let prefix = if *red { "[RED] " } else { "" };
                        format!("{prefix}address regions: {text}")
                    })
                    .collect::<Vec<_>>();
                let old = profile
                    .split('\n')
                    .filter(|line| !line.starts_with(REGIONS))
                    .collect::<Vec<_>>()
                    .join("\n");
                let old = old.trim_end_matches('\n');
                let mac = if mac_stamp { ", Mac only" } else { "" };
                let updated = format!("{old}\n\n{REGIONS}{day}, {how} (rewrite {rid}{mac})\n");
                json!({"profile":updated, "ok":ok, "how":how, "messages":messages})
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_only_on_layout_changes() -> Result<()> {
        for i in 0..256 {
            let key = ["mem_alias", "mem_reserve", "stdalloc_cap", "depth_mode"][i % 4];
            let old = if i & 4 != 0 { "new" } else { "old" };
            let rounds = (i >> 3) % 4 + 1;
            let text = match i >> 5 {
                0 => "SetHeapSize OOM",
                1 => "[mem] heap 1.00 GB",
                2 => "[mem] SetHeapSize 1 > app pool 2 less used memory",
                3 => ">>> nnMain",
                4 => ">>> nnMain\n[mem] heap 1.00 GB\nSetHeapSize OOM",
                5 => ">>> nnMain\n[mem] SetHeapSize 1 > app pool 2 less used memory",
                6 => "[mem] heap invalid",
                _ => "",
            };
            let value = Request::Heap {
                text: text.into(),
                rc: Some(-6),
                history: History::default(),
                rounds,
                signals: vec![(key.into(), ("new".into(), "reason".into()), old.into())],
                depth: vec![],
            }
            .plan()?;
            let again = rounds > 1 && i % 4 < 2 && old != "new";
            assert_eq!(value["again"], again);
            assert_eq!(
                value["tail"].is_string(),
                !again && matches!(i >> 5, 2 | 3 | 6 | 7)
            );
        }
        Ok(())
    }

    #[test]
    fn poll_window_excludes_the_exact_boundary() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let log = dir.path().join("probe");
        let status = |heap, t| poll(heap, log.clone(), Some(1.), t, 5.);
        assert_eq!(status(false, 10.), json!([false, 1.]));
        fs::write(&log, ">>> nnMain")?;
        assert_eq!(status(false, 6.), json!([false, 1.]));
        assert_eq!(status(false, 6.01), json!([true, 1.]));
        fs::write(&log, "SetHeapSize OOM")?;
        assert_eq!(status(false, 4.), json!([false, 1.]));
        assert_eq!(status(true, 4.), json!([true, 1.]));
        Ok(())
    }
}
