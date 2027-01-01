//! Mac build decisions at the points where the driver acquires new facts.
//! No title objects, environment maps or file handles cross this boundary.
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    ffi::{CStr, CString, c_char},
    fmt::Write as _,
    panic::catch_unwind,
    ptr,
};

// Match json.dumps(..., ensure_ascii=True) in persisted UE stamps,
// the profile search path and mod scan arguments. Serde has already
// escaped control characters. Python also escapes DEL and surrogate pairs.
pub(crate) fn append_ascii(out: &mut String, value: &impl serde::Serialize) -> Result<()> {
    for unit in serde_json::to_string(value)?.encode_utf16() {
        if unit < 127 {
            out.push(char::from(unit as u8));
        } else {
            write!(out, "\\u{unit:04x}")?;
        }
    }
    Ok(())
}

pub(crate) fn path_list(paths: &[String]) -> Result<String> {
    let mut out = String::from("[");
    for (index, path) in paths.iter().enumerate() {
        if index != 0 {
            out.push_str(", ");
        }
        append_ascii(&mut out, path)?;
    }
    out.push(']');
    Ok(out)
}

#[derive(Deserialize)]
enum NoSplit {}

#[derive(Deserialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
enum Request {
    Target {
        platform: String,
        sign: bool,
        prebake: bool,
        keep: bool,
    },
    Titles {
        wanted: String,
        expected: String,
    },
    Selected {
        app: u64,
        expected: Option<u64>,
        external: bool,
        dlc: usize,
        package: Option<String>,
        folder: String,
    },
    Extraction {
        existing: bool,
        versions: usize,
        sizes: Vec<u64>,
        free: f64,
        dlc: bool,
        pack: bool,
        provisional: bool,
        heap: bool,
    },
    Profile {
        id: String,
        provisional: bool,
        derived: bool,
        mapped: bool,
        versions: Vec<(String, bool)>,
        package: String,
        need: Vec<String>,
        mismatches: Vec<String>,
    },
    Graphics(Graphics),
    Pipeline(Pipeline),
    Cli(crate::driver_cli::Request),
    Main(crate::driver_main::Request),
    Mac(Box<crate::driver_app::Request>),
    DriverStep(crate::driver_stages::Step),
    Chain(Box<crate::driver_chain::Request>),
    External(Box<crate::driver_external::Request>),
    Fingerprint(Box<crate::driver_fingerprint::Request>),
    Layers(Box<crate::driver_layers::Request>),
    Regions(Box<crate::driver_regions::Request>),
    Reports(Box<crate::driver_reports::Request>),
    Survey(Box<crate::driver_survey::Request>),
    Addons(Box<crate::driver_addons::Request>),
    Capture(Box<crate::driver_capture::Request>),
    Mods(Box<crate::driver_mods::Request>),
    Nvn(Box<crate::driver_nvn::Request>),
    Selection(Box<crate::driver_selection::Request>),
    Siblings(Box<crate::driver_siblings::Request>),
    Ue(Box<crate::driver_ue::Request>),
    Process(Box<crate::driver_process::Request>),
    Hostplan(Box<crate::driver_hostplan::Request>),
    Splitops(Box<crate::driver_splitops::Request>),
    Compileplan(Box<crate::driver_compileplan::Request>),
    Captureplan(Box<crate::driver_captureplan::Request>),
    Profileplan(Box<crate::driver_profileplan::Request>),
    Language(crate::driver_local::Language),
    Manifest {
        action: String,
        request: Value,
    },
    Versions(Value),
    Library {
        job: Box<crate::driver_lib::Job<NoSplit>>,
        #[serde(default)]
        counters: crate::driver_lib::Session,
    },
}

fn title(s: &str, flag: &str) -> Result<Option<u64>> {
    if s.is_empty() {
        return Ok(None);
    }
    ensure!(
        s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit()),
        "{flag} takes a title ID, 16 hex digits: {s}"
    );
    Ok(Some(u64::from_str_radix(s, 16)?))
}

#[derive(Deserialize)]
struct Graphics {
    detected: String,
    evidence: String,
    sources: Vec<String>,
    shaderless: bool,
    derived: bool,
    play: bool,
    runtime: bool,
    pack: bool,
    gl: bool,
    vk: bool,
    seen: bool,
}

