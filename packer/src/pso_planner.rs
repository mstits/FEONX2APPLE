//! Offline Metal pipeline planning for one complete batch at a time.
//! Keep library order, entry order and the bool/uint distinction intact.
//! The first entry matters because metal-tt only specializes that entry in place.
use crate::{check_formats::MAX_INDEX, shaders::Image};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, value::RawValue};
use std::{
    collections::{HashMap, HashSet},
    fs::{File, OpenOptions},
    io::{self, BufWriter, Read, Write},
    os::unix::fs::{FileExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

type Declarations = Vec<(String, Vec<String>)>;
type Base = [String; 4];
type Compute = Vec<String>;
type Constants = HashMap<String, (u32, Constant)>;

#[derive(Deserialize, Serialize, Clone, Copy, PartialEq)]
#[serde(untagged)]
enum Constant {
    Bool(bool),
    UInt(u32),
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(super) struct Request {
    action: String,
    pub(super) root: PathBuf,
    pub(super) path: PathBuf,
    file: String,
    chain: String,
    pairs: Vec<[String; 2]>,
    zero: bool,
    vertex: Value,
    libraries: Vec<String>,
    manifest: HashSet<String>,
    pub(super) bases: Vec<Base>,
    pub(super) computes: Vec<Compute>,
    pub(super) sparse_bases: HashSet<Base>,
    pub(super) sparse_computes: HashSet<Compute>,
    values: Constants,
    sparse_id: u32,
    pool_id: u32,
}

// Each record ends in ENDT, even when it has no tags. Operate on slices
// within that record so corrupt lengths cannot bleed into another entry.
fn take<'a>(src: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    let (head, tail) = src
        .split_at_checked(n)
        .context("Truncated Metal metadata")?;
    *src = tail;
    Ok(head)
}
fn u16le(src: &mut &[u8]) -> Result<usize> {
    Ok(u16::from_le_bytes(take(src, 2)?.try_into()?) as usize)
}
fn u32le(src: &mut &[u8]) -> Result<usize> {
    Ok(u32::from_le_bytes(take(src, 4)?.try_into()?) as usize)
}
fn tag<'a>(mut src: &'a [u8], wanted: &[u8; 4]) -> Result<Option<&'a [u8]>> {
    let mut found = None;
    loop {
        let name = take(&mut src, 4)?;
        if name == b"ENDT" {
            return Ok(found);
        }
        let size = u16le(&mut src)?;
        let value = take(&mut src, size)?;
        if name == wanted {
            found = Some(value);
        }
    }
}
fn constant_names(mut src: &[u8]) -> Result<Vec<String>> {
    let count = u16le(&mut src)?;
    let mut names = Vec::new();
    for _ in 0..count {
        let end = src
            .iter()
            .position(|&b| b == 0)
            .context("Unterminated function constant")?;
        names.push(str::from_utf8(take(&mut src, end)?)?.to_owned());
        take(&mut src, 5)?; // NUL, data type, two-byte index, flag
    }
    Ok(names)
}
fn declarations(data: &[u8]) -> Result<Declarations> {
    ensure!(
        data.starts_with(b"MTLB") && data.len() >= 0x58,
        "Not a Metal library"
    );
    let offset = |i: usize| u64::from_le_bytes(data[i..i + 8].try_into().unwrap()) as usize;
    let mut names = data.get(offset(0x18)..).context("Missing function list")?;
    let mut public = data
        .get(offset(0x28)..)
        .and_then(|b| b.get(..offset(0x30)))
        .context("Missing public metadata")?;
    let count = u32le(&mut names)?;
    let mut entries = Vec::new();
    let mut positions = HashMap::new();
    for _ in 0..count {
        // The size word counts itself only in the function list.
        let size = u32le(&mut names)?
            .checked_sub(4)
            .context("Invalid function size")?;
        let name = tag(take(&mut names, size)?, b"NAME")?.context("Missing Metal function name")?;
        let name = str::from_utf8(name)?.trim_end_matches('\0');
        let size = u32le(&mut public)?;
        let constants = tag(take(&mut public, size)?, b"CNST")?
            .map(constant_names)
            .transpose()?
            .unwrap_or_default();
        let index = *positions.entry(name).or_insert(entries.len());
        let row = (name.to_owned(), constants);
        if index == entries.len() {
            entries.push(row);
        } else {
            entries[index] = row;
        }
    }
    ensure!(
        public.is_empty(),
        "Public metadata does not match the function list"
    );
    Ok(entries)
}

