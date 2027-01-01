//! Vulkan and OpenGL roots share a cache policy. A directory's shader
//! contents are keyed separately from its file inventory. A mod contributes
//! only the shader records, so unrelated asset edits leave the cache intact.
use anyhow::{Context, Result, ensure};
use regex::bytes::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fmt::Write,
    fs::File,
    io::{Read, Seek, SeekFrom},
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::LazyLock,
};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Request {
    Content {
        root: PathBuf,
        api: String,
        mvgl: bool,
        archives: Option<HashMap<String, Members>>,
    },
    Roots {
        roots: Vec<(PathBuf, bool)>,
        api: Option<String>,
        provisional: bool,
    },
    Mods {
        api: String,
        digests: Vec<String>,
    },
    Build {
        api: String,
        fixed: bool,
        from_seed: bool,
        first: Option<PathBuf>,
        reuse: bool,
        mods: bool,
    },
    Validator {
        found: bool,
    },
    Publish {
        key: Option<String>,
        stamp: PathBuf,
        note: String,
        reused: bool,
    },
    Translate {
        api: String,
        mac: bool,
        repo: PathBuf,
        sh: PathBuf,
        mac_out: Option<PathBuf>,
    },
}

// Keep the pinned archive decoders for ZIP-backed GRO and compressed MVGL.
// Only their membership result or a digest per selected member crosses FFI.
#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum Members {
    Gro(bool),
    Mvgl(Vec<(String, [u8; 32])>),
}

fn finish(hash: Sha256) -> String {
    hash.finalize()
        .iter()
        .fold(String::with_capacity(64), |mut s, b| {
            write!(s, "{b:02x}").unwrap();
            s
        })
}

// tool_inputs.files_under sorts complete relative path strings (which is
// different from sorting Path components) and never descends through a link.
fn inventory(root: &Path) -> Result<Vec<String>> {
    let mut paths = Vec::new();
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = dir.read_dir() else {
            continue;
        };
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                pending.push(path);
            } else {
                paths.push(
                    path.strip_prefix(root)?
                        .to_str()
                        .context("Invalid UTF-8 in shader path")?
                        .to_owned(),
                );
            }
        }
    }
    paths.sort_unstable();
    Ok(paths)
}

fn open(path: &Path) -> Result<File> {
    // Directory entries include symlinks. Follow file links as the shader
    // readers do, but never block on a special file in an overlay.
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    ensure!(
        file.metadata()?.is_file(),
        "Invalid shader source {}",
        path.display()
    );
    Ok(file)
}

fn loose(hash: &mut Sha256, api: &str, rel: &str, mut file: File, buf: &mut [u8]) -> Result<()> {
    let mut digest = Sha256::new();
    loop {
        let n = file.read(buf)?;
        if n == 0 {
            break;
        }
        digest.update(&buf[..n]);
    }
    hash.update(format!("{api}\0{rel}\0"));
    hash.update(digest.finalize());
    Ok(())
}

fn word(bytes: &[u8]) -> u64 {
    u32::from_le_bytes(bytes[..4].try_into().unwrap()).into()
}

fn at<const N: usize>(file: &File, offset: u64) -> Result<[u8; N]> {
    let mut bytes = [0; N];
    file.read_exact_at(&mut bytes, offset)?;
    Ok(bytes)
}

fn read(file: &mut File, offset: u64, size: u64) -> Result<Vec<u8>> {
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    file.take(size).read_to_end(&mut bytes)?;
    Ok(bytes)
}

const SPIRV: &[u8] = b"\x03\x02\x23\x07";
const CRAB: &[u8] = b"CRAB\x01\0\0\0";

fn whole_module(data: &[u8]) -> bool {
    if data.len() < 24
        || !data.len().is_multiple_of(4)
        || !data.starts_with(SPIRV)
        || word(&data[16..]) != 0
    {
        return false;
    }
    let mut pos = 20;
    while pos < data.len() {
        let words = (word(&data[pos..]) >> 16) as usize;
        if words == 0 {
            return false;
        }
        pos += words * 4;
    }
    pos == data.len()
}