impl Graphics {
    fn plan(&self) -> Result<Value> {
        let gfx = if self.shaderless && !self.derived {
            "none"
        } else {
            &self.detected
        };
        let nvn = gfx == "nvn";
        ensure!(!self.play || nvn, "--glslc-play requires an NVN game");
        ensure!(
            !self.runtime || (!self.pack && matches!(gfx, "nvn" | "none")),
            "--nvn-runtime requires --platform mac and an NVN game"
        );
        let has = |k| self.sources.iter().any(|name| name == k);
        let glslc = nvn && has("glslc_capture");
        let vkcap = gfx == "vulkan" && (self.vk || has("vk_capture"));
        let glcap = gfx == "gl" && !has("gl_fixed") && (self.gl || has("gl_capture"));
        let hybrid = nvn && self.gl;
        let uedec = nvn && has("ue_decode");
        let api = match gfx {
            "vulkan" => Some(("Vulkan", "vk")),
            "gl" => Some(("OpenGL", "gl")),
            _ => None,
        };
        let message = api.map(|(api, tool)| format!(
            "{api} game ({}): {tool}_shaders.py translates the shaders instead of the NVN shader chain", self.evidence));
        // The renderer announcement precedes an incompatible --seen-shaders
        // diagnostic. Tool checks precede the source-by-source messages.
        let error = (self.seen && !matches!(gfx, "nvn" | "none")).then(|| format!(
            "--seen-shaders is for NVN games: this one is {gfx}, whose shaders build whole in minutes"));
        let notes: Vec<_> = [
            (glslc, "glslc_capture"),
            (nvn && has("glslc_serve"), "glslc_serve"),
            (vkcap, "vk_capture"),
            (glcap, "gl_capture"),
            (uedec, "ue_decode"),
            (nvn && has("oodle_packs"), "oodle_packs"),
            (nvn && has("ue_legacy"), "ue_legacy"),
        ]
        .into_iter()
        .filter_map(|(enabled, name)| enabled.then_some(name))
        .collect();
        // Hybrid NVN requires both a GL capture and an extra GL build.
        let steps = [glslc, vkcap, glcap, uedec, nvn]
            .into_iter()
            .filter(|&v| v)
            .count()
            + 2 * usize::from(hybrid);
        Ok(
            json!({"gfx":gfx, "message":message, "error":error, "metal":nvn, "notes":notes, "steps":steps,
                  "captures":[glslc,vkcap,glcap,hybrid,uedec]}),
        )
    }
}

#[derive(Deserialize)]
struct Pipeline {
    #[serde(default)]
    output_file: bool,
    #[serde(default)]
    patches: bool,
    #[serde(default)]
    glcap: bool,
    #[serde(default)]
    vkcap: bool,
    #[serde(default)]
    dlc: bool,
    #[serde(default)]
    raw_input: bool,
    app: u64,
    pack: bool,
    child: bool,
    selected: bool,
    named: bool,
    control: String,
    bundle: String,
    existing: bool,
    version: String,
    update: bool,
    provisional: bool,
    derived: bool,
    heap: bool,
    regions: bool,
    seed: bool,
    resplit: bool,
    gfx: String,
    sources: Vec<String>,
    damaged: bool,
    glslc: bool,
    gl_want: bool,
    hybrid: bool,
    uedec: bool,
    runtime: bool,
    seen: bool,
}

impl Pipeline {
    fn plan(&self) -> Result<Value> {
        if self.pack && !self.named {
            let control = &self.control;
            ensure!(
                !self.existing,
                "no game name in {control} or the game profile: give --app-name"
            );
            bail!(
                "no game name in the base extraction ({control}; an older extraction did not save it: delete extract/ and run again, or give --app-name)"
            );
        }
        let id = self
            .bundle
            .trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c));
        let bundle = if id.is_empty() {
            format!("org.nxnative.{:016x}", self.app)
        } else {
            id.to_owned()
        };
        let update = self.pack && self.update && !(self.existing && self.version == "v0");
        let own = self.provisional || self.derived;
        let nvn = self.gfx == "nvn";
        let shader = match self.gfx.as_str() {
            "none" => "none",
            "vulkan" => "vk",
            "gl" => "gl",
            _ if self.seed && !self.resplit => "seed",
            _ => "split",
        };
        let decoder = self
            .sources
            .iter()
            .any(|name| matches!(name.as_str(), "oodle_packs" | "ue_legacy" | "glslc_serve"));
        let fixed = self.sources.iter().any(|name| name == "gl_fixed");
        // A nested build returns its artifacts before building a host. A
        // selected standalone program suppresses sibling runs, but not app
        // assembly. Profile rows can still change during capture or split.
        let output = match (self.pack, self.child) {
            (true, true) => "app_child",
            (false, true) => "run_child",
            (true, false) => "app",
            (false, false) => "run",
        };
        Ok(json!({
            "inputs": {
                "seed":self.seed, "resplit":self.resplit, "output_file":self.output_file,
                "patches":self.patches, "glslc":self.glslc, "glcap":self.glcap, "vkcap":self.vkcap,
                "uedec":self.uedec,"dlc":self.dlc,"seen":self.seen, "nvn":nvn, "raw_input":self.raw_input
            },
            "initial":{"hybrid":self.hybrid, "wanted":self.gl_want, "decoder":decoder},
            "bundle":bundle, "update":update, "output":output,
            "own":own, "heap":self.provisional && self.heap, "regions":own && self.regions,
            "capture_gl":own && !self.gl_want, "probe_gl":own && self.glslc && !self.hybrid,
            "probe_ue":nvn && !self.uedec, "shader":shader, "decoder":decoder,
            "relaxed":own || self.damaged, "retry_gl":!fixed && !self.seed,
            "discover":self.provisional && !self.selected && !self.child && !self.seed,
            "siblings":!self.child && (self.pack || !self.selected),
            "partial":nvn && self.seen, "runtime":nvn && self.runtime && !self.pack,
        }))
    }
}

