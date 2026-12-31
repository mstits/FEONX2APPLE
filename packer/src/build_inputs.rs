//! Read only the NSO identifier and NPDM architecture flag needed during
//! build selection. A folder lookup never needs to copy the executable.
use crate::{derive::build_id, dump, dump_files, dump_stage, files, metadata::regular};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
struct Check {
    name: String,
    versions: Vec<(String, PathBuf)>,
    #[serde(default)]
    hint: String,
    #[serde(default)]
    profile: String,
    #[serde(default)]
    registered: Vec<(String, String)>,
    logs: Option<PathBuf>,
}

fn is_64(exefs: &Path) -> Result<bool> {
    let path = exefs.join("main.npdm");
    // Unknown or incomplete metadata does not establish that this is A32.
    // The survey and extraction validators handle damaged packages.
    if let Err(e) = path.symlink_metadata() {
        if e.kind() == io::ErrorKind::NotFound {
            return Ok(true);
        }
        return Err(e.into());
    }
    let mut head = [0; 13];
    match regular(&path)?.read_exact(&mut head) {
        Ok(()) => Ok(&head[..4] != b"META" || head[12] & 1 != 0),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(true),
        Err(e) => Err(e.into()),
    }
}

fn display(logs: &Path, version: &str) -> Result<Option<String>> {
    ensure!(!version.contains(['/', '\\']), "Invalid extraction version");
    let Some(path) = dump_files::file(logs.join(format!("extract_{version}.log")))? else {
        return Ok(None);
    };
    for line in BufReader::new(regular(&path)?).split(b'\n') {
        let bytes = line?;
        for part in bytes.split(|&b| b == b'\r') {
            let text = String::from_utf8_lossy(part);
            if let Some((_, value)) = text.split_once("display version ")
                && !value.is_empty()
            {
                return Ok(Some(value.trim().to_owned()));
            }
        }
    }
    Ok(None)
}

fn check(req: Check) -> Result<Option<String>> {
    for (ver, dir) in req.versions {
        if is_64(&dir)? {
            continue;
        }
        let mut name = req.name;
        let mut hint = req.hint;
        // Read a log only for the first incompatible version. Most builds
        // need no extraction logs at all.
        if let Some(logs) = req.logs {
            name.push(' ');
            name.push_str(&ver);
            if let Some(label) = display(&logs, &ver)? {
                name.push_str(&format!(" ({label})"));
            }
            let others: Vec<_> = req
                .registered
                .iter()
                .filter(|(k, _)| k != &ver)
                .map(|(k, display)| format!("{k} {display}"))
                .collect();
            if !others.is_empty() {
                let choice = if others.len() == 1 {
                    "that version"
                } else {
                    "one of those versions"
                };
                hint = format!(
                    "; game profile {} registers {}: pack {choice} (-p / PACKAGE) with its update in the folder",
                    req.profile,
                    others.join(", ")
                );
            }
        }
        return Ok(Some(format!(
            "{name} is a 32-bit ARM program (main.npdm: the 64-bit instruction flag is clear): Apple silicon cannot run 32-bit ARM code, and this repository runs a game's own AArch64 code, so it cannot be ported{hint}"
        )));
    }
    Ok(None)
}

fn candidate(root: &Path, extracted: bool) -> Result<Option<String>> {
    if !dump_files::directory(root)? {
        return Ok(None);
    }
    let code = if extracted {
        let code = root.join("ExeFS");
        if !dump_files::directory(&code)? {
            return Ok(None);
        }
        code
    } else {
        // An update may bring only RomFS data. In this case the driver
        // should keep looking for the base program's code.
        if dump_files::code(root)?.is_none() {
            return Ok(None);
        }
        root.join("exefs")
    };
    dump_files::file(code.join("main"))?
        .as_deref()
        .map(build_id)
        .transpose()
}

fn modules(src: &Path, dst: &Path) -> Result<()> {
    let root = dump::folder(src)?;
    if dump_files::code(&root)?.is_none() {
        return Ok(());
    }
    let dest = dump::destination(dst, &root, std::slice::from_ref(&root), false)?;
    let parent = dest.parent().context("Missing ExeFS parent")?;
    let lock = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW_ANY | libc::O_DIRECTORY)
        .open(parent)?;
    lock.try_lock().context("Another ExeFS build is active")?;
    ensure!(
        !(dump_files::directory(&parent.join("romfs"))? && dump_files::code(parent)?.is_some()),
        "Refusing to replace an input version"
    );
    let temp = tempfile::tempdir_in(parent)?;
    let next = temp.path().join("ExeFS");
    dump_files::stage_modules(&root, &next)?;
    let replace = dump_files::directory(&dest)?;
    if replace && dump_stage::same_modules(&dest, &next, &mut vec![0; 256 << 10])? {
        return Ok(());
    }
    files::swap(&next, &dest, replace)
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    match args {
        [mode, path] if mode == Path::new("id") => println!("{}", build_id(path)?),
        [mode, src, dst] if mode == Path::new("modules") => return modules(src, dst),
        [mode] if mode == Path::new("check") => {
            let req = serde_json::from_reader(io::stdin().lock())?;
            serde_json::to_writer(io::stdout().lock(), &check(req)?)?;
        }
        [mode] if mode == Path::new("candidates") => {
            let (extracted, roots): (bool, Vec<PathBuf>) =
                serde_json::from_reader(io::stdin().lock())?;
            // An unreadable older version must not hide a valid newer match.
            // Defer its diagnostic until the caller actually consults it.
            let rows: Vec<_> = roots
                .iter()
                .map(|root| match candidate(root, extracted) {
                    Ok(bid) => (bid, None),
                    Err(error) => (None, Some(format!("{error:#}"))),
                })
                .collect();
            serde_json::to_writer(io::stdout().lock(), &rows)?;
        }
        _ => bail!(
            "Expected build-inputs id MODULE, modules SOURCE DESTINATION, candidates or check"
        ),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn reject_overlapping_or_redirected_code_staging() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("source");
        let code = root.join("exefs");
        fs::create_dir_all(&code)?;
        fs::write(code.join("main.npdm"), b"META")?;
        fs::write(code.join("main"), b"untouched")?;
        assert!(modules(&root, &code).is_err());
        let dest = tmp.path().join("other");
        symlink(&code, &dest)?;
        assert!(modules(&root, &dest).is_err());
        assert_eq!(fs::read(code.join("main"))?, b"untouched");
        Ok(())
    }
}
