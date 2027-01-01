//! Deterministic shader package publication. Resident buffers stay borrowed
//! throughout the call. Spooled inputs are read by offset directly into one
//! reusable buffer. Adapted from nxnative shader_split.py (MIT).
use crate::split_binary::{CTL, nvn2, word};
use anyhow::{Context, Result, ensure};
use memchr::memmem;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    ffi::{CString, c_char},
    fs::{self, File},
    io::{BufWriter, Write},
    os::unix::fs::FileExt,
    panic::catch_unwind,
    path::{Path, PathBuf},
    ptr, slice,
};

type Spool = (PathBuf, u64, usize, usize);
type Item = (String, String, String, Option<Spool>);
type Request = (
    PathBuf,
    Vec<(String, String)>,
    HashMap<String, String>,
    Vec<Item>,
);

struct Record<'a> {
    key: &'a str,
    source: &'a str,
    group: &'a str,
    stage: &'a str,
    payload: Payload<'a>,
}
enum Payload<'a> {
    Resident(&'a [u8], &'a [u8]),
    Spooled(&'a Spool),
}

fn group<'a>(source: &str, rules: &'a [(String, String)]) -> &'a str {
    if source.starts_with("main") {
        return "main";
    }
    rules
        .iter()
        .find(|(needle, _)| source.contains(needle))
        .map_or("other", |(_, group)| group)
}

fn records<'a>(
    rules: &'a [(String, String)],
    items: &'a [Item],
    inputs: &[&'a [u8]],
) -> Result<Vec<Record<'a>>> {
    let mut rows = Vec::with_capacity(items.len());
    let (pairs, remainder) = inputs.as_chunks::<2>();
    let mut resident = pairs.iter();
    for (key, source, stage, spool) in items {
        let payload = match spool {
            Some(reference) => Payload::Spooled(reference),
            None => {
                let pair = resident.next().context("Missing resident shader buffers")?;
                Payload::Resident(pair[0], pair[1])
            }
        };
        rows.push(Record {
            key,
            source,
            stage,
            group: group(source, rules),
            payload,
        });
    }
    ensure!(
        remainder.is_empty() && resident.next().is_none(),
        "Extra resident shader buffers"
    );
    rows.sort_unstable_by_key(|r| (r.group, r.source, r.key));
    Ok(rows)
}

#[derive(Default)]
struct Spools {
    files: HashMap<PathBuf, File>,
    data: Vec<u8>,
}
impl Spools {
    fn read<'a>(&'a mut self, r: &'a Record<'_>) -> Result<(&'a [u8], &'a [u8])> {
        match r.payload {
            Payload::Resident(control, code) => Ok((control, code)),
            Payload::Spooled((path, offset, nc, nk)) => {
                if !self.files.contains_key(path) {
                    self.files.insert(
                        path.clone(),
                        File::open(path).with_context(|| format!("Opening {}", path.display()))?,
                    );
                }
                let file = &self.files[path];
                let len = nc.checked_add(*nk).context("Shader spool size overflow")?;
                ensure!(
                    *nc <= u32::MAX as usize && *nk <= u32::MAX as usize,
                    "Invalid shader spool lengths"
                );
                // Check the backing file only when growing the scratch area.
                if len > self.data.capacity() {
                    ensure!(
                        offset
                            .checked_add(len as u64)
                            .is_some_and(|n| n <= file.metadata().map_or(0, |m| m.len())),
                        "Truncated shader spool for {}",
                        r.key
                    );
                }
                self.data.resize(len, 0);
                file.read_exact_at(&mut self.data, *offset)?;
                Ok(self.data.split_at(*nc))
            }
        }
    }
}

const SEPARATOR: &[u8] = b"BTCDBTCD";
fn encode(record: &mut Vec<u8>, key: &str, control: &[u8], code: &[u8]) -> Result<()> {
    let raw = crate::rt::unhex(key)?;
    ensure!(raw.len() == 8, "Invalid shader package key");
    let nc = u32::try_from(control.len())?;
    let nk = u32::try_from(code.len())?;
    record.clear();
    record.extend_from_slice(SEPARATOR);
    record.extend_from_slice(&raw);
    record.resize(0x38, 0);
    record[0x28..0x2c].copy_from_slice(&nc.to_le_bytes());
    record[0x2c..0x30].copy_from_slice(&nk.to_le_bytes());
    record.extend_from_slice(code);
    record.extend_from_slice(control);
    ensure!(
        memmem::find(&record[0x38..], CTL) == Some(code.len()),
        "key {key}: the control magic appears in the code area, dmsh_build would split the record wrongly"
    );
    ensure!(
        memmem::find(&record[8..], SEPARATOR).is_none(),
        "key {key}: the record separator appears inside the record"
    );
    Ok(())
}

fn compute(key: &str, source: &str, control: &[u8]) -> Result<Value> {
    let start = if nvn2(control) { 0x58 } else { 0x748 };
    for (at, size) in [(start, 12), (start + 12, 4)] {
        ensure!(
            control.len() >= at + size,
            "struct.error: unpack_from requires a buffer of at least {} bytes for unpacking {size} bytes at offset {at} (actual buffer size is {})",
            at + size,
            control.len()
        );
    }
    let local = [start, start + 4, start + 8].map(|at| word(control, at));
    ensure!(
        !local.contains(&0),
        "compute shader {key}: control +{start:#x} thread group is 0 ({source})"
    );
    Ok(json!({"local":local,"shared":word(control,start+12).next_multiple_of(16)}))
}