fn plan(bytes: &[u8]) -> Result<Value> {
    match serde_json::from_slice(bytes)? {
        Request::Target {
            platform,
            sign,
            prebake,
            keep,
        } => {
            let pack = match platform.as_str() {
                "mac" => false,
                "mac-app" => true,
                _ => bail!("Unsupported Mac build target {platform}"),
            };
            ensure!(
                pack || !sign,
                "--mac-sign signs the Mac app: it needs --platform mac-app"
            );
            ensure!(
                pack || !prebake,
                "--prebake makes the Mac app's prewarm pipelines: it needs --platform mac-app"
            );
            let suffix = if pack {
                " and the app is made of clones of them"
            } else {
                ""
            };
            let note = (!keep).then(|| {
                format!("keeping the extracted game files all the same: the game runs from them on the Mac{suffix}")
            });
            Ok(json!([pack, note]))
        }
        Request::Titles { wanted, expected } => Ok(json!([
            title(&wanted, "--title-id / TITLE_ID")?,
            title(&expected, "--expect-title-id")?
        ])),
        Request::Selected {
            app,
            expected,
            external,
            dlc,
            package,
            folder,
        } => {
            if let Some(expected) = expected {
                ensure!(
                    app == expected,
                    "selected program title ID {app:016X} does not match expected {expected:016X} (--expect-title-id)"
                );
            }
            if external && dlc > 0 {
                if let Some(package) = package {
                    bail!(
                        "--aoc-dir requires a NUP without embedded DLC: {package} lists {dlc} DLC"
                    );
                }
                bail!("--aoc-dir requires a dump folder without DLC of its own: {folder}/dlc");
            }
            Ok(Value::Null)
        }
        Request::Extraction {
            existing,
            versions,
            sizes,
            free,
            dlc,
            pack,
            provisional,
            heap,
        } => {
            // Each merged image needs its full size, even on APFS. Reserve an
            // extra six GiB for shader output and scratch. The caller only
            // checks for already materialized versions on a shortfall.
            let bytes = sizes.into_iter().map(u128::from).sum::<u128>();
            let required = bytes as f64 / (1u64 << 30) as f64 + 6.;
            let short = (free < required).then(|| format!("{required:.0}"));
            let extracts = if existing { 0 } else { versions };
            let steps = extracts
                .checked_add(3 + usize::from(pack) + usize::from(dlc))
                .context("Too many versions")?;
            Ok(json!([short, provisional && heap, steps]))
        }
        Request::Profile {
            id,
            provisional,
            derived,
            mapped,
            mut versions,
            package,
            need,
            mismatches,
        } => {
            let mut reason = None;
            if !mismatches.is_empty() {
                let detail = mismatches.join("; ");
                ensure!(
                    !provisional,
                    "not the builds provisional game profile {id} registers: {detail}"
                );
                reason = Some(format!(
                    "module build IDs differ from the versions tagged in game profile {id}: {detail}"
                ));
                versions.retain(|(v, _)| *v == package);
            }
            let first = versions.first().context("Missing package version")?;
            let (base, _) = versions.iter().find(|(_, base)| *base).unwrap_or(first);
            let shaders = if derived || reason.is_some() || !mapped {
                versions.iter().map(|(v, _)| v.clone()).collect()
            } else {
                need
            };
            Ok(json!([reason, shaders, base]))
        }
        Request::Graphics(g) => g.plan(),
        Request::Pipeline(p) => p.plan(),
        Request::Cli(request) => request.plan(),
        Request::Language(request) => request.plan(),
        Request::Manifest { action, request } => {
            crate::driver_local::manifest(&action, &request, bytes.len())
        }
        Request::Main(request) => request.plan(),
        Request::Mac(request) => request.plan(),
        Request::DriverStep(step) => step.advance(),
        Request::Chain(request) => request.plan(),
        Request::External(request) => request.plan(),
        Request::Fingerprint(request) => request.plan(),
        Request::Layers(request) => request.plan(),
        Request::Regions(request) => request.plan(),
        Request::Reports(request) => request.plan(),
        Request::Survey(request) => request.plan(),
        Request::Addons(request) => request.plan(),
        Request::Capture(request) => request.plan(),
        Request::Mods(request) => request.plan(),
        Request::Nvn(request) => request.plan(),
        Request::Selection(request) => request.plan(),
        Request::Siblings(request) => request.plan(),
        Request::Ue(request) => request.plan(),
        Request::Profileplan(request) => request.plan(),
        Request::Captureplan(request) => request.plan(),
        Request::Compileplan(request) => request.plan(),
        Request::Splitops(request) => request.plan(),
        Request::Hostplan(request) => request.plan(),
        Request::Process(request) => request.plan(),
        Request::Versions(request) => {
            // The bridge injects one additional field into the CLI payload.
            let bound = crate::versions::LIMIT + br#""stage": "versions", "#.len() as u64;
            ensure!(bytes.len() as u64 <= bound, "Oversized version request");
            crate::versions::plan(request)
        }
        Request::Library { job, mut counters } => {
            let value = counters.request(*job, |never| match never {})?;
            Ok(json!([value, counters]))
        }
    }
}