pub(super) fn regular(path: &Path) -> Result<File> {
    // real_libraries stages links to the original objects when no copy is
    // necessary. Allow those links but never wait on a non-regular file.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    ensure!(file.metadata()?.is_file(), "Expected a regular Metal input");
    Ok(file)
}

pub(super) struct Library<'a> {
    root: &'a Path,
    pub(super) image: Option<Image>,
    declared: HashMap<String, Option<Declarations>>,
}
impl<'a> Library<'a> {
    pub(super) fn open(root: &'a Path) -> Result<Self> {
        let image = if root.is_file() {
            Some(Image::from_file(regular(root)?, root, MAX_INDEX)?)
        } else {
            None
        };
        Ok(Self {
            root,
            image,
            declared: HashMap::new(),
        })
    }

    pub(super) fn bytes(&self, name: &str, limit: u64) -> Result<Vec<u8>> {
        ensure!(
            !matches!(name, "" | "." | "..") && !name.contains(['/', '\\', '\0']),
            "Invalid shader file name"
        );
        let Some(img) = &self.image else {
            let mut bytes = Vec::new();
            regular(&self.root.join(name))?
                .take(limit)
                .read_to_end(&mut bytes)?;
            return Ok(bytes);
        };
        let root = img.entry(0);
        let mut lo = root.start as usize;
        let end = lo + root.size as usize;
        let mut hi = end;
        while lo < hi {
            let mid = (lo + hi) / 2;
            if img.entry(mid).name < name.as_bytes() {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        ensure!(lo < end, "Missing shader input");
        let item = img.entry(lo);
        ensure!(
            item.name == name.as_bytes() && !item.directory && !item.damaged,
            "Missing or damaged shader input"
        );
        let mut data = vec![0; item.size.min(limit) as usize];
        img.file.read_exact_at(&mut data, item.start)?;
        Ok(data)
    }
    fn constants(&self, name: &str) -> Result<Declarations> {
        // The reference scans only the first MiB of each library.
        declarations(&self.bytes(name, 1 << 20)?)
    }
    fn load(&mut self, lib: &str) {
        if !self.declared.contains_key(lib) {
            let rows = self.constants(&format!("{lib}.metallib")).ok();
            self.declared.insert(lib.to_owned(), rows);
        }
    }
    fn entries(&self, lib: &str) -> Option<&Declarations> {
        self.declared.get(lib)?.as_ref()
    }
    pub(super) fn declares_sparse(&mut self, lib: &str, entry: &str) -> bool {
        self.load(lib);
        self.entries(lib)
            .and_then(|rows| lookup(rows, entry))
            .is_some_and(|(_, constants)| constants.iter().any(|s| s == "dm_sparse_off"))
    }
    fn reflection(&self, lib: &str, chain: &str) -> Option<Value> {
        let bytes = self.bytes(&format!("{lib}.json"), 64 << 20).ok()?;
        let value: Value = serde_json::from_slice(&bytes).ok()?;
        (value.get("chain")?.as_str()? == chain).then_some(value)
    }
}

fn truth(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(x) => *x,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}
fn vertex_entry(v: &Value, zero: bool) -> Option<&str> {
    let field = if zero && truth(&v["entry_z"]) {
        "entry_z"
    } else {
        "entry"
    };
    v["pull"][field]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| v[field].as_str())
}
fn entry(v: &Value) -> &str {
    v["entry"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("main0")
}

// A reflection can be large. Keep only the fields needed by the pair loop.
struct Reflection {
    mesh: bool,
    pull: bool,
    inputs: bool,
    layer: bool,
    primitive: bool,
    vertex: Option<String>,
    fragment: String,
    early: Option<String>,
}
impl Reflection {
    fn new(v: Value, zero: bool) -> Self {
        Self {
            mesh: truth(&v["mesh_stage"]),
            pull: v["pull"].is_object(),
            inputs: truth(&v["vertex_inputs"]),
            layer: truth(&v["layer_out"]),
            primitive: truth(&v["raster"]["primitive_id"]),
            vertex: vertex_entry(&v, zero).map(String::from),
            fragment: entry(&v).to_owned(),
            early: v["entry_early"].as_str().map(String::from),
        }
    }
}
fn lookup<'a>(declared: &'a Declarations, entry: &str) -> Option<(usize, &'a [String])> {
    declared
        .iter()
        .enumerate()
        .find(|(_, x)| x.0 == entry)
        .map(|(i, x)| (i, x.1.as_slice()))
}
fn supported(constants: &[String], values: &Constants) -> bool {
    constants.iter().all(|c| values.contains_key(c))
}

#[derive(Serialize, Default)]
struct RenderSkips {
    reflection: usize,
    mesh: usize,
    #[serde(rename = "stage inputs")]
    inputs: usize,
    library: usize,
    layer: usize,
    #[serde(rename = "primitive ID")]
    primitive: usize,
    entry: usize,
}
fn plan(req: &Request, lib: &mut Library<'_>) -> (Vec<Base>, Vec<[String; 2]>, RenderSkips) {
    let mut refs = HashMap::new();
    let mut seen = HashSet::new();
    let mut bases = Vec::new();
    let mut rest = Vec::new();
    let mut left = RenderSkips::default();
    for pair @ [vk, fk] in &req.pairs {
        for key in [vk, fk] {
            refs.entry(key).or_insert_with(|| {
                lib.reflection(&format!("{key}_b"), &req.chain)
                    .map(|v| Reflection::new(v, req.zero))
            });
        }
        let (Some(v), Some(f)) = (&refs[vk], &refs[fk]) else {
            left.reflection += 1;
            continue;
        };
        if v.mesh {
            left.mesh += 1;
            continue;
        }
        if !v.pull && v.inputs {
            left.inputs += 1;
            continue;
        }
        if v.layer {
            left.layer += 1;
            continue;
        }
        if f.primitive {
            left.primitive += 1;
            continue;
        }
        let vl = format!("{vk}{}", if v.pull { "_bp" } else { "_b" });
        let fl = format!("{fk}_b");
        lib.load(&vl);
        lib.load(&fl);
        let (Some(vf), Some(ff)) = (lib.entries(&vl), lib.entries(&fl)) else {
            left.library += 1;
            continue;
        };
        let Some(ve) = v.vertex.as_deref() else {
            left.entry += 1;
            continue;
        };
        let (Some((_, vc)), Some((_, fc))) = (lookup(vf, ve), lookup(ff, &f.fragment)) else {
            left.entry += 1;
            continue;
        };
        if !supported(vc, &req.values) || !supported(fc, &req.values) {
            rest.push(pair.clone());
            continue;
        }
        let early = f
            .early
            .as_deref()
            .filter(|e| lookup(ff, e).is_some_and(|(_, cs)| supported(cs, &req.values)));
        for fe in std::iter::once(f.fragment.as_str()).chain(early) {
            let base = [vl.clone(), ve.to_owned(), fl.clone(), fe.to_owned()];
            if seen.insert(base.clone()) {
                bases.push(base);
            }
        }
    }
    (bases, rest, left)
}

#[derive(Serialize, Default)]
struct ComputeSkips {
    reflection: usize,
    library: usize,
    entry: usize,
    constants: usize,
}

fn compute(req: &Request, lib: &mut Library<'_>) -> (Vec<Compute>, ComputeSkips) {
    let mut left = ComputeSkips::default();
    let mut unique = HashSet::new();
    let mut pipes = Vec::new();
    for name in &req.libraries {
        let metadata = lib
            .reflection(name, &req.chain)
            .filter(|r| r.get("stage").is_none_or(|s| s == "cs"));
        let Some(metadata) = metadata else {
            left.reflection += 1;
            continue;
        };
        let function = entry(&metadata);
        lib.load(name);
        let Some(fs) = lib.entries(name) else {
            left.library += 1;
            continue;
        };
        let Some((_, values)) = lookup(fs, function) else {
            left.entry += 1;
            continue;
        };
        if !supported(values, &req.values) {
            left.constants += 1;
            continue;
        }
        if !unique.insert(name) {
            continue;
        }
        let pipe = vec![name.clone(), function.to_owned()];
        pipes.push(pipe);
        if req.manifest.contains(name) && values.iter().any(|v| v == "dm_pool_mark_off") {
            pipes.push(vec![
                name.clone(),
                function.to_owned(),
                "pool_mark_off".into(),
            ]);
        }
    }
    (pipes, left)
}

pub(super) fn cuts<'a>(req: &'a Request, lib: &mut Library<'_>) -> Vec<(&'a str, &'a str)> {
    let graphics = req
        .bases
        .iter()
        .flat_map(|[vl, ve, fl, fe]| [(vl, ve), (fl, fe)]);
    let compute = req.computes.iter().map(|c| (&c[0], &c[1]));
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for (name, entry) in graphics.chain(compute) {
        if !seen.insert((name, entry)) {
            continue;
        }
        lib.load(name);
        if lib
            .entries(name)
            .and_then(|d| lookup(d, entry))
            .is_some_and(|(i, cs)| i != 0 && !cs.is_empty())
        {
            result.push((name.as_str(), entry.as_str()));
        }
    }
    result
}

