//! Compiled Metal library cache. Keep arbitrary MSL and metallib bytes out of
//! JSON. The worker supplies the Store/Remote transaction and compiler callbacks.
//! An earlier build must pass both reflection checks and per-stage byte probes.
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    ffi::{CString, c_char},
    fs,
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    panic::catch_unwind,
    path::Path,
    ptr, slice,
    sync::{
        LazyLock,
        atomic::{AtomicUsize, Ordering},
    },
};

const FORMAT: &str = "dmsh_mtlcache 2";
const OUTPUT: &str = r"[0-9a-f]{16}_b\.metal";
const SIDES: [char; 5] = ['x', 'f', 'p', 'v', 'd'];

fn text(v: &Value) -> Result<&str> {
    v.as_str().context("Missing Metal cache string")
}

fn list(v: &Value) -> Result<&[Value]> {
    v.as_array()
        .map(Vec::as_slice)
        .context("Missing Metal cache list")
}

// Do not remove similar prefixes, indented lines, or a version string
// containing a line like Target: anywhere except the start of a line.
fn drop_host_lines(version: &str) -> String {
    version
        .split_inclusive('\n')
        .filter(|line| !line.starts_with("InstalledDir:") && !line.starts_with("Target:"))
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut result = String::with_capacity(2 * bytes.len());
    for &b in bytes {
        result.push(DIGITS[usize::from(b >> 4)] as char);
        result.push(DIGITS[usize::from(b & 15)] as char);
    }
    result
}

fn identity(record: &str, compiler: &str) -> String {
    let hash = Sha256::new()
        .chain_update(FORMAT)
        .chain_update([0])
        .chain_update(record)
        .chain_update([0])
        .chain_update(compiler)
        .finalize();
    hex(&hash)
}

fn paths(target: &str, ident: &[u8], src: &[u8], count: usize) -> Result<Value> {
    ensure!(ident.len() == 32, "Invalid Metal compiler identity");
    let digest = Sha256::new()
        .chain_update(ident)
        .chain_update([0])
        .chain_update(src)
        .finalize();
    let stem = format!("metallib/{target}/{}", hex(&digest));
    let mut paths = Vec::new();
    paths.try_reserve(count.max(1))?;
    paths.push(Value::String(format!("{stem}.metallib")));
    for i in 1..count {
        paths.push(Value::String(if i == 1 {
            format!("{stem}_x.metallib")
        } else {
            format!("{stem}_x{i}.metallib")
        }));
    }
    Ok(Value::Array(paths))
}

// One directory can hold hundreds of thousands of entries. Index borrowed
// stems once instead of constructing paths to probe for each possible side.
#[derive(Default)]
struct Inventory<'a> {
    sources: Vec<&'a str>,
    libraries: HashSet<&'a str>,
    cuts: HashSet<&'a str>,
}

impl<'a> Inventory<'a> {
    fn read(entries: &'a Value) -> Result<Self> {
        static SHADER: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(&format!("^{OUTPUT}$")).unwrap());
        let mut out = Self::default();
        for name in list(entries)? {
            let name = text(name)?;
            if let Some(stem) = name.strip_suffix(".metallib") {
                if let Some(base) = stem.strip_suffix(SIDES) {
                    out.cuts.insert(base);
                } else {
                    out.libraries.insert(stem);
                }
            } else if let Some(stem) = name.strip_suffix(".metal")
                && SHADER.is_match(name)
            {
                out.sources.push(stem);
            }
        }
        Ok(out)
    }
}