// Walk only recognized container chunks. The pinned decoder visits siblings
// first and then nested chunks in last-in-first-out order. Offsets are keyed.
fn ucfb(hash: &mut Sha256, rel: &str, file: &mut File) -> Result<()> {
    let mut pending = vec![(0, file.metadata()?.len())];
    while let Some((mut pos, limit)) = pending.pop() {
        while pos + 8 <= limit {
            let hdr = at::<8>(file, pos)?;
            let start = pos + 8;
            let end = start + word(&hdr[4..]);
            if end > limit {
                break;
            }
            match &hdr[..4] {
                b"ucfb" | b"BIN_" | b"SHDR" | b"PIPE" | b"VSP_" | b"PSP_" => {
                    pending.push((start, end))
                }
                b"VS__" | b"PS__" if end - start >= 28 => {
                    let h = at::<8>(file, start)?;
                    let size = word(&h);
                    let offset = start + 4;
                    if size == end - offset && &h[4..] == SPIRV {
                        let bytes = read(file, offset, size)?;
                        if bytes.len() as u64 == size && whole_module(&bytes) {
                            hash.update(format!("ucfb\0{rel}\0{offset}\0"));
                            hash.update(Sha256::digest(bytes));
                        }
                    }
                }
                _ => (),
            }
            pos = (end + 3) & !3;
        }
    }
    Ok(())
}

fn standalone(source: &[u8]) -> bool {
    static COMMENTS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s-u)/\*.*?\*/|//[^\r\n]*").unwrap());
    static MAIN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?-u)\bvoid\s+main\s*\(\s*(?:void\s*)?\)\s*\{").unwrap());
    !source.iter().any(|b| matches!(b, 0..=8 | 14..=31 | 127))
        && MAIN.is_match(&COMMENTS.replace_all(source, b" ".as_slice()))
}

// CRAB has an all-or-nothing directory. Validate the whole table before
// emitting even the first shader. Skip compressed entries and non-shaders.
fn crab(hash: &mut Sha256, rel: &str, file: &mut File, gl: bool) -> Result<()> {
    let len = file.metadata()?.len();
    if len < 20 || at::<8>(file, 0)? != CRAB {
        return Ok(());
    }
    let footer = at::<8>(file, len - 8)?;
    let toc = word(&footer);
    if &footer[4..] != b"CAOE" || toc < 8 || toc + 4 > len - 8 {
        return Ok(());
    }
    let mut pos = toc + 4;
    let mut entries = vec![];
    for _ in 0..word(&at::<4>(file, toc)?) {
        if pos + 11 > len - 8 {
            return Ok(());
        }
        let hdr = at::<11>(file, pos)?;
        let (offset, size) = (word(&hdr), word(&hdr[4..]));
        let n = u64::from(u16::from_le_bytes([hdr[9], hdr[10]]));
        pos += 11;
        if pos + n + 4 > len - 8 {
            return Ok(());
        }
        if hdr[8] == 0 && offset >= 8 && offset + size <= toc {
            let bytes = read(file, pos, n)?;
            let name = String::from_utf8_lossy(&bytes)
                .trim_end_matches('\0')
                .to_owned();
            if let Some((_, ext)) = name.rsplit_once('.') {
                let stage = match (gl, ext.to_ascii_lowercase().as_str()) {
                    (true, "vsh" | "vert") => Some("vert"),
                    (true, "fsh" | "frag") => Some("frag"),
                    (true, "glsl") => Some("None"),
                    (false, "spv") => Some(""),
                    _ => None,
                };
                if let Some(stage) = stage {
                    entries.push((offset, size, name, stage))
                }
            }
        }
        pos += n + 4;
    }
    for (offset, size, name, stage) in entries {
        let bytes = read(file, offset, size)?;
        if bytes.len() as u64 != size {
            continue;
        }
        if gl {
            let source = bytes.split(|&b| b == 0).next().unwrap();
            if standalone(source) {
                hash.update(format!("crab\0{rel}\0{stage}\0{name}\0"));
                hash.update(Sha256::digest(source));
            }
        } else if whole_module(&bytes) {
            hash.update(format!("crab\0{rel}\0{name}\0"));
            hash.update(Sha256::digest(bytes));
        }
    }
    Ok(())
}