// Preserve field order in the Metal compiler input, including when a batch
// has no specializations or no compute pipelines. Color attachments are
// identical on all base descriptors and expanded only in the final writer.
#[derive(Serialize)]
struct Data<T> {
    data: T,
}
#[derive(Serialize)]
struct ConstantValue {
    id_type: &'static str,
    id: Data<u32>,
    value_type: &'static str,
    value: Data<Constant>,
}
#[derive(Serialize)]
struct Source {
    label: String,
    path: PathBuf,
}
#[derive(Serialize)]
struct Function {
    label: String,
    library: String,
    name: String,
}
#[derive(Serialize)]
struct Specialized {
    label: String,
    function_descriptor: String,
    constant_values: Vec<ConstantValue>,
}
#[derive(Serialize, Default)]
struct Functions {
    library_function_descriptors: Vec<Function>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    specialized_function_descriptors: Vec<Specialized>,
}
#[derive(Serialize)]
struct RenderDescriptor<'a> {
    vertex_function_descriptor: String,
    fragment_function_descriptor: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    color_attachments: Option<&'a RawValue>,
}
#[derive(Serialize)]
struct ComputeDescriptor {
    compute_function_descriptor: String,
}
#[derive(Serialize, Default)]
struct Pipelines<'a> {
    render_pipeline_descriptors: Vec<RenderDescriptor<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    compute_pipeline_descriptors: Vec<ComputeDescriptor>,
}
#[derive(Serialize, Default)]
struct Script<'a> {
    libraries: Vec<Source>,
    function_descriptors: Functions,
    pipeline_descriptors: Pipelines<'a>,
}