fn candidates(fields: &Value) -> Result<Value> {
    let mut mac = Inventory::read(&fields["mac"])?;
    mac.sources.retain(|stem| !mac.cuts.contains(stem));
    mac.sources.sort_unstable();
    mac.sources.dedup();
    let mut pending = Vec::new();
    let mut stamps = fields["stamps"]
        .as_object()
        .context("Invalid Metal cache stamps")?
        .clone();
    // Preserve target order and account for a shared directory and identity.
    // A later target can see a stamp written by an earlier one.
    for row in list(&fields["targets"])? {
        let target = text(&row[0])?;
        let key = format!("{}:{}", text(&row[1])?, text(&row[2])?);
        let other;
        let libs = if row[3].is_null() {
            &mac
        } else {
            other = Inventory::read(&row[3])?;
            &other
        };
        let have = mac
            .sources
            .iter()
            .copied()
            .filter(|stem| libs.libraries.contains(stem) && !libs.cuts.contains(stem))
            .collect::<Vec<_>>();
        if have.is_empty() || stamps.get(&key).and_then(Value::as_f64) == Some(have.len() as f64) {
            continue;
        }
        stamps.insert(key.clone(), have.len().into());
        pending.push(json!([target, key, have]));
    }
    Ok(Value::Array(pending))
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

// Read bounded batches of raw reflection directly. A stage cannot be sampled
// until every library in the directory has passed the identity check.
fn inspect(fields: &Value, records: &[&[u8]]) -> Result<Value> {
    let stems = list(&fields["stems"])?;
    ensure!(
        stems.len() == records.len(),
        "Incomplete Metal reflection batch"
    );
    let record = text(&fields["record"])?;
    let compiler = text(&fields["compiler"])?;
    let mut rows = Vec::new();
    for (stem, bytes) in stems.iter().zip(records) {
        let stem = text(stem)?;
        let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
        let Ok(meta) = serde_json::from_slice::<Value>(bytes) else {
            return Ok(json!(format!("no readable {stem}.json")));
        };
        if truthy(&meta["chain_metal_cut"]) {
            continue;
        }
        if meta["chain_metal"] != record {
            let previous = match &meta["chain_metal"] {
                Value::Null => "None".into(),
                Value::Bool(true) => "True".into(),
                Value::Bool(false) => "False".into(),
                Value::String(s) => s.to_owned(),
                other => other.to_string(),
            };
            return Ok(json!(format!("built with \"{previous}\"")));
        }
        if meta["chain_compiler"] != compiler {
            return Ok(json!(format!(
                "{stem} has a different or unrecorded Metal compiler"
            )));
        }
        rows.push(json!([stem, meta["stage"]]));
    }
    Ok(Value::Array(rows))
}

// Sample in stage discovery order, not global stem order.
fn samples(fields: &Value) -> Result<Value> {
    let mut picks: Vec<(&Value, Vec<&str>)> = Vec::new();
    for row in list(&fields["rows"])? {
        let stem = text(&row[0])?;
        let stage = &row[1];
        if let Some((_, names)) = picks.iter_mut().find(|(key, _)| *key == stage) {
            if names.len() < 2 {
                names.push(stem);
            }
        } else {
            picks.push((stage, vec![stem]));
        }
    }
    let target = text(&fields["target"])?;
    let work = Path::new(text(&fields["work"])?);
    let mac = text(&fields["mac"])?;
    let tmp = work.join(format!("mtlcache-check-{target}.metallib"));
    let mut plan = Vec::new();
    for stem in picks.into_iter().flat_map(|(_, names)| names) {
        let source = Path::new(mac).join(format!("{stem}.metal"));
        let local = mac
            .ends_with(".img")
            .then(|| work.join(format!("mtlcache-check-{stem}.metal")));
        plan.push(json!([stem, source, local, tmp]));
    }
    Ok(Value::Array(plan))
}

fn compare(fields: &Value, inputs: &[&[u8]]) -> Result<Value> {
    let stem = text(&fields["stem"])?;
    let [expected] = inputs else {
        ensure!(inputs.is_empty(), "Unexpected Metal sample count");
        return Ok(json!(format!("{stem}.metal does not compile now")));
    };
    let path = text(&fields["path"])?;
    let actual = match fs::read(path) {
        Ok(data) => data,
        Err(err) => return Ok(io_error(err, path)),
    };
    if actual == *expected {
        Ok(Value::Null)
    } else {
        Ok(json!(format!(
            "a fresh compile of {stem}.metal differs from its library"
        )))
    }
}

fn transfers(fields: &Value) -> Result<Value> {
    // A given source is read only once, even if both targets need it.
    let mut jobs = BTreeMap::<&str, Vec<&str>>::new();
    let mut notes = Vec::new();
    for row in list(&fields["checks"])? {
        let target = text(&row[0])?;
        let dir = text(&row[1])?;
        if let Some(why) = row[3].as_str() {
            notes.push(format!("Metal cache: not filled from {dir}: {why}"));
            continue;
        }
        for stem in list(&row[2])? {
            jobs.entry(text(stem)?).or_default().push(target);
        }
    }
    Ok(json!([jobs.into_iter().collect::<Vec<_>>(), notes]))
}

fn summary(fields: &Value) -> Result<Value> {
    let mut lines = Vec::new();
    for row in list(&fields["stats"])? {
        let target = text(&row[0])?;
        let mut line = format!("{target} {} reused, {} compiled", row[1], row[2]);
        if truthy(&row[3]) {
            line.push_str(&format!(", {} filled from earlier builds", row[3]));
        }
        lines.push(line);
    }
    Ok(json!(format!("Metal cache: {}", lines.join("; "))))
}

// Keep OSError at the worker boundary: split failures are ValueErrors and
// trigger the separate-compile fallback. Filesystem errors must not do so.
fn io_error(err: io::Error, path: &str) -> Value {
    json!({"errno": err.raw_os_error().unwrap_or(libc::EIO), "path": path})
}

#[derive(Clone, Copy)]
enum Content<'a> {
    Clone(&'a str),
    Part(&'a [u8]),
}

fn publish(path: &str, content: Content<'_>) -> Result<Value> {
    // Use a fresh name even after a failed compile on the same thread.
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let tmp = format!("{path}.tmp-{}-{seq}", std::process::id());
    let mut owned = false;
    let mut failed_path = path;
    let mut copy = || -> io::Result<()> {
        let mut input = match content {
            Content::Clone(source) => {
                let old = CString::new(source)?;
                let new = CString::new(tmp.as_bytes())?;
                // SAFETY: both paths remain valid NUL-terminated strings.
                if unsafe { libc::clonefile(old.as_ptr(), new.as_ptr(), 0) } == 0 {
                    owned = true;
                    return Ok(());
                }
                failed_path = source;
                let input = fs::File::open(source)?;
                failed_path = path;
                Some(input)
            }
            Content::Part(_) => None,
        };
        let mut dst = fs::File::options()
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)?;
        owned = true;
        if let Content::Part(data) = content {
            dst.write_all(data)?;
        } else if let Some(input) = input.as_mut() {
            io::copy(input, &mut dst)?;
        }
        Ok(())
    };
    if let Err(err) = copy().and_then(|()| fs::rename(&tmp, path)) {
        if owned {
            let _ = fs::remove_file(&tmp);
        }
        return Ok(io_error(err, failed_path));
    }
    Ok(Value::Null)
}

pub(crate) fn run(action: &str, fields: &Value) -> Result<Value> {
    match action {
        "layout" => Ok(json!([FORMAT, OUTPUT, "metallib/filled.json"])),
        "cut" => Ok(json!(
            Inventory::read(&fields["names"])?
                .cuts
                .contains(text(&fields["stem"])?)
        )),
        "clone" => publish(
            text(&fields["path"])?,
            Content::Clone(text(&fields["src"])?),
        ),
        "commands" => {
            let sdk = text(&fields["sdk"])?;
            Ok(json!([
                ["xcrun", "-sdk", sdk, "metal", "--version"],
                ["xcrun", "-sdk", sdk, "metallib", "--version"],
                ["xcrun", "-sdk", sdk, "--show-sdk-version"],
                ["xcrun", "-sdk", sdk, "--show-sdk-build-version"]
            ]))
        }
        "drop_host_lines" => Ok(json!(drop_host_lines(text(&fields["version"])?))),
        "identity" => Ok(json!(identity(
            text(&fields["record"])?,
            text(&fields["compiler"])?
        ))),
        "candidates" => candidates(fields),
        "samples" => samples(fields),
        "transfers" => transfers(fields),
        "summary" => summary(fields),
        _ => bail!("Unknown Metal cache operation {action}"),
    }
}

fn binary(request: &[u8], inputs: &[&[u8]]) -> Result<Value> {
    let (action, fields): (String, Value) = serde_json::from_slice(request)?;
    match action.as_str() {
        "paths" => {
            let file;
            let (ident, source) = match inputs {
                [ident, source] => (*ident, *source),
                [ident] => {
                    let path = text(&fields["source"])?;
                    file = match fs::read(path) {
                        Ok(data) => data,
                        Err(err) => return Ok(io_error(err, path)),
                    };
                    (*ident, file.as_slice())
                }
                _ => bail!("Missing Metal source"),
            };
            let count = fields["count"]
                .as_u64()
                .context("Missing Metal output count")?;
            paths(
                text(&fields["target"])?,
                ident,
                source,
                usize::try_from(count)?,
            )
        }
        "inspect" => inspect(&fields, inputs),
        "compare" => compare(&fields, inputs),
        "write" => {
            let paths = list(&fields["paths"])?;
            ensure!(
                inputs.len() == paths.len(),
                "the split gave {} libraries, not {}",
                inputs.len(),
                paths.len()
            );
            for (path, bytes) in paths.iter().zip(inputs) {
                let err = publish(text(path)?, Content::Part(bytes))?;
                if !err.is_null() {
                    return Ok(err);
                }
            }
            Ok(Value::Null)
        }
        _ => bail!("Unknown binary Metal cache operation {action}"),
    }
}

/// # Safety
/// The request and each buffer must stay readable for the given lengths
/// through the call. Both arrays must hold count entries. Release the returned
/// JSON string with feo_shader_free exactly once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_shader_mtlcache(
    request: *const u8,
    len: usize,
    data: *const *const u8,
    sizes: *const usize,
    count: usize,
) -> *mut c_char {
    if request.is_null()
        || len > isize::MAX as usize
        || data.is_null()
        || sizes.is_null()
        || count > isize::MAX as usize / size_of::<&[u8]>()
    {
        return ptr::null_mut();
    }
    catch_unwind(|| {
        // SAFETY: the caller guarantees both arrays and the request stay live.
        let (request, data, sizes) = unsafe {
            (
                slice::from_raw_parts(request, len),
                slice::from_raw_parts(data, count),
                slice::from_raw_parts(sizes, count),
            )
        };
        let mut buffers = Vec::with_capacity(count);
        for (&p, &n) in data.iter().zip(sizes) {
            if p.is_null() || n > isize::MAX as usize {
                return None;
            }
            // SAFETY: all inputs remain borrowed from the caller until return.
            buffers.push(unsafe { slice::from_raw_parts(p, n) });
        }
        let reply = match binary(request, &buffers) {
            Ok(value) => (true, value),
            Err(error) => (false, Value::String(error.to_string())),
        };
        CString::new(serde_json::to_vec(&reply).ok()?).ok()
    })
    .ok()
    .flatten()
    .map_or(ptr::null_mut(), CString::into_raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_and_binary_paths_keep_the_v2_format() -> Result<()> {
        assert_eq!(
            drop_host_lines(
                "Target: mac\r\n x\nInstalledDir: here\n  Target: stays\nTarget: again"
            ),
            " x\n  Target: stays\n"
        );
        assert_eq!(
            identity("flags", "linker"),
            "21dfcd99fe05c7d86909700bd8c5111804f39d42edaa5f2bc47b464b558651cd"
        );
        let ident: [u8; 32] = std::array::from_fn(|i| i as u8);
        let stem = "metallib/mac/fa41a055a58dfd786356d4c910d46e209eb9e77d8c31aad7253e1e232673818f";
        assert_eq!(
            paths("mac", &ident, b"\0\xff\xc2\xb5", 3)?,
            json!([
                format!("{stem}.metallib"),
                format!("{stem}_x.metallib"),
                format!("{stem}_x2.metallib")
            ])
        );
        assert!(paths("mac", &ident[..31], b"", 1).is_err());
        Ok(())
    }

    #[test]
    fn cuts_in_either_inventory_and_existing_stamps() -> Result<()> {
        let fields = json!({
            "mac": [
                "0000000000000001_b.metal", "0000000000000001_b.metallib",
                "0000000000000002_b.metal", "0000000000000002_b.metallib",
                "0000000000000003_b.metal", "0000000000000003_bv.metallib",
                "._0000000000000004_b.metal", "0000000000000004_b.metallib"
            ],
            "targets": [
                ["mac","mc","folder",null],
                ["ios","ic","image",[
                    "0000000000000003_b.metallib","0000000000000002_b.metallib",
                    "0000000000000001_b.metallib","0000000000000001_bp.metallib"
                ]]
            ],
            "stamps": {"mc:folder":2, "ic:image":3}
        });
        assert_eq!(
            candidates(&fields)?,
            json!([["ios", "ic:image", ["0000000000000002_b"]]])
        );
        Ok(())
    }

    #[test]
    fn reflection_precedes_sampling_and_uses_stage_order() -> Result<()> {
        let fields = json!({"record":"flags","compiler":"current","stems":["a","b","c"]});
        let ok = br#"{"chain_metal":"flags","chain_compiler":"current","stage":"vs"}"#;
        let old = br#"{"chain_metal":"flags","stage":"vs"}"#;
        assert_eq!(
            inspect(&fields, &[ok, ok, old])?,
            "c has a different or unrecorded Metal compiler"
        );
        let cut = br#"{"chain_metal_cut":true}"#;
        assert_eq!(inspect(&fields, &[ok, cut, cut])?, json!([["a", "vs"]]));
        let plan = samples(&json!({
            "work":"tmp","target":"mac","mac":"old.img",
            "rows":[["a","vs"],["b","ps"],["c","vs"],["d","vs"],["e","ps"]]
        }))?;
        assert_eq!(
            list(&plan)?
                .iter()
                .map(|r| r[0].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["a", "c", "b", "e"]
        );
        assert_eq!(
            plan[0],
            json!([
                "a",
                "old.img/a.metal",
                "tmp/mtlcache-check-a.metal",
                "tmp/mtlcache-check-mac.metallib"
            ])
        );
        Ok(())
    }

    #[test]
    fn malformed_requests_do_not_publish_files() -> Result<()> {
        let bad = binary(br#"["write",{"paths":["",""]}]"#, &[b"piece"]).unwrap_err();
        assert_eq!(bad.to_string(), "the split gave 1 libraries, not 2");
        let missing = binary(
            br#"["paths",{"target":"mac","count":1,"source":""}]"#,
            &[&[0; 32]],
        )?;
        assert_eq!(missing["errno"], libc::ENOENT);
        // SAFETY: invalid pointers and lengths must be rejected before access.
        unsafe {
            assert!(feo_shader_mtlcache(ptr::null(), 0, ptr::null(), ptr::null(), 0).is_null());
            assert!(feo_shader_mtlcache(b"x".as_ptr(), 1, &ptr::null(), &1, 1).is_null());
            assert!(
                feo_shader_mtlcache(b"x".as_ptr(), 1, &b"y".as_ptr(), &usize::MAX, 1).is_null()
            );
        }
        Ok(())
    }
}