/// # Safety
/// The caller keeps a NUL-terminated JSON request live and immutable until
/// return and releases each non-null reply once via feo_driver_build_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_driver_build(request: *const c_char) -> *mut c_char {
    if request.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: ctypes holds the immutable bytes for the lifetime of the call.
    let bytes = unsafe { CStr::from_ptr(request) }.to_bytes();
    reply(|| plan(bytes))
}

pub(crate) fn reply(build: impl FnOnce() -> Result<Value> + std::panic::UnwindSafe) -> *mut c_char {
    catch_unwind(|| {
        let reply = match build() {
            Ok(value) => serde_json::to_vec(&(true, value)),
            Err(error) => serde_json::to_vec(&(false, error.to_string())),
        };
        CString::new(reply.ok()?).ok()
    })
    .ok()
    .flatten()
    .map_or(ptr::null_mut(), CString::into_raw)
}

/// # Safety
/// Pass only null or a live, unmodified result of feo_driver_build,
/// feo_profile_headers, feo_driver_shader_rows or feo_driver_formats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_driver_build_free(value: *mut c_char) {
    if !value.is_null() {
        // SAFETY: the caller returns unique ownership of this allocation.
        drop(unsafe { CString::from_raw(value) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renderer_paths_and_stage_costs() -> Result<()> {
        let sources = [
            "glslc_capture",
            "vk_capture",
            "gl_capture",
            "gl_fixed",
            "ue_decode",
        ];
        for mask in 0..256 {
            for gfx in ["nvn", "gl", "vulkan"] {
                let mut row = Graphics {
                    detected: gfx.into(),
                    evidence: "test".into(),
                    sources: sources
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| mask & (1 << i) != 0)
                        .map(|(_, k)| k.to_string())
                        .collect(),
                    shaderless: mask & 32 != 0,
                    derived: false,
                    play: false,
                    runtime: false,
                    pack: false,
                    gl: mask & 64 != 0,
                    vk: mask & 128 != 0,
                    seen: false,
                };
                let result = row.plan()?;
                let expected = if row.shaderless {
                    0
                } else {
                    match gfx {
                        "nvn" => 1 + (mask & 1) + ((mask >> 4) & 1) + 2 * i32::from(row.gl),
                        "gl" => i32::from(mask & 8 == 0 && mask & 68 != 0),
                        _ => i32::from(mask & 130 != 0),
                    }
                };
                assert_eq!(result["steps"], expected);
                row.derived = true;
                assert_eq!(row.plan()?["gfx"], gfx);
            }
        }
        Ok(())
    }

    #[test]
    fn boundaries_and_error_priority() -> Result<()> {
        assert_eq!(title("ffffffffffffffff", "id")?, Some(u64::MAX));
        assert_eq!(title("", "id")?, None);
        for bad in ["０000000000000000", "0123456789abcdef ", "+123456789abcdef"] {
            assert!(title(bad, "id").is_err());
        }
        let request = br#"{"stage":"selected","app":1,"expected":2,"external":true,
                         "dlc":1,"package":"fixture","folder":"input"}"#;
        assert!(
            plan(request)
                .unwrap_err()
                .to_string()
                .contains("--expect-title-id")
        );
        assert!(plan(b"{}").is_err());
        Ok(())
    }
}
