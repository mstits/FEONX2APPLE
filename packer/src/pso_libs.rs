// SPDX-License-Identifier: MIT
//! Stage the libraries used by one Metal compile. Prewarm exports identify
//! libraries by content, while ordinary batches identify them by shader name.
use crate::pso_planner::{self, Library};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::{FileExt, symlink},
    path::{Path, PathBuf},
};

#[path = "../../shader/src/metal_cut.rs"]
mod metal_cut;

#[derive(Deserialize)]
struct Source {
    label: String,
    #[serde(default)]
    path: String,
}

#[derive(Deserialize)]
struct Function {
    label: String,
    #[serde(default)]
    library: String,
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct Specialization {
    function_descriptor: String,
}

#[derive(Deserialize)]
struct Descriptors {
    #[serde(default)]
    library_function_descriptors: Vec<Function>,
    #[serde(default)]
    specialized_function_descriptors: Vec<Specialization>,
}

type Script = (Vec<Source>, Descriptors);

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request {
    Batch {
        plan: Box<pso_planner::Request>,
        work: PathBuf,
        slow: bool,
    },
    Prewarm {
        root: PathBuf,
        real: PathBuf,
        local: HashSet<String>,
        scripts: Vec<Script>,
    },
}

fn filename(name: &str) -> Result<String> {
    ensure!(
        !name.is_empty() && !name.contains(['/', '\\', '\0']),
        "Invalid shader file name"
    );
    Ok(format!("{name}.metallib"))
}

fn write_new(path: &Path, data: &[u8]) -> Result<()> {
    File::create_new(path)?.write_all(data)?;
    Ok(())
}

// The first output is the rest of the library. Each following output holds
// just one entry, in group order. Read and split each library only once.
fn split(real: &Path, cuts: &[(&str, &str)]) -> Result<()> {
    let mut groups = BTreeMap::<_, BTreeSet<_>>::new();
    for &(lib, entry) in cuts {
        groups.entry(lib).or_default().insert(entry);
    }
    for (lib, entries) in groups {
        let source = real.join(filename(lib)?);
        let mut data = Vec::new();
        pso_planner::regular(&source)?.read_to_end(&mut data)?;
        let names: Vec<_> = entries
            .iter()
            .map(|&entry| vec![entry.to_owned()])
            .collect();
        let parts = metal_cut::cut(&data, &names)?;
        for (entry, bytes) in entries.into_iter().zip(&parts[1..]) {
            write_new(&real.join(filename(&format!("{lib}@{entry}"))?), bytes)?;
        }
    }
    Ok(())
}

fn direct(plan: &pso_planner::Request, work: &Path, slow: bool) -> Result<Value> {
    ensure!(
        !work.as_os_str().is_empty(),
        "Missing Metal staging directory"
    );
    ensure!(
        plan.computes.iter().all(|v| v.len() >= 2),
        "Malformed compute pipeline"
    );
    let mut libs = Library::open(&plan.root)?;
    let cuts = pso_planner::cuts(plan, &mut libs);
    let link = plan.root.is_dir() && !slow;
    if link && cuts.is_empty() {
        return Ok(json!({"real":null}));
    }
    let real = work.join("libraries");
    if let Ok(meta) = real.symlink_metadata() {
        ensure!(meta.is_dir(), "Invalid Metal staging directory");
        ensure!(
            !plan.root.canonicalize()?.starts_with(real.canonicalize()?),
            "Cannot replace shader input directory"
        );
        fs::remove_dir_all(&real)?;
    }
    fs::create_dir_all(work)?;
    fs::create_dir(&real)?;
    let names = plan
        .bases
        .iter()
        .flat_map(|[v, _, f, _]| [v, f])
        .chain(plan.computes.iter().map(|c| &c[0]))
        .collect::<BTreeSet<_>>();
    let source = link.then(|| plan.root.canonicalize()).transpose()?;
    for name in names {
        let file = filename(name)?;
        let dst = real.join(&file);
        if let Some(root) = &source {
            symlink(root.join(file), dst)?;
        } else {
            let bytes = match libs.bytes(&file, u64::MAX) {
                Ok(bytes) => bytes,
                Err(e) => {
                    if let Some(img) = &libs.image
                        && !img.contains(&file)?
                    {
                        return Ok(json!({"absent":file}));
                    }
                    if let Some(code) = e
                        .downcast_ref::<io::Error>()
                        .and_then(io::Error::raw_os_error)
                    {
                        return Ok(json!({"errno":code, "path":plan.root.join(file)}));
                    }
                    return Err(e);
                }
            };
            write_new(&dst, &bytes)?;
        }
    }
    split(&real, &cuts)?;
    Ok(json!({"real":real}))
}

struct Staging<'a> {
    real: &'a Path,
    missing: BTreeSet<String>,
    found: BTreeMap<String, PathBuf>,
}