fn gamemaker(hash: &mut Sha256, rel: &str, path: &Path) -> Result<()> {
    let ini = path.with_file_name("options.ini");
    if !ini.exists() {
        return Ok(());
    }
    let options = read(&mut open(&ini)?, 0, 4096)?;
    if !options
        .windows(b"[LLVM-Switch]".len())
        .any(|w| w == b"[LLVM-Switch]")
    {
        return Ok(());
    }
    let mut file = open(path)?;
    let len = file.metadata()?.len();
    if len < 16 {
        return Ok(());
    }
    let head = at::<16>(&file, 0)?;
    let end = word(&head[4..]) + 8;
    if &head[..4] != b"FORM" || &head[8..12] != b"GEN8" || end > len {
        return Ok(());
    }
    let mut pos = 8;
    while pos + 8 <= end {
        let hdr = at::<8>(&file, pos)?;
        let start = pos + 8;
        pos = start + word(&hdr[4..]);
        if pos > end {
            break;
        }
        if &hdr[..4] != b"SHDR" {
            continue;
        }
        if start + 4 > pos {
            break;
        }
        let count = word(&at::<4>(&file, start)?);
        let table_end = start + 4 + count * 4;
        if table_end > pos {
            break;
        }
        for i in 0..count {
            let record = word(&at::<4>(&file, start + 4 + i * 4)?);
            if record < table_end || record + 16 > pos {
                continue;
            }
            let offsets = at::<8>(&file, record + 8)?;
            for (stage, offset) in [("vert", word(&offsets)), ("frag", word(&offsets[4..]))] {
                if offset < 12 || offset >= end {
                    continue;
                }
                let size = word(&at::<4>(&file, offset - 4)?);
                if offset + size >= end {
                    continue;
                }
                let mut text = read(&mut file, offset, size + 1)?;
                if text.len() as u64 == size + 1 && text.pop() == Some(0) && standalone(&text) {
                    hash.update(format!("gl\0{rel}\0{stage}\0{i}\0"));
                    hash.update(Sha256::digest(text));
                }
            }
        }
        break;
    }
    Ok(())
}

fn extension(rel: &str, wanted: &str) -> bool {
    rel.rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case(wanted))
}

fn vulkan(
    hash: &mut Sha256,
    rel: &str,
    path: &Path,
    archive: Option<&Members>,
    buf: &mut [u8],
) -> Result<()> {
    let mut file = open(path)?;
    let mut head = [0; 8];
    let count = file.read_at(&mut head, 0)?;
    let head = &head[..count];
    if head == CRAB {
        return crab(hash, rel, &mut file, false);
    }
    if head.starts_with(b"ucfb") {
        return ucfb(hash, rel, &mut file);
    }
    if head.starts_with(SPIRV)
        || head.starts_with(b"@FSL")
        || head == 0x0a11_da1au64.to_le_bytes()
        || extension(rel, "dtz")
        || matches!(archive, Some(Members::Gro(true)))
    {
        loose(hash, "vk", rel, file, buf)?;
    }
    Ok(())
}

fn content(
    root: &Path,
    api: &str,
    mvgl: bool,
    archives: Option<HashMap<String, Members>>,
) -> Result<Value> {
    let mut hash = Sha256::new();
    if !matches!(api, "gl" | "vk") {
        return Ok(json!(finish(hash)));
    }
    let paths = inventory(root)?;
    let archives = if let Some(archives) = archives {
        archives
    } else {
        let candidates: Vec<_> = paths
            .iter()
            .filter(|p| {
                ((api == "vk" && extension(p, "gro"))
                    || (api == "gl" && mvgl && extension(p, "mvgl")))
                    && root.join(p).is_file()
            })
            .collect();
        if !candidates.is_empty() {
            return Ok(json!(candidates));
        }
        HashMap::new()
    };
    let mut buf = vec![0; 1 << 16];
    for rel in paths {
        let path = root.join(&rel);
        let archive = archives.get(&rel);
        let step = if api == "vk" {
            vulkan(&mut hash, &rel, &path, archive, &mut buf)
        } else {
            let low = rel.to_ascii_lowercase();
            if [".vert", ".frag", ".glsl", ".vs", ".fs"]
                .iter()
                .any(|ext| low.ends_with(ext))
            {
                open(&path).and_then(|f| loose(&mut hash, "gl", &rel, f, &mut buf))
            } else {
                if low.rsplit('/').next() == Some("game.win") {
                    gamemaker(&mut hash, &rel, &path)?;
                } else if low.ends_with(".bar") {
                    crab(&mut hash, &rel, &mut open(&path)?, true)?;
                } else if let Some(Members::Mvgl(members)) = archive {
                    for (name, digest) in members {
                        hash.update(format!("mvgl\0{rel}\0{name}\0"));
                        hash.update(digest);
                    }
                }
                continue;
            }
        };
        if step.is_err() {
            hash.update(format!("err\0{rel}\0"))
        }
    }
    Ok(json!(finish(hash)))
}