fn write(
    dir: &Path,
    records: &[Record<'_>],
    stages: &HashMap<String, String>,
    written: &mut Vec<PathBuf>,
) -> Result<Value> {
    let mut writers = HashMap::<&str, (BufWriter<File>, usize, String)>::new();
    let mut group = None;
    let mut spools = Spools::default();
    let mut buffer = Vec::new();
    let mut rows = Vec::with_capacity(records.len());
    let mut facts = serde_json::Map::new();
    let mut counts = HashMap::<&str, usize>::new();
    for row in records {
        if group != Some(row.group) {
            for (_, (mut file, _, _)) in writers.drain() {
                file.flush()?;
            }
            spools.files.clear();
            group = Some(row.group);
        }
        let (control, code) = spools.read(row)?;
        encode(&mut buffer, row.key, control, code)?;
        if row.stage == "cs" {
            facts.insert(row.key.into(), compute(row.key, row.source, control)?);
        }
        let stage = stages.get(row.stage).context("Unknown shader stage")?;
        let (file, index, name) = match writers.entry(row.stage) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => {
                let name = format!("{}_{}.bin", row.stage, row.group);
                ensure!(!name.contains('/'), "Invalid shader package group");
                let path = dir.join(&name);
                let file = File::create_new(&path)
                    .with_context(|| format!("Creating {}", path.display()))?;
                written.push(path);
                e.insert((BufWriter::with_capacity(65536, file), 0, name))
            }
        };
        file.write_all(&buffer)?;
        rows.push(json!([name, *index, stage, row.key, row.source]));
        *index += 1;
        *counts.entry(row.stage).or_default() += 1;
    }
    for (_, (mut file, _, _)) in writers {
        file.flush()?;
    }
    Ok(Value::Array(vec![
        Value::Array(rows),
        Value::Object(facts),
        json!(counts),
    ]))
}

fn publish(request: &[u8], inputs: &[&[u8]]) -> Result<Value> {
    let (dir, rules, stages, items): Request = serde_json::from_slice(request)?;
    let records = records(&rules, &items, inputs)?;
    fs::create_dir_all(&dir)?;
    for file in fs::read_dir(&dir)? {
        let file = file?;
        if file.file_name().as_encoded_bytes().ends_with(b".bin") {
            fs::remove_file(file.path())?;
        }
    }
    let mut written = Vec::new();
    let outcome = write(&dir, &records, &stages, &mut written);
    if outcome.is_err() {
        for file in written {
            let _ = fs::remove_file(file);
        }
    }
    outcome
}

#[repr(C)]
pub struct Input {
    data: *const u8,
    len: usize,
}

/// Publish one split. The result is a JSON tuple (status, value) owned by
/// the caller and released once with feo_shader_free.
///
/// # Safety
/// The request and array, including every pointed-to byte slice, must be
/// aligned, readable and immutable throughout this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_split_write(
    request: *const u8,
    size: usize,
    inputs: *const Input,
    count: usize,
) -> *mut c_char {
    if request.is_null()
        || size > isize::MAX as usize
        || inputs.is_null()
        || count > isize::MAX as usize / size_of::<Input>()
    {
        return ptr::null_mut();
    }
    catch_unwind(|| {
        // SAFETY: the caller owns the live arrays for the duration of this call.
        let (request, inputs) = unsafe {
            (
                slice::from_raw_parts(request, size),
                slice::from_raw_parts(inputs, count),
            )
        };
        let mut views = Vec::with_capacity(count);
        for input in inputs {
            if input.data.is_null() || input.len > isize::MAX as usize {
                return None;
            }
            // SAFETY: the Python bridge retains a bytes object for every view.
            views.push(unsafe { slice::from_raw_parts(input.data, input.len) });
        }
        let response = match publish(request, &views) {
            Ok(value) => (0, value),
            Err(e) => {
                let status = e
                    .downcast_ref::<std::io::Error>()
                    .and_then(|cause| cause.raw_os_error())
                    .unwrap_or(-1);
                (status, Value::String(format!("{e:#}")))
            }
        };
        CString::new(serde_json::to_vec(&response).ok()?).ok()
    })
    .ok()
    .flatten()
    .map_or(ptr::null_mut(), CString::into_raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compute_rounding_and_record_lengths() -> Result<()> {
        let mut control = vec![0; 0x760];
        control[..4].copy_from_slice(CTL);
        let mut buffer = Vec::new();
        for i in 0u32..256 {
            let at = if i.is_multiple_of(2) {
                control[4] = 0xc9;
                0x58
            } else {
                control[4] = 0;
                0x748
            };
            for n in 0..3 {
                control[at + 4 * n] = 1 + n as u8;
            }
            control[at + 12..at + 16].copy_from_slice(&i.to_le_bytes());
            let answer = compute("x", "y", &control)?;
            assert_eq!(answer["shared"], i.next_multiple_of(16));
            encode(
                &mut buffer,
                "1122334455667788",
                &control,
                &vec![1; i as usize],
            )?;
            assert_eq!(word(&buffer, 0x28), control.len());
            assert_eq!(word(&buffer, 0x2c), i as usize);
        }
        Ok(())
    }

    #[test]
    fn no_unpaired_inputs_or_internal_delimiters() {
        assert!(records(&[], &[], &[b"bad"]).is_err());
        for code in [CTL.as_slice(), SEPARATOR, b"prefixBTCDBTCD"] {
            assert!(encode(&mut Vec::new(), "0102030405060708", CTL, code).is_err());
        }
        // SAFETY: a null request is rejected without dereferencing it.
        unsafe {
            assert!(feo_split_write(ptr::null(), 0, ptr::null(), 0).is_null());
        }
    }
}