impl Staging<'_> {
    fn consider(&mut self, data: &[u8], hint: Option<&str>) -> Result<()> {
        let mut digest = crate::shader_keys::hex(&Sha256::digest(data));
        digest.make_ascii_uppercase();
        if hint.is_none_or(|label| label == digest) && self.missing.remove(&digest) {
            let path = self.real.join(filename(&digest)?);
            write_new(&path, data)?;
            self.found.insert(digest, path);
        }
        Ok(())
    }

    fn scan(&mut self, libs: &Library<'_>, root: &Path) -> Result<()> {
        let mut bytes = Vec::new();
        if let Some(img) = &libs.image {
            // Index order covers every directory, including nested libraries.
            for i in 1..img.len() {
                if self.missing.is_empty() {
                    break;
                }
                let item = img.entry(i);
                if item.directory || !item.name.ends_with(b".metallib") {
                    continue;
                }
                ensure!(!item.damaged, "Damaged Metal library");
                bytes.clear();
                bytes.try_reserve(item.size as usize)?;
                bytes.resize(item.size as usize, 0);
                img.file.read_exact_at(&mut bytes, item.start)?;
                self.consider(&bytes, None)?;
            }
            return Ok(());
        }
        let mut dirs = vec![root.to_owned()];
        while let Some(dir) = dirs.pop() {
            let Ok(items) = dir.read_dir() else { continue };
            for item in items {
                if self.missing.is_empty() {
                    return Ok(());
                }
                let item = item?;
                if item.file_type()?.is_dir() {
                    dirs.push(item.path());
                } else if item.file_name().as_encoded_bytes().ends_with(b".metallib") {
                    bytes.clear();
                    pso_planner::regular(&item.path())?.read_to_end(&mut bytes)?;
                    self.consider(&bytes, None)?;
                }
            }
        }
        Ok(())
    }
}

#[derive(Default, Serialize)]
struct Edits {
    paths: Vec<(usize, PathBuf)>,
    add: Vec<(String, PathBuf)>,
    refs: Vec<(usize, String)>,
}

fn rewrite(scripts: &[Script], stage: &Staging<'_>) -> Result<Vec<Edits>> {
    // Both render and compute function descriptors use the same ordered
    // (library, entry) lookup as the planner's compute rows.
    let mut plan = pso_planner::Request::default();
    let mut selected = Vec::new();
    let mut edits = Vec::new();
    let mut existing = HashSet::new();
    for (si, (libs, desc)) in scripts.iter().enumerate() {
        let mut edit = Edits::default();
        for (i, lib) in libs.iter().enumerate() {
            existing.insert((si, lib.label.as_str()));
            if let Some(path) = stage.found.get(&lib.label.to_uppercase()) {
                edit.paths.push((i, path.clone()));
            }
        }
        let specialized: HashSet<_> = desc
            .specialized_function_descriptors
            .iter()
            .map(|s| {
                s.function_descriptor
                    .strip_prefix("fnd:")
                    .unwrap_or(&s.function_descriptor)
            })
            .collect();
        for (i, f) in desc.library_function_descriptors.iter().enumerate() {
            let label = f
                .library
                .strip_prefix("lib:")
                .unwrap_or(&f.library)
                .to_uppercase();
            if specialized.contains(f.label.as_str()) && stage.found.contains_key(&label) {
                selected.push((si, i));
                plan.computes.push(vec![label, f.name.clone()]);
            }
        }
        edits.push(edit);
    }
    let cuts = pso_planner::cuts(&plan, &mut Library::open(stage.real)?);
    split(stage.real, &cuts)?;
    let cuts: HashSet<_> = cuts.into_iter().collect();
    let mut added = HashSet::new();
    for ((si, i), pair) in selected.into_iter().zip(&plan.computes) {
        let (label, name) = (pair[0].as_str(), pair[1].as_str());
        if !cuts.contains(&(label, name)) {
            continue;
        }
        let cut = format!("{label}@{name}");
        if added.insert((si, label, name)) && !existing.contains(&(si, cut.as_str())) {
            let path = stage.real.join(filename(&cut)?);
            edits[si].add.push((cut.clone(), path));
        }
        edits[si].refs.push((i, cut));
    }
    Ok(edits)
}

fn prewarm(root: &Path, real: &Path, local: &HashSet<String>, scripts: &[Script]) -> Result<Value> {
    let mut stage = Staging {
        real,
        missing: BTreeSet::new(),
        found: BTreeMap::new(),
    };
    let mut hints = BTreeMap::new();
    for lib in scripts.iter().flat_map(|(libs, _)| libs) {
        if local.contains(&lib.path) {
            continue;
        }
        let label = lib.label.to_uppercase();
        stage.missing.insert(label.clone());
        let name = lib.path.as_str();
        if !name.is_empty()
            && !name.starts_with("_Path_not_available")
            && !name.contains(['/', '\\'])
        {
            hints.entry(label).or_insert(name);
        }
    }
    fs::create_dir_all(real.parent().context("Missing Metal staging parent")?)?;
    fs::create_dir(real)?;
    if !stage.missing.is_empty() {
        let libs = Library::open(root)?;
        for (label, name) in hints {
            if let Ok(bytes) = libs.bytes(name, u64::MAX) {
                stage.consider(&bytes, Some(&label))?;
            }
        }
        if !stage.missing.is_empty() {
            stage.scan(&libs, root)?;
        }
    }
    if let Some(first) = stage.missing.first() {
        return Ok(
            json!({"missing":format!("{} of the libraries the prewarm scripts name are not in {} (one is {first})", stage.missing.len(), root.display())}),
        );
    }
    Ok(json!({"edits":rewrite(scripts, &stage)?}))
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(args.is_empty(), "Usage: feo-pack pso-libs");
    let mut input = Vec::new();
    io::stdin().lock().read_to_end(&mut input)?;
    let request: Request = serde_json::from_slice(&input)?;
    drop(input);
    let result = match request {
        Request::Prewarm {
            root,
            real,
            local,
            scripts,
        } => prewarm(&root, &real, &local, &scripts),
        Request::Batch { plan, work, slow } => direct(&plan, &work, slow),
    };
    let reply = match result {
        Err(e)
            if let Some(code) = e
                .downcast_ref::<io::Error>()
                .and_then(io::Error::raw_os_error) =>
        {
            json!({"errno":code})
        }
        result => result?,
    };
    serde_json::to_writer(io::stdout().lock(), &reply)?;
    Ok(())
}
