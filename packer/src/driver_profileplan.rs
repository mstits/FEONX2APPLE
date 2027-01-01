//! Survey and provisional profile coordination. Keep package handles, custom
//! profile providers and iterators in the caller. Only indices and compact
//! survey facts cross the bridge.
use crate::{build_plan, driver_build, profile_lookup, profile_writer};
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    ffi::{CStr, c_char},
    path::PathBuf,
    ptr, slice,
};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Request {
    Candidates {
        folder: PathBuf,
        home: Option<PathBuf>,
        app: u64,
        existing: bool,
        base: bool,
        updates: Vec<(Option<u64>, bool)>,
    },
    Lookup {
        request: profile_lookup::Request,
    },
    Write {
        directory: PathBuf,
        request: Value,
    },
    Survey {
        work: PathBuf,
        request: Box<build_plan::Survey>,
    },
}

// Stable sort then reverse: the last duplicate wins, including ties between
// version zero and a missing update number. Extracted folders try every
// version. Package families try just the latest update, then the base.
fn candidates(
    updates: &[(Option<u64>, bool)],
    existing: bool,
    base: bool,
) -> Vec<(Option<usize>, String)> {
    let mut order: Vec<_> = (0..updates.len()).collect();
    order.sort_by_key(|&i| updates[i].0.unwrap_or_default());
    order.reverse();
    if !existing {
        order.truncate(1);
    }
    let mut choices = Vec::with_capacity(order.len() + 1);
    for i in order {
        let (version, has_package) = updates[i];
        let step = if has_package {
            let label = version.map_or_else(|| "None".into(), |v| v.to_string());
            format!("main of update v{label}")
        } else {
            "main of the base game".into()
        };
        choices.push((Some(i), step));
    }
    if base && !existing {
        choices.push((None, "main of the base game".into()));
    }
    choices
}

// Preserve the CLI's 8 MiB bound on the original json.dumps(request), before
// the driver envelope. Count default separators and ASCII escapes without
// allocating a second serialization of the profile.
fn encoded_len(value: &Value) -> usize {
    fn quoted(s: &str) -> usize {
        2 + s
            .encode_utf16()
            .map(|unit| match unit {
                8 | 9 | 10 | 12 | 13 | 34 | 92 => 2,
                32..=126 => 1,
                _ => 6,
            })
            .sum::<usize>()
    }
    match value {
        Value::Null | Value::Bool(true) => 4,
        Value::Bool(false) => 5,
        Value::Number(n) => n.to_string().len(),
        Value::String(s) => quoted(s),
        Value::Array(a) => {
            2 + 2 * a.len().saturating_sub(1) + a.iter().map(encoded_len).sum::<usize>()
        }
        Value::Object(m) => {
            2 + 2 * m.len().saturating_sub(1)
                + m.iter()
                    .map(|(k, v)| quoted(k) + 2 + encoded_len(v))
                    .sum::<usize>()
        }
    }
}

impl Request {
    pub(crate) fn plan(self) -> Result<Value> {
        match self {
            Self::Candidates {
                folder,
                home,
                app,
                existing,
                base,
                updates,
            } => {
                let root = if existing {
                    folder.parent().unwrap_or(&folder)
                } else {
                    home.as_deref().unwrap_or(&folder)
                };
                let work = root.join(format!("{app:016X}_survey"));
                Ok(json!([work, candidates(&updates, existing, base)]))
            }
            Self::Lookup { request } => Ok(serde_json::to_value(profile_lookup::plan(request)?)?),
            Self::Write { directory, request } => {
                ensure!(
                    encoded_len(&request) as u64 <= profile_writer::LIMIT,
                    "Oversized profile request"
                );
                Ok(json!(profile_writer::publish(&directory, &request)?))
            }
            Self::Survey { work, request } => Ok(json!(request.write(&work)?)),
        }
    }
}

// A guest file iterator may span several mounts. Consume bounded batches
// synchronously and keep only the current representative per header group.
type ReadBatch = unsafe extern "C" fn(*mut *const u8) -> isize;

/// # Safety
/// The caller keeps the NUL-terminated JSON rules and callback live until
/// return. Each positive return count describes that many immutable JSON
/// bytes at the address supplied by the callback until the next call.
/// Zero ends the input, a negative count aborts it. The callback must not
/// unwind. Release the result with feo_driver_build_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_profile_headers(
    request: *const c_char,
    read: Option<ReadBatch>,
) -> *mut c_char {
    let Some(read) = read else {
        return ptr::null_mut();
    };
    if request.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: ctypes retains this encoded request for the entire call.
    let bytes = unsafe { CStr::from_ptr(request) }.to_bytes();
    driver_build::reply(|| {
        let rules: build_plan::Rules = serde_json::from_slice(bytes)?;
        let mut headers = build_plan::Headers::default();
        loop {
            let mut data = ptr::null();
            // SAFETY: Python owns each batch until we request the next.
            let n = unsafe { read(&mut data) };
            if n == 0 {
                break;
            }
            ensure!(n > 0 && !data.is_null(), "Header iterator interrupted");
            let batch = unsafe { slice::from_raw_parts(data, n as usize) };
            let rows: Vec<(String, u64, String)> = serde_json::from_slice(batch)?;
            for (path, size, head) in rows {
                headers.add(&rules, &path, size, &head)?;
            }
        }
        Ok(json!(headers.finish(rules.most)?))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_order_keeps_identity_and_selects_the_last_duplicate() -> Result<()> {
        for trial in 0..256 {
            let updates: Vec<_> = (0..trial % 13)
                .map(|i| {
                    (
                        ((trial + i) % 3 != 0).then_some((i + trial) % 5),
                        i % 4 != 0,
                    )
                })
                .collect();
            let existing = trial % 2 == 0;
            let base = trial % 3 != 0;
            let mut expected = updates
                .iter()
                .enumerate()
                .map(|(i, u)| (u.0.unwrap_or(0), i))
                .collect::<Vec<_>>();
            expected.sort_unstable_by(|a, b| b.cmp(a));
            let mut indices = expected
                .into_iter()
                .map(|(_, i)| json!(i))
                .collect::<Vec<_>>();
            if !existing {
                indices.truncate(1);
                if base {
                    indices.push(Value::Null);
                }
            }
            let facts = json!({"op":"candidates", "folder":"inputs/source", "home":"elsewhere",
                "app":trial,"existing":existing,"base":base,"updates":updates});
            let plan = serde_json::from_value::<Request>(facts)?.plan()?;
            let root = if existing { "inputs" } else { "elsewhere" };
            assert_eq!(plan[0], format!("{root}/{trial:016X}_survey"));
            assert!(
                plan[1]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| &v[0])
                    .eq(&indices)
            );
        }
        Ok(())
    }

    #[test]
    fn oversized_escaped_input_is_rejected_before_creating_the_folder() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let directory = scratch.path().join("oversized");
        let request = Request::Write {
            directory: directory.clone(),
            request: json!({"name":"Ω".repeat(profile_writer::LIMIT as usize / 6)}),
        };
        assert_eq!(
            request.plan().unwrap_err().to_string(),
            "Oversized profile request"
        );
        assert!(!directory.exists());
        Ok(())
    }

    #[test]
    fn encoded_profile_bound_counts_ascii_escapes_and_default_spaces() {
        for n in 0..256 {
            let input = json!({"name":"Ω🚀".repeat(n),"rest":[null, true, false, 123]});
            let empty = r#"{"name": "", "rest": [null, true, false, 123]}"#;
            assert_eq!(encoded_len(&input), empty.len() + 18 * n);
        }
    }
}
