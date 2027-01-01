//! Mac shader capture inventories, queried on every host poll. Only the
//! GLSLC header and the file's current size are needed for completeness.
use crate::regular::regular;
use anyhow::{Context, Result, bail};
use regex::{Regex, bytes::Regex as ByteRegex};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    ffi::{CStr, CString, OsStr, c_char},
    fs,
    io::{BufRead, BufReader, Read},
    os::unix::ffi::OsStrExt,
    panic::catch_unwind,
    path::Path,
    ptr,
    sync::LazyLock,
};

fn complete(path: &Path) -> bool {
    let Ok(mut file) = regular(path) else {
        return false;
    };
    let mut header = [0; 0x48];
    file.read_exact(&mut header).is_ok()
        && header.starts_with(b"\x91\x68\x86\x19")
        && file.metadata().is_ok_and(|m| {
            let size = u32::from_le_bytes(header[0x44..].try_into().unwrap());
            u64::from(size) == m.len()
        })
}

fn gl(name: &str) -> bool {
    let Some((id, suffix)) = name.split_at_checked(16) else {
        return false;
    };
    matches!(suffix, ".vert" | ".frag")
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn visit(mode: &str, dir: &Path, mut emit: impl FnMut(String)) {
    if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for item in entries.flatten() {
        let Ok(mut name) = item.file_name().into_string() else {
            continue;
        };
        // The host publishes GL/Vulkan files by rename. Refuse links,
        // directories and special files even if their names look complete.
        if !item.file_type().is_ok_and(|ty| ty.is_file()) {
            continue;
        }
        match mode {
            "glslc" if name.ends_with(".glslc") && complete(&item.path()) => emit(name),
            "gl" if gl(&name) => emit(name),
            "stages" if gl(&name) && item.metadata().is_ok_and(|m| m.len() > 0) => emit(name),
            "vk" => {
                if let Some(key) = name.strip_suffix(".spv")
                    && key.chars().count() == 16
                {
                    name.truncate(key.len());
                    emit(name)
                }
            }
            _ => {}
        }
    }
}

pub(crate) fn scan(mode: &str, dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    visit(mode, dir, |s| out.push(s));
    // Only the supplemental profile is a sorted list. Callers of the
    // polling APIs want a set, so do not sort thousands of keys per tick.
    if mode == "stages" {
        out.sort_unstable()
    }
    out
}

fn text_lines(s: &str) -> impl Iterator<Item = &str> {
    s.split([
        '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
    ])
}

pub(crate) fn inspect(mode: &str, path: &Path) -> Result<Value> {
    static REQUIRED: LazyLock<ByteRegex> =
        LazyLock::new(|| ByteRegex::new(r"/glslc_capture/([0-9a-f]{16}\.glslc)#").unwrap());
    static MISSING: LazyLock<ByteRegex> = LazyLock::new(|| {
        ByteRegex::new(r"\[RED\] shader ([0-9a-f]{16}) is not in the shader map").unwrap()
    });
    static HYBRID: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\[gl\] \[RED\] (?:vertex|fragment) shader [0-9a-f]{16} \([1-9]\d* bytes of GLSL\) is not in the library").unwrap()
    });
    // While a provisional profile has no target list, the progress
    // callback only needs a count. A GL/Vulkan filename uniquely names a key.
    if let Some(api @ ("gl" | "vk")) = mode.strip_suffix("-count") {
        let mut count = 0u64;
        visit(api, path, |_| count += 1);
        return Ok(Value::from(count));
    }
    // Profiles may share tables through relative links. Resolve only these
    // inputs, never files published by a running host. An unreadable link
    // must not turn a required shader list into a timed idle wait.
    let linked = matches!(mode, "map" | "wanted" | "main") && path.is_symlink();
    let file = if linked {
        regular(
            &path
                .canonicalize()
                .context("Cannot resolve profile table")?,
        )?
    } else if let Ok(file) = regular(path) {
        file
    } else {
        return match mode {
            "main" | "hybrid" => Ok(false.into()),
            "wanted" | "map" => Ok(Value::Array(vec![])),
            "observed" => bail!("Missing shader capture log"),
            _ => bail!("Unknown capture request"),
        };
    };
    let mut input = BufReader::new(file);
    let mut line = Vec::new();
    let mut keys = BTreeSet::new();
    while input.read_until(b'\n', &mut line)? != 0 {
        match mode {
            "wanted" => {
                for row in text_lines(
                    std::str::from_utf8(&line).context("Invalid capture table encoding")?,
                ) {
                    if !row.starts_with('#') && !row.trim().is_empty() {
                        keys.insert(row.trim().to_owned());
                    }
                }
            }
            "main" => {
                if text_lines(&String::from_utf8_lossy(&line)).any(|r| {
                    !r.starts_with('#') && r.split('\t').nth(3).is_some_and(|v| v.starts_with('/'))
                }) {
                    return Ok(false.into());
                }
            }
            "hybrid" => {
                if HYBRID.is_match(&String::from_utf8_lossy(&line)) {
                    return Ok(true.into());
                }
            }
            "map" | "observed" => {
                let pattern = if mode == "map" {
                    &REQUIRED
                } else {
                    if line
                        .windows(b"[RED] glslc:".len())
                        .any(|s| s == b"[RED] glslc:")
                    {
                        return Ok(Value::Array(vec![]));
                    }
                    &MISSING
                };
                for m in pattern.captures_iter(&line) {
                    keys.insert(std::str::from_utf8(&m[1])?.to_owned());
                }
            }
            _ => bail!("Unknown capture request"),
        }
        line.clear();
    }
    match mode {
        "main" => Ok(true.into()),
        "hybrid" => Ok(false.into()),
        _ => Ok(serde_json::to_value(keys)?),
    }
}

/// # Safety
/// Both arguments must be live, nul-terminated strings throughout the call.
/// Release a non-null result exactly once with feo_capture_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_capture_plan(mode: *const c_char, path: *const c_char) -> *mut c_char {
    if mode.is_null() || path.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: ctypes holds both immutable byte strings until this returns.
    let (mode, path) = unsafe { (CStr::from_ptr(mode), CStr::from_ptr(path)) };
    catch_unwind(|| {
        let path = Path::new(OsStr::from_bytes(path.to_bytes()));
        let payload = match mode.to_str().context("Invalid capture request") {
            Ok(m @ ("gl" | "vk" | "glslc" | "stages")) => {
                serde_json::to_vec(&(true, scan(m, path)))
            }
            mode => match mode.and_then(|m| inspect(m, path)) {
                Ok(value) => serde_json::to_vec(&(true, value)),
                Err(error) => serde_json::to_vec(&(false, error.to_string())),
            },
        };
        CString::new(payload.ok()?).ok()
    })
    .ok()
    .flatten()
    .map_or(ptr::null_mut(), CString::into_raw)
}

/// # Safety
/// Pass only null or a live, unmodified result from feo_capture_plan.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_capture_free(value: *mut c_char) {
    if !value.is_null() {
        // SAFETY: the caller returns unique ownership of this allocation.
        drop(unsafe { CString::from_raw(value) });
    }
}
