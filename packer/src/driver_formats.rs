//! Check each version's main image and its sibling programs in driver order.
//! Keep the CLI scanner's bounded reads, identity cache and atomic stamp
//! publication. Only progress and the first 20 damage examples reach Python.
use crate::{check_formats, driver_build, driver_lib::grouped};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    ffi::{CStr, CString, c_char},
    fmt::Write as _,
    path::{Path, PathBuf},
    ptr,
};

#[derive(Deserialize)]
struct Request {
    dirs: Vec<(String, PathBuf)>,
    programs: String,
    allow: bool,
}

fn scan(request: Request, mut emit: impl FnMut(Value) -> Result<()>) -> Result<Value> {
    let root = std::env::current_dir()?;
    let programs = Path::new(&request.programs);
    ensure!(
        programs.file_name() == Some(programs.as_os_str()),
        "Invalid program folder"
    );
    for (version, folder) in request.dirs {
        let dir = root.join(folder);
        let mut images = vec![dir.join("RomFS.img")];
        // Path.glob("*.img") includes dotfiles and suppresses directory
        // read errors. A matching image must still pass the regular-file check.
        if let Ok(entries) = dir.join(programs).read_dir() {
            images.extend(entries.flatten().filter_map(|entry| {
                entry
                    .file_name()
                    .as_encoded_bytes()
                    .ends_with(b".img")
                    .then(|| entry.path())
            }));
            images[1..].sort_unstable();
        }
        for path in images {
            let mut label = version.clone();
            if path.parent().and_then(Path::file_name) == programs.file_name() {
                let stem = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .context("Invalid program image name")?;
                write!(label, " program {stem}")?;
            }
            let mut started = false;
            let scan = check_formats::check(&path, |done, total| {
                if done == 0 {
                    emit(json!(["add", [1], {}]))?;
                    emit(json!(["stage", [format!("check {label} files")],
                                   {"step":"reading file heads", "unit":"files"}]))?;
                    started = true;
                }
                if total != 0 {
                    emit(json!(["set", [], {"done":done,"total":total}]))?;
                }
                Ok(())
            });
            let (report, reused) = match scan {
                Ok(result) => result,
                Err(error) => {
                    if started {
                        emit(json!(["end", [], {"ok":false}]))?;
                    }
                    bail!("{label}: {error:#}");
                }
            };
            let count = report.count;
            if !reused {
                let note = if count == 0 {
                    "ok".to_owned()
                } else {
                    format!("{count} damaged")
                };
                emit(json!(["end", [note], {}]))?;
            }
            if count == 0 {
                continue;
            }
            let mut message = format!(
                "{label}: {count} file(s) whose bytes do not start as their names promise (a .zs file that is not a zstd stream), so the game files are damaged:"
            );
            for (name, size, head) in &report.bad {
                write!(
                    message,
                    "\n  {name} ({} bytes, starts {head})",
                    grouped(*size)
                )?;
            }
            if count > report.bad.len() {
                write!(message, "\n  … {} more", count - report.bad.len())?;
            }
            if !request.allow {
                bail!(
                    "{message}\nPack again from a good copy of the game (--allow-damaged packs these files as they are)"
                );
            }
            emit(json!([
                "say",
                [format!(
                    "[RED] {message}\npacked as they are (--allow-damaged)"
                )],
                {}
            ]))?;
        }
    }
    Ok(Value::Null)
}

type Notify = unsafe extern "C" fn(*const c_char) -> i32;

/// # Safety
/// The caller supplies immutable NUL-terminated JSON and a synchronous
/// callback valid through return. The callback must consume the JSON row
/// before returning, never unwind, and return 1 to continue or 0 to abort.
/// Release each non-null result with feo_driver_build_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_driver_formats(
    request: *const c_char,
    notify: Option<Notify>,
) -> *mut c_char {
    let Some(notify) = notify else {
        return ptr::null_mut();
    };
    if request.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: ctypes holds the immutable request throughout this call.
    let bytes = unsafe { CStr::from_ptr(request) }.to_bytes();
    driver_build::reply(|| {
        let mut aborted = false;
        scan(serde_json::from_slice(bytes)?, |row| {
            // Never send a cleanup event after a Python callback failed.
            ensure!(!aborted, "Format scan interrupted");
            let row = CString::new(serde_json::to_vec(&row)?)?;
            // SAFETY: the row is live until this synchronous call returns.
            aborted = unsafe { notify(row.as_ptr()) } != 1;
            ensure!(!aborted, "Format scan interrupted");
            Ok(())
        })
    })
}