fn specialize(req: &Request, cs: &[String], sparse: bool, pool: bool) -> Vec<ConstantValue> {
    let mut constants: Vec<_> = cs
        .iter()
        .filter_map(|c| {
            let mut val = *req.values.get(c)?;
            if sparse && c == "dm_sparse_off" {
                val.1 = Constant::Bool(false);
            }
            if pool && c == "dm_pool_mark_off" {
                val = (req.pool_id, Constant::Bool(true));
            }
            Some(val)
        })
        .collect();
    constants.sort_by_key(|&(idx, val)| {
        (
            idx,
            match val {
                Constant::Bool(flag) => flag as u32,
                Constant::UInt(n) => n,
            },
        )
    });
    constants
        .into_iter()
        .map(|(idx, val)| ConstantValue {
            id_type: "FunctionConstantIndex",
            id: Data { data: idx },
            value_type: match val {
                Constant::Bool(_) => "ConstantBool",
                Constant::UInt(_) => "ConstantUInt",
            },
            value: Data { data: val },
        })
        .collect()
}
fn script<'a>(
    req: &Request,
    lib: &mut Library<'_>,
    attachments: Option<&'a RawValue>,
) -> Result<Script<'a>> {
    let mut out = Script::default();
    let mut sources = HashSet::new();
    let mut functions = HashSet::new();
    let mut specs = HashSet::new();
    let sparse_toggle =
        req.values.get("dm_sparse_off") == Some(&(req.sparse_id, Constant::Bool(true)));
    let mut descriptor = |name: &str, entry: &str, sparse: bool, pool: bool| -> Result<String> {
        ensure!(
            !name.contains(['/', '\\', '\0']) && !entry.contains(['/', '\\', '\0']),
            "Invalid Metal function or library"
        );
        lib.load(name);
        let (index, cs) = lib
            .entries(name)
            .and_then(|d| lookup(d, entry))
            .unwrap_or((0, &[]));
        let source = if index > 0 && !cs.is_empty() {
            format!("{name}@{entry}")
        } else {
            name.to_owned()
        };
        if sources.insert(source.clone()) {
            out.libraries.push(Source {
                label: source.clone(),
                path: req.root.join(format!("{source}.metallib")),
            });
        }
        let label = format!("{name}.{entry}");
        if functions.insert(label.clone()) {
            out.function_descriptors
                .library_function_descriptors
                .push(Function {
                    label: label.clone(),
                    library: format!("lib:{source}"),
                    name: entry.to_owned(),
                });
        }
        if cs.is_empty() {
            return Ok(format!("fnd:{label}"));
        }
        let sp = sparse && sparse_toggle && cs.iter().any(|v| v == "dm_sparse_off");
        let pm = pool && cs.iter().any(|v| v == "dm_pool_mark_off");
        let spec = format!(
            "{label}.host{}{}",
            if pm { ".pm" } else { "" },
            if sp { ".sp" } else { "" }
        );
        if specs.insert((label.clone(), sp, pm)) {
            out.function_descriptors
                .specialized_function_descriptors
                .push(Specialized {
                    label: spec.clone(),
                    function_descriptor: format!("fnd:{label}"),
                    constant_values: specialize(req, cs, sp, pm),
                });
        }
        Ok(format!("fnd:{spec}"))
    };
    for base @ [vl, ve, fl, fe] in &req.bases {
        let sp = req.sparse_bases.contains(base);
        out.pipeline_descriptors
            .render_pipeline_descriptors
            .push(RenderDescriptor {
                vertex_function_descriptor: descriptor(vl, ve, sp, false)?,
                fragment_function_descriptor: descriptor(fl, fe, sp, false)?,
                color_attachments: attachments,
            });
    }
    for c in &req.computes {
        out.pipeline_descriptors
            .compute_pipeline_descriptors
            .push(ComputeDescriptor {
                compute_function_descriptor: descriptor(
                    &c[0],
                    &c[1],
                    req.sparse_computes.contains(c),
                    c.get(2).is_some_and(|s| s == "pool_mark_off"),
                )?,
            });
    }
    Ok(out)
}