impl Request {
    pub(crate) fn plan(self) -> Result<Value> {
        match self {
            Self::Content {
                root,
                api,
                mvgl,
                archives,
            } => content(&root, &api, mvgl, archives),
            Self::Roots {
                roots,
                api,
                provisional,
            } => {
                let mut out = Vec::new();
                for (i, (path, dir)) in roots.into_iter().enumerate() {
                    if !dir {
                        out.push(json!(["files", i]));
                        continue;
                    }
                    out.push(json!([if provisional { "stat" } else { "tree" }, i]));
                    if let Ok(st) = path.metadata()
                        && st.is_file()
                    {
                        let ns =
                            i128::from(st.mtime()) * 1_000_000_000 + i128::from(st.mtime_nsec());
                        out.push(json!(["romfs-image", [st.len(), i64::try_from(ns)?]]));
                    } else if matches!(api.as_deref(), Some("gl" | "vk")) {
                        out.push(json!(["shader-content", i]));
                    }
                }
                Ok(json!(out))
            }
            Self::Mods { api, digests } => {
                let empty = finish(Sha256::new());
                let mut indexes = Vec::new();
                let mut inputs = Vec::new();
                for (i, digest) in digests.into_iter().enumerate() {
                    if digest != empty {
                        indexes.push(i);
                        inputs.push(("mod-shader-content", &api, digest));
                    }
                }
                Ok(json!([indexes, inputs]))
            }
            Self::Build {
                api,
                fixed,
                from_seed,
                first,
                reuse,
                mods,
            } => {
                let (name, compiler) = match api.as_str() {
                    "gl" if fixed => ("GL", json!(["option", "fixed-function"])),
                    "gl" => ("GL", json!(["cmd", ["glslangValidator", "--version"]])),
                    "vk" => ("Vulkan", json!(["cmd", ["spirv-opt", "--version"]])),
                    _ => anyhow::bail!("Unknown Mac shader API"),
                };
                let seed_only = from_seed && !first.is_some_and(|p| p.exists());
                Ok(json!({
                    "name": name,
                    "stage": format!("{name} shaders"), "step": "checking the inputs",
                    "check": api == "gl" && !fixed && !seed_only,
                    "mods": mods && !fixed,
                    "compiler": reuse.then_some(compiler),
                    "options": if fixed { vec!["--fixed-function"] } else { vec![] },
                }))
            }
            Self::Validator { found } => {
                ensure!(
                    found,
                    "glslangValidator not found (brew install glslang): it compiles an OpenGL game's GLSL shaders"
                );
                Ok(Value::Null)
            }
            Self::Publish {
                key,
                stamp,
                note,
                reused,
            } => {
                // Seed reuse may repair a missing key, but an existing stamp
                // must survive. Fresh translations publish after inspection.
                if let Some(key) = key.filter(|k| !k.is_empty()) {
                    let body = format!("{key}\n{note}\n");
                    if reused {
                        if !stamp.is_file() {
                            let _ = std::fs::write(&stamp, body);
                        }
                    } else {
                        std::fs::write(&stamp, body)?;
                    }
                }
                Ok(if reused {
                    json!(format!("{note}, reused (inputs unchanged)"))
                } else {
                    json!(note)
                })
            }
            Self::Translate {
                api,
                mac,
                repo,
                sh,
                mac_out,
            } => {
                ensure!(mac, "Only Mac shader output is supported");
                ensure!(
                    matches!(api.as_str(), "gl" | "vk"),
                    "Unknown Mac shader API"
                );
                let out = mac_out.unwrap_or(sh);
                let script = repo.join(format!("dm/gfx/tools/{api}_shaders.py"));
                Ok(json!([out, script]))
            }
        }
    }
}
