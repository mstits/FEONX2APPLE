//! Resolve the Mac build input once. A damaged existing build must still be
//! recognized, so validation can report the broken version before packing.
use crate::{
    check_formats::MAX_INDEX,
    dump,
    dump_files::{code, directory, file, program_id},
    dump_index, files,
    metadata::regular,
    shaders::Image,
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::BTreeSet,
    io::Read,
    path::{Path, PathBuf},
};

fn extension(path: &Path, suffix: &str) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(suffix))
}

// The NUP reader checks the header and table later. This is the same three
// byte discriminator used by the pinned input selector, including split NUPs.
fn is_nup(path: &Path) -> bool {
    let mut magic = [0; 3];
    regular(path).is_ok_and(|mut f| f.read_exact(&mut magic).is_ok() && magic == *b"NUP")
}

fn is_dump(root: &Path) -> Result<bool> {
    if !dump_index::programs(root)?.is_empty() {
        return Ok(true);
    }
    let base = root.join("base");
    let has_base = directory(&base)? && code(&base)?.is_some();
    if (has_base && directory(&base.join("romfs"))?)
        || (!has_base && code(root)?.is_some() && directory(&root.join("romfs"))?)
    {
        return Ok(true);
    }
    for (_, dir) in dump_index::updates(root)? {
        if directory(&dir.join("romfs"))? && (has_base || code(&dir)?.is_some()) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn version(path: &Path) -> Option<&str> {
    let digits = path.file_name()?.to_str()?.strip_prefix('v')?;
    (digits == "0"
        || (!digits.is_empty()
            && !digits.starts_with('0')
            && digits.bytes().all(|b| b.is_ascii_digit())))
    .then_some(digits)
}

fn looks_extracted(root: &Path) -> Result<bool> {
    let extract = root.join("extract");
    if directory(&extract)? {
        for item in extract.read_dir()? {
            let dir = item?.path();
            if version(&dir).is_none() || !directory(&dir)? {
                continue;
            }
            let exefs = dir.join("ExeFS");
            if (directory(&exefs)? && file(exefs.join("main.npdm"))?.is_some())
                || file(dir.join("RomFS.img"))?.is_some()
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[derive(Default)]
struct Input {
    nups: Vec<PathBuf>,
    dump: bool,
    existing: bool,
}

fn discover(root: &Path, mode: &str) -> Result<Input> {
    let mut input = Input::default();
    let read_nups = matches!(mode, "probe" | "nups");
    if !directory(root)? {
        if read_nups {
            let parent = root
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            dump::folder(parent)?;
            ensure!(
                is_nup(root),
                "not a folder or a NUP file: {}",
                root.display()
            );
            input.nups.push(root.to_owned());
        }
        return Ok(input);
    }
    dump::folder(root)?;
    let mut candidates = Vec::new();
    for item in root.read_dir()? {
        let item = item?;
        if item.file_name().as_encoded_bytes().starts_with(b"._") {
            continue;
        }
        let path = item.path();
        if ["nsp", "xci", "nsz", "xcz"]
            .iter()
            .any(|ext| extension(&path, ext))
        {
            // Any package takes precedence over a NUP or a previous build.
            if file(path)?.is_some() {
                return Ok(input);
            }
        } else if read_nups && extension(&path, "nup") {
            candidates.push(path);
        }
    }
    for path in candidates {
        if let Some(path) = file(path)?
            && is_nup(&path)
        {
            input.nups.push(path);
        }
    }
    input.nups.sort_unstable();
    if input.nups.is_empty() {
        input.dump = matches!(mode, "probe" | "folder") && is_dump(root)?;
        input.existing = !input.dump && matches!(mode, "probe" | "looks") && looks_extracted(root)?;
    }
    Ok(input)
}

fn image(path: &Path) -> Result<()> {
    Image::from_file(regular(path)?, path, MAX_INDEX)?;
    Ok(())
}

fn scan(root: &Path, want: Option<u64>) -> Result<(u64, Vec<(String, PathBuf)>)> {
    dump::folder(root)?;
    let mut updates = Vec::new();
    let mut ids = BTreeSet::new();
    // Check bad versions in path order, then return them in numeric order.
    let entries = files::children(&root.join("extract"))
        .with_context(|| format!("{}: no extract/v* folders", root.display()))?;
    for game in entries {
        let Some(tag) = version(&game) else { continue };
        if !directory(&game)? {
            continue;
        }
        let exefs = game.join("ExeFS");
        let npdm = exefs.join("main.npdm");
        ensure!(
            directory(&exefs)?
                && file(exefs.join("main"))?.is_some()
                && file(npdm.clone())?.is_some(),
            "{}: no ExeFS/main and ExeFS/main.npdm",
            game.display()
        );
        image(&game.join("RomFS.img"))
            .map_err(|e| anyhow::anyhow!("{}: no valid RomFS.img ({e})", game.display()))?;
        let siblings = game.join("romfs_programs");
        if directory(&siblings)? {
            for path in files::children(&siblings)? {
                if extension(&path, "img") && !directory(&path)? {
                    image(&path).map_err(|e| {
                        anyhow::anyhow!("{}: invalid sibling RomFS image ({e})", path.display())
                    })?;
                }
            }
        }
        ids.insert(program_id(&npdm)?);
        updates.push((tag.to_owned(), game));
    }
    let app = *ids.first().with_context(|| {
        format!(
            "{}: no extract/v* with ExeFS and a valid RomFS.img",
            root.display()
        )
    })?;
    ensure!(
        ids.len() == 1,
        "{}: extracted versions have different title IDs: {}",
        root.display(),
        ids.iter()
            .map(|id| format!("{id:016X}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    if let Some(want) = want {
        ensure!(
            want == app,
            "no game {want:016X} (--title-id / TITLE_ID) in {}, which holds {app:016X}",
            root.display()
        );
    }
    // Preserve arbitrarily long canonical version tags without truncation.
    updates.sort_unstable_by(|(a, _), (b, _)| (a.len(), a).cmp(&(b.len(), b)));
    Ok((app, updates))
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let [mode, root, rest @ ..] = args else {
        bail!("Expected discovery mode and input")
    };
    match mode.to_str() {
        Some("scan") if rest.len() <= 1 => {
            let want = rest
                .first()
                .map(|id| {
                    let id = id.to_str().context("Invalid title ID")?;
                    ensure!(
                        id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()),
                        "Invalid title ID"
                    );
                    Ok::<_, anyhow::Error>(u64::from_str_radix(id, 16)?)
                })
                .transpose()?;
            println!("{}", serde_json::to_string(&scan(root, want)?)?);
        }
        Some(mode @ ("probe" | "folder" | "looks" | "nups")) if rest.is_empty() => {
            let input = discover(root, mode)?;
            let kind = if !input.nups.is_empty() {
                Some("nup")
            } else {
                input.dump.then_some("folder")
            };
            println!(
                "{}",
                serde_json::to_string(&(input.nups, kind, input.existing))?
            );
        }
        _ => bail!("Invalid build discovery arguments"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn fresh_probe_observes_same_length_replacements_and_input_priority() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let previous = root.join("extract/v0");
        fs::create_dir_all(&previous)?;
        fs::write(previous.join("RomFS.img"), b"incomplete")?;
        let nup = root.join("update.NUP");
        let package = root.join("container.xci");
        let probe = || discover(root, "probe");
        fs::write(&nup, b"NUP")?;
        assert_eq!(probe()?.nups, std::slice::from_ref(&nup));
        fs::write(&package, b"")?;
        let candidate = probe()?;
        assert!(candidate.nups.is_empty() && !candidate.dump && !candidate.existing);
        fs::remove_file(package)?;
        // A candidate changed between probes. A cached answer based on the
        // name and byte count alone would still select the NUP.
        fs::write(nup, b"bad")?;
        assert!(probe()?.existing);
        fs::remove_file(previous.join("RomFS.img"))?;
        assert!(!probe()?.existing);
        Ok(())
    }

    #[test]
    fn refuses_noncanonical_version_paths_and_malformed_requested_ids() {
        for invalid in ["", "v", "v-1", "v+1", "v01", "v.1", "V1", "v1.tmp"] {
            assert_eq!(version(Path::new(invalid)), None);
        }
        for id in [
            "",
            "00",
            "0x10000000000000",
            "fffffffffffffffff",
            "000000000000000g",
        ] {
            let args = ["scan", "unused", id].map(PathBuf::from);
            assert_eq!(run(&args).unwrap_err().to_string(), "Invalid title ID");
        }
    }
}