// Metal and prewarm exporters can add fields unknown to the planner.
// Preserve the driver's key order and exact number and Unicode spellings.
// Once validated, copy strings and scalar runs directly to the writer
// instead of building a second tree of eight attachments per pipeline.
fn write_indented(data: &[u8], mut writer: impl Write) -> Result<()> {
    let _: serde::de::IgnoredAny = serde_json::from_slice(data)?;
    ensure!(
        data.starts_with(b"{"),
        "Expected a Metal pipeline script object"
    );
    let mut depth = 0;
    let mut quoted = false;
    let mut start = 0;
    let mut i = 0;
    let spaces = [b' '; 128];
    while i < data.len() {
        let c = data[i];
        i += 1;
        if quoted {
            match c {
                b'\\' => i += 1,
                b'"' => quoted = false,
                _ => (),
            }
            continue;
        }
        match c {
            b'"' => {
                quoted = true;
                continue;
            }
            b'[' | b'{' => {
                if matches!(data.get(i), Some(b']' | b'}')) {
                    i += 1;
                    continue;
                }
                depth += 1;
            }
            b']' | b'}' => depth -= 1,
            b',' | b':' => (),
            _ => {
                ensure!(!c.is_ascii_whitespace(), "Expected compact JSON");
                continue;
            }
        }
        let end = if matches!(c, b']' | b'}') { i - 1 } else { i };
        writer.write_all(&data[start..end])?;
        if c == b':' {
            writer.write_all(b" ")?;
        } else {
            writer.write_all(b"\n")?;
            writer.write_all(
                spaces
                    .get(..depth)
                    .context("Too many nested pipeline fields")?,
            )?;
        }
        start = end;
    }
    writer.write_all(&data[start..])?;
    writer.flush()?;
    Ok(())
}
fn verify_destination(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(m) => {
            ensure!(m.is_file(), "Invalid pipeline script destination");
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}
fn unchanged(path: &Path, new: &File) -> Result<bool> {
    let old = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    let m = old.metadata()?;
    ensure!(m.is_file(), "Invalid existing Metal script");
    if m.len() != new.metadata()?.len() {
        return Ok(false);
    }
    let mut pair = vec![0; 128 << 10];
    let mut offset = 0;
    while offset < m.len() {
        let n = (m.len() - offset).min(64 << 10) as usize;
        let (a, b) = pair[..n * 2].split_at_mut(n);
        old.read_exact_at(a, offset)?;
        new.read_exact_at(b, offset)?;
        if a != b {
            return Ok(false);
        }
        offset += n as u64;
    }
    Ok(true)
}
pub(super) fn publish(path: &Path, data: &[u8]) -> Result<()> {
    publish_with(path, |out| write_indented(data, out))
}

// Every render base uses the same eight color attachments. Build the complete
// array once per batch with the field order and indentation of the Mac driver.
// Borrowing the validated JSON avoids building 72 map entries per pipeline.
fn color_attachments() -> Result<Box<RawValue>> {
    const FIELDS: [&str; 9] = [
        "pixel_format",
        "write_mask",
        "blending_state",
        "alpha_blend_operation",
        "rgb_blend_operation",
        "destination_alpha_blend_factor",
        "destination_rgb_blend_factor",
        "source_alpha_blend_factor",
        "source_rgb_blend_factor",
    ];
    let fields = FIELDS
        .map(|field| format!(r#""{field}": "Unspecialized""#))
        .join(",\n      ");
    let entry = format!("{{\n      {fields}\n     }}");
    let rows = [entry.as_str(); 8].join(",\n     ");
    Ok(RawValue::from_string(format!("[\n     {rows}\n    ]"))?)
}

// The pinned json.dump defaults to ASCII, including DEL and surrogate
// pairs. serde_json already handles the C0 controls, quotes and backslashes.
// Its UTF-8 fragments reach this adapter before buffering can split them.
struct AsciiJson<W>(W);
impl<W: Write> Write for AsciiJson<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.iter().all(|&b| b < 0x7f) {
            self.0.write_all(bytes)?;
        } else {
            let text = str::from_utf8(bytes).map_err(io::Error::other)?;
            for unit in text.encode_utf16() {
                if unit < 0x7f {
                    self.0.write_all(&[unit as u8])?;
                } else {
                    write!(self.0, "\\u{unit:04x}")?;
                }
            }
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

pub(super) fn write_script(req: &Request, lib: &mut Library<'_>) -> Result<()> {
    let colors = color_attachments()?;
    let cfg = script(req, lib, Some(&colors))?;
    publish_script(&req.path, &cfg)
}

// The target controller needs both the file and its archive identity. Write
// the full script directly, then return compact descriptors and one template.
// No repeated attachment dictionaries have to cross the driver boundary.
pub(super) fn prepare(req: &Request) -> Result<(Box<RawValue>, Box<RawValue>)> {
    let mut lib = Library::open(&req.root)?;
    let colors = color_attachments()?;
    let mut cfg = script(req, &mut lib, Some(&colors))?;
    publish_script(&req.path, &cfg)?;
    for render in &mut cfg.pipeline_descriptors.render_pipeline_descriptors {
        render.color_attachments = None;
    }
    Ok((serde_json::value::to_raw_value(&cfg)?, colors))
}

fn publish_script(path: &Path, cfg: &Script<'_>) -> Result<()> {
    publish_with(path, |out| {
        let format = serde_json::ser::PrettyFormatter::with_indent(b" ");
        cfg.serialize(&mut serde_json::Serializer::with_formatter(
            AsciiJson(out),
            format,
        ))?;
        Ok(())
    })
}

fn publish_with(
    path: &Path,
    write: impl FnOnce(&mut BufWriter<&File>) -> Result<()>,
) -> Result<()> {
    ensure!(
        path.extension().is_some_and(|s| s == "mtl4-json"),
        "Expected a .mtl4-json Metal script"
    );
    verify_destination(path)?;
    let temp = tempfile::NamedTempFile::new_in(path.parent().context("Missing script parent")?)?;
    {
        let mut out = BufWriter::with_capacity(128 << 10, temp.as_file());
        write(&mut out)?;
        out.flush()?;
    }
    if verify_destination(path)? && unchanged(path, temp.as_file())? {
        return Ok(());
    }
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let mut input = Vec::new();
    io::stdin().lock().read_to_end(&mut input)?;
    if let [op, path] = args
        && op == Path::new("publish")
    {
        return publish(path, &input);
    }
    ensure!(
        args.is_empty(),
        "Usage: feo-pack pso-planner [publish output.mtl4-json]"
    );
    let req: Request = serde_json::from_slice(&input)?;
    drop(input);
    ensure!(
        req.computes.iter().all(|c| c.len() >= 2),
        "Malformed compute pipeline"
    );
    let mut lib = Library::open(&req.root)?;
    let mut out = BufWriter::new(io::stdout().lock());
    match req.action.as_str() {
        "constants" => serde_json::to_writer(&mut out, &lib.constants(&req.file)?)?,
        "declarations" => {
            let entries: Vec<_> = req
                .libraries
                .iter()
                .map(|name| {
                    lib.constants(&format!("{name}.metallib"))
                        .unwrap_or_default()
                })
                .collect();
            serde_json::to_writer(&mut out, &entries)?;
        }
        "vertex" => serde_json::to_writer(&mut out, &vertex_entry(&req.vertex, req.zero))?,
        "plan" => serde_json::to_writer(&mut out, &plan(&req, &mut lib))?,
        "compute" => serde_json::to_writer(&mut out, &compute(&req, &mut lib))?,
        "cuts" => serde_json::to_writer(&mut out, &cuts(&req, &mut lib))?,
        "script" => serde_json::to_writer(&mut out, &script(&req, &mut lib, None)?)?,
        "write_script" => {
            write_script(&req, &mut lib)?;
            out.write_all(b"null")?;
        }
        _ => anyhow::bail!("Unknown Metal planning operation"),
    }
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{MetadataExt, symlink},
    };

    #[test]
    fn truncated_or_invalid_metal_metadata_is_rejected() -> Result<()> {
        let mut names = 1u32.to_le_bytes().to_vec();
        let record = b"NAME\x02\x00f\0ENDT";
        names.extend_from_slice(&((record.len() + 4) as u32).to_le_bytes());
        names.extend_from_slice(record);
        let constants = b"CNST\x08\x00\x01\x00k\0\x35\0\0\0ENDT";
        let mut public = (constants.len() as u32).to_le_bytes().to_vec();
        public.extend_from_slice(constants);
        let mut bytes = vec![0; 0x58];
        bytes[..4].copy_from_slice(b"MTLB");
        for (at, value) in [
            (0x18, 0x58u64),
            (0x28, 0x58 + names.len() as u64),
            (0x30, public.len() as u64),
        ] {
            bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
        }
        bytes.extend(names);
        bytes.extend(public);
        assert_eq!(declarations(&bytes)?, vec![("f".into(), vec!["k".into()])]);
        for len in 0..bytes.len() {
            assert!(declarations(&bytes[..len]).is_err());
        }
        for i in 0..200u64 {
            let mut bad = bytes.clone();
            let pos = [0x18, 0x28, 0x30][i as usize % 3];
            bad[pos..pos + 8].copy_from_slice(&(u64::MAX - i).to_le_bytes());
            assert!(declarations(&bad).is_err());
        }
        Ok(())
    }

    #[test]
    fn script_publication_preserves_spelling_time_and_other_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("batch.mtl4-json");
        let compact = br#"{"z":[{"key":"a\\\"b}:[, \u2603"},false,[],{}],"a":1e-08}"#;
        let expected = br#"{
 "z": [
  {
   "key": "a\\\"b}:[, \u2603"
  },
  false,
  [],
  {}
 ],
 "a": 1e-08
}"#;
        publish(&path, compact)?;
        let meta = path.metadata()?;
        publish(&path, compact)?;
        assert_eq!(meta.ino(), path.metadata()?.ino());
        assert_eq!(meta.modified()?, path.metadata()?.modified()?);
        assert!(publish(&path, br#"{"broken":"#).is_err());
        assert!(publish(&path, b"[]").is_err());
        assert_eq!(fs::read(&path)?, expected);
        let link = dir.path().join("other.mtl4-json");
        symlink(&path, &link)?;
        assert!(publish(&link, b"{}").is_err());
        assert!(link.is_symlink());
        assert_eq!(fs::read(&path)?, expected);
        publish(&path, b"{}")?;
        assert_eq!(fs::read(&path)?, b"{}");
        assert_eq!(dir.path().read_dir()?.count(), 2);
        Ok(())
    }
    #[test]
    fn direct_script_matches_driver_spelling_and_preserves_existing_outputs() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("planned.mtl4-json");
        let mut req = Request {
            path: path.clone(),
            root: dir.path().join("é☃🦉\u{7f}"),
            bases: vec![["v", "vertex", "p", "pixel"].map(str::to_owned)],
            computes: vec![vec!["c".into(), "a\"b\n".into()]],
            ..Request::default()
        };
        let mut lib = Library::open(&req.root)?;
        write_script(&req, &mut lib)?;
        let expected = std::fs::read_to_string(&path)?;
        assert!(expected.is_ascii());
        assert!(expected.contains(r#"\u00e9\u2603\ud83e\udd89\u007f"#));
        assert!(expected.contains(r#""name": "a\"b\n""#));
        assert!(
            expected.contains("\n    \"color_attachments\": [\n     {\n      \"pixel_format\": ")
        );
        assert_eq!(expected.matches("\"Unspecialized\"").count(), 8 * 9);
        let script: Value = serde_json::from_str(&expected)?;
        let render = &script["pipeline_descriptors"]["render_pipeline_descriptors"][0];
        assert_eq!(render["color_attachments"].as_array().unwrap().len(), 8);
        assert_eq!(
            render["color_attachments"][7]["source_rgb_blend_factor"],
            "Unspecialized"
        );
        let original = path.metadata()?;
        write_script(&req, &mut lib)?;
        assert_eq!(original.ino(), path.metadata()?.ino());
        assert_eq!(original.modified()?, path.metadata()?.modified()?);
        req.path = dir.path().join("linked.mtl4-json");
        symlink(&path, &req.path)?;
        req.bases.clear();
        assert!(write_script(&req, &mut lib).is_err());
        assert!(req.path.is_symlink());
        assert_eq!(std::fs::read_to_string(&path)?, expected);
        req.path = path.clone();
        req.computes.clear();
        write_script(&req, &mut lib)?;
        assert_eq!(
            std::fs::read_to_string(path)?,
            r#"{
 "libraries": [],
 "function_descriptors": {
  "library_function_descriptors": []
 },
 "pipeline_descriptors": {
  "render_pipeline_descriptors": []
 }
}"#
        );
        Ok(())
    }
}
