// SPDX-License-Identifier: MIT
//! Offline Metal prewarm exports and app-facing publication. Keep the export
//! in a private staging directory until the host has written its descriptors.
//! The app packer keys archives by file identity, so identical copies must not
//! be replaced, including when the build and output are on different volumes.
use crate::{
    files::{self, lines},
    pso_archive::write_changed,
    pso_build::KeyFormat,
    regular::regular,
    shader_keys::{digest, hex},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub(super) type Sources = BTreeMap<String, PathBuf>;

#[derive(Deserialize)]
pub(super) struct Inputs {
    host: PathBuf,
    rows: String,
    lib: PathBuf,
    zero: bool,
    os_build: String,
    mwa: bool,
    rop: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(super) enum Request {
    Tables {
        map: PathBuf,
    },
    Stamp {
        lib: PathBuf,
    },
    Key {
        inputs: Inputs,
        tables: Vec<PathBuf>,
    },
    Prepare {
        inputs: Inputs,
        map: PathBuf,
        pw: PathBuf,
    },
    Finish {
        pw: PathBuf,
        key: String,
        status: Option<i32>,
    },
    Publish {
        out: PathBuf,
        sources: Sources,
    },
    Clean {
        out: PathBuf,
        names: HashSet<String>,
        gpus: HashSet<String>,
        stamp: String,
    },
    Summary(Box<Summary>),
    Refresh {
        out: PathBuf,
        prewarm: String,
    },
}

fn tables(map: &Path) -> Vec<PathBuf> {
    if map.file_name().is_none_or(|n| n != "shader_map.tsv") || !map.is_file() {
        return Vec::new();
    }
    ["shader_map.tsv", "c1_full.tsv", "cb_extent.tsv"]
        .into_iter()
        .map(|name| map.with_file_name(name))
        .filter(|p| p.is_file())
        .collect()
}

// Use the same ensure_ascii JSON and nanosecond stamps as the quick run key.
// An image with a partial rebuild includes its loose overrides as well.
fn stamp(source: &Path) -> Result<String> {
    let mut paths = Vec::new();
    if source.is_file() {
        paths.push(source.to_owned());
    }
    let folder = if source.extension().is_some_and(|e| e == "img") {
        source.with_extension("")
    } else {
        source.to_owned()
    };
    if folder.is_dir() {
        let first = paths.len();
        for entry in fs::read_dir(folder)? {
            let path = entry?.path();
            if matches!(
                path.extension().and_then(|n| n.to_str()),
                Some("metallib" | "json" | "tsv")
            ) && path.is_file()
            {
                paths.push(path);
            }
        }
        paths[first..].sort_unstable();
    }
    let ns = |s: i64, n: i64| i128::from(s) * 1_000_000_000 + i128::from(n);
    let mut rows = Vec::with_capacity(paths.len());
    for path in paths {
        let st = path.metadata()?;
        rows.push((
            path,
            st.ino(),
            st.len(),
            ns(st.mtime(), st.mtime_nsec()),
            ns(st.ctime(), st.ctime_nsec()),
        ));
    }
    let mut bytes = Vec::new();
    rows.serialize(&mut serde_json::Serializer::with_formatter(
        &mut bytes, KeyFormat,
    ))?;
    Ok(String::from_utf8(bytes)?)
}

impl Inputs {
    fn key(&self, tables: &[PathBuf]) -> Result<String> {
        let mut h = Sha256::new();
        let mut buffer = vec![0; 128 << 10];
        h.update(Sha256::digest(b"prewarm-export-1"));
        h.update(digest(&self.host, &mut buffer)?);
        h.update(Sha256::digest(self.rows.as_bytes()));
        for table in tables {
            h.update(digest(table, &mut buffer)?);
        }
        h.update(Sha256::digest(stamp(&self.lib)?));
        h.update(Sha256::digest(if self.zero { "zero" } else { "gl" }));
        h.update(Sha256::digest(&self.os_build));
        h.update(Sha256::digest(if self.mwa { "mwa=1" } else { "mwa=0" }));
        h.update(Sha256::digest(format!(
            "rop_f16={}",
            self.rop.as_deref().unwrap_or("None")
        )));
        Ok(hex(&h.finalize()))
    }

    fn prepare(&self, map: &Path, pw: &Path) -> Result<Value> {
        let src = tables(map);
        ensure!(!src.is_empty(), "no shader map at {}", map.display());
        let key = self.key(&src)?;
        let made = pw.join("export");
        if made.join("key").is_file()
            && io::read_to_string(regular(&made.join("key"))?)?.trim() == key
            && made.join("prewarm_export.json").is_file()
        {
            return Ok(Value::Null);
        }
        fs::create_dir_all(pw)?;
        ensure!(
            pw.symlink_metadata()?.is_dir(),
            "Invalid Metal export directory"
        );
        let stage = pw.join("export.new");
        let folder = pw.join("tables");
        for path in [&stage, &folder] {
            if path.try_exists()? {
                fs::remove_dir_all(path)?;
            }
            fs::create_dir(path)?;
        }
        for path in src {
            files::transfer(
                &path.canonicalize()?,
                &folder.join(path.file_name().context("Missing table name")?),
            )?;
        }
        let rows = pw.join("rows.tsv");
        write_changed(&rows, &self.rows)?;
        let mut env = json!({
            "DM_PSO_PREBUILD":"export", "DM_PSO_ARCHIVE":"off", "DM_PSO_PREBUILD_OUT":stage,
            "DM_PSO_BUNDLE":"off", "DM_PSO_MANIFEST":rows, "DM_MSL_DIR":self.lib.parent(),
            "DM_NVN_SHMAP":folder.join("shader_map.tsv"), "DM_NVN_METALWA":if self.mwa {"1"} else {"0"},
        });
        if self.zero {
            env["DM_PSO_PREBUILD_DEPTH"] = json!("zero");
        }
        if let Some(rop) = &self.rop {
            env["DM_NVN_ROP_F16"] = json!(rop);
        }
        Ok(json!([key, env]))
    }
}

fn finish(pw: &Path, key: &str, status: Option<i32>) -> Result<Value> {
    let stage = pw.join("export.new");
    let Some(status) = status else {
        let _ = fs::remove_dir_all(stage);
        return Ok(Value::Null);
    };
    let log = pw.join("host.log");
    let mut data = Vec::new();
    if log.is_file() {
        regular(&log)?.read_to_end(&mut data)?;
    }
    let text = String::from_utf8_lossy(&data);
    if status != 0 || !stage.join("prewarm_export.json").is_file() {
        let _ = fs::remove_dir_all(stage);
        let reason = lines(&text)
            .filter(|s| s.contains("prebuild") || s.contains("[RED]"))
            .collect::<Vec<_>>()
            .join("\n");
        let start = reason.char_indices().rev().nth(1499).map_or(0, |(i, _)| i);
        anyhow::bail!(
            "the host's prebuild exporter failed (exit {status}; {}): {}",
            log.display(),
            &reason[start..]
        );
    }
    let messages = lines(&text)
        .filter(|s| s.contains("pipeline prebuild: exported "))
        .filter_map(|s| {
            s.split_once("pipeline prebuild: ")
                .map(|(_, message)| message)
        })
        .collect::<Vec<_>>();
    let made = pw.join("export");
    write_changed(&stage.join("key"), &format!("{key}\n"))?;
    // On APFS a swap retains the prior successful export even across a
    // failed rename. Other filesystems may lack renamex_np(RENAME_SWAP).
    if made.try_exists()? {
        ensure!(
            made.symlink_metadata()?.is_dir(),
            "Invalid prewarm export cache"
        );
        if files::swap(&stage, &made, true).is_err() {
            let prior = tempfile::tempdir_in(pw)?;
            let old = prior.path().join("export");
            fs::rename(&made, &old)?;
            if let Err(error) = fs::rename(&stage, &made) {
                if fs::rename(&old, &made).is_err() {
                    let _ = prior.keep();
                }
                return Err(error.into());
            }
        } else {
            let _ = fs::remove_dir_all(stage);
        }
    } else {
        fs::rename(stage, made)?;
    }
    Ok(json!(messages))
}

pub(super) fn unlink(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => Ok(result?),
    }
}

fn same(a: &Path, b: &Path) -> Result<bool> {
    let mut left = regular(a)?;
    let mut right = regular(b)?;
    let x = left.metadata()?;
    let y = right.metadata()?;
    if x.dev() == y.dev() && x.ino() == y.ino() {
        return Ok(true);
    }
    if x.len() != y.len() {
        return Ok(false);
    }
    let (mut l, mut r) = (vec![0; 128 << 10], vec![0; 128 << 10]);
    let mut remaining = x.len();
    while remaining != 0 {
        let n = remaining.min(l.len() as u64) as usize;
        left.read_exact(&mut l[..n])?;
        right.read_exact(&mut r[..n])?;
        if l[..n] != r[..n] {
            return Ok(false);
        }
        remaining -= n as u64;
    }
    Ok(true)
}

pub(super) fn publish(out: &Path, mut sources: Sources) -> Result<()> {
    if !out.is_dir() && sources.is_empty() {
        return Ok(());
    }
    ensure!(
        out.symlink_metadata()?.is_dir(),
        "Invalid prewarm output directory"
    );
    let prewarm = |name: &str| name == "prewarm.tsv" || name.contains("-prewarm-");
    for (name, src) in &sources {
        ensure!(
            prewarm(name)
                && Path::new(name).file_name() == Some(name.as_ref())
                && src.symlink_metadata()?.is_file(),
            "Invalid prewarm file {name}"
        );
    }
    for f in fs::read_dir(out)? {
        let entry = f?;
        let Some(name) = entry.file_name().to_str().map(String::from) else {
            continue;
        };
        if !prewarm(&name) {
            continue;
        }
        let old = entry.path();
        if let Some(src) = sources.get(&name) {
            if old.symlink_metadata()?.is_file() && same(src, &old)? {
                sources.remove(&name);
            }
        } else {
            unlink(&old)?;
        }
    }
    if sources.is_empty() {
        return Ok(());
    }
    let staging = tempfile::tempdir_in(out)?;
    for (name, src) in sources {
        let path = staging.path().join(&name);
        if fs::hard_link(&src, &path).is_err() {
            files::transfer(&src, &path)?;
        }
        fs::rename(&path, out.join(&name))?;
    }
    Ok(())
}

pub(super) fn replace_row(path: &Path, dst: &Path, prefix: &str, field: &str) -> Result<()> {
    let mut text = String::new();
    for line in lines(&io::read_to_string(regular(path)?)?) {
        if !line.starts_with(prefix) {
            text.push_str(line);
            text.push('\n');
        }
    }
    text.push_str(prefix);
    text.push_str(field);
    text.push('\n');
    write_changed(dst, &text)
}

fn clean(out: &Path, names: &HashSet<String>, gpus: &HashSet<String>, stamp: &str) -> Result<()> {
    ensure!(
        out.symlink_metadata()?.is_dir(),
        "Invalid Metal output directory"
    );
    for entry in fs::read_dir(out)? {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(String::from) else {
            continue;
        };
        if name.starts_with("._") {
            continue;
        }
        let path = entry.path();
        if let Some(stem) = name.strip_suffix(".mtl4a") {
            if !stem
                .split_once("-prewarm-")
                .map_or_else(|| names.contains(&name), |(gpu, _)| gpus.contains(gpu))
            {
                unlink(&path)?;
                unlink(&path.with_extension("keys"))?;
            }
        } else if let Some(stem) = name.strip_suffix(".keys")
            && !stem.contains("-prewarm-")
            && !names.contains(&format!("{stem}.mtl4a"))
        {
            unlink(&path)?;
        }
    }
    write_changed(&out.join("prebuilt.tsv"), stamp)
}

#[derive(Deserialize)]
pub(super) struct Summary {
    pub(super) out: PathBuf,
    pub(super) archs: Vec<String>,
    pub(super) platform: String,
    pub(super) osmin: String,
    pub(super) toolchain: String,
    pub(super) bases: usize,
    pub(super) computes: usize,
    pub(super) rest: Vec<[String; 2]>,
    pub(super) failed_bases: Vec<[String; 4]>,
    pub(super) failed_computes: HashSet<Vec<String>>,
    pub(super) published: BTreeMap<String, usize>,
    pub(super) prewarm: Option<String>,
}
impl Summary {
    fn write(mut self) -> Result<()> {
        let pair = |s: &str| s.rsplit_once('_').map_or(s, |(p, _)| p).to_owned();
        self.rest
            .extend(self.failed_bases.iter().map(|b| [pair(&b[0]), pair(&b[2])]));
        let mut seen = HashSet::new();
        let mut text = String::new();
        for [v, f] in &self.rest {
            if seen.insert((v, f)) {
                text.push_str(&format!("{v}\t{f}\n"));
            }
        }
        let path = self.out.join("rest_pairs.tsv");
        if seen.is_empty() {
            unlink(&path)?;
        } else {
            write_changed(&path, &text)?;
        }
        let mut report = format!(
            "# the pipeline archive made offline (dm/gfx/tools/pso_offline.py); the host reads prebuilt.tsv, not this file\narch\t{}\nplatform\t{}\t{}\ntoolchain\t{}\nbases\t{}\nrest\t{}\ncompute\t{}\nfailed\t{} bases, {} compute pipelines (metal-tt could not compile them: left to the device)\n",
            self.archs.join(" "),
            self.platform,
            self.osmin,
            self.toolchain,
            self.bases,
            seen.len(),
            self.computes,
            self.failed_bases.into_iter().collect::<HashSet<_>>().len(),
            self.failed_computes.len()
        );
        if self.published.values().any(|&n| n > 1) {
            report.push_str("files\t");
            report.push_str(
                &self
                    .published
                    .into_iter()
                    .map(|(arch, n)| format!("{arch} {n}"))
                    .collect::<Vec<_>>()
                    .join(" "),
            );
            report.push('\n');
        }
        if let Some(note) = self.prewarm {
            report.push_str(&format!("prewarm\t{note}\n"));
        }
        write_changed(&self.out.join("archive.tsv"), &report)
    }
}

pub(super) fn process(request: Request) -> Result<Value> {
    let result = match request {
        Request::Tables { map } => json!(tables(&map)),
        Request::Stamp { lib } => json!(stamp(&lib)?),
        Request::Key { inputs, tables } => json!(inputs.key(&tables)?),
        Request::Prepare { inputs, map, pw } => inputs.prepare(&map, &pw)?,
        Request::Finish { pw, key, status } => finish(&pw, &key, status)?,
        Request::Publish { out, sources } => json!(publish(&out, sources)?),
        Request::Clean {
            out,
            names,
            gpus,
            stamp,
        } => json!(clean(&out, &names, &gpus, &stamp)?),
        Request::Summary(summary) => json!(summary.write()?),
        Request::Refresh { out, prewarm } => json!(replace_row(
            &out.join("archive.tsv"),
            &out.join("archive.tsv"),
            "prewarm\t",
            &prewarm
        )?),
    };
    Ok(result)
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(args.is_empty(), "pso-export reads a JSON request on stdin");
    let result = process(serde_json::from_reader(io::stdin().lock())?)?;
    serde_json::to_writer(io::stdout().lock(), &result)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn publication_keeps_identical_copies_and_replaces_links_safely() -> Result<()> {
        let root = tempfile::tempdir()?;
        let out = root.path().join("out");
        fs::create_dir(&out)?;
        let src = root.path().join("source");
        let data = vec![0xa5; 131073];
        fs::write(&src, &data)?;
        let dst = out.join("prewarm.tsv");
        fs::copy(&src, &dst)?;
        let ino = dst.metadata()?.ino();
        let publish_one = || publish(&out, Sources::from([("prewarm.tsv".into(), src.clone())]));
        publish_one()?;
        assert_eq!(dst.metadata()?.ino(), ino);
        let other = root.path().join("other");
        fs::write(&other, b"keep")?;
        fs::remove_file(&dst)?;
        symlink(&other, &dst)?;
        publish_one()?;
        assert!(!dst.is_symlink());
        assert_eq!(fs::read(&dst)?, data);
        assert_eq!(fs::read(other)?, b"keep");
        assert!(publish(&out, Sources::from([("../a-prewarm-x".into(), src)])).is_err());
        assert!(!root.path().join("a-prewarm-x").exists());
        Ok(())
    }
}
