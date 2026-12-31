//! Stage a version's executable files and control metadata in a private folder.
use crate::{extraction::Npdm, files, metadata::regular, settings::LABELS};
use anyhow::{Result, ensure};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

// Examine each component before descending. A missing optional candidate
// allows a fallback, while a link must never redirect the survey elsewhere.
fn kind(path: &Path) -> Result<Option<fs::FileType>> {
    match path.symlink_metadata() {
        Ok(meta) => {
            ensure!(
                meta.is_file() || meta.is_dir(),
                "Unsupported dump entry {}",
                path.display()
            );
            Ok(Some(meta.file_type()))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn file(path: PathBuf) -> Result<Option<PathBuf>> {
    Ok(kind(&path)?.is_some_and(|t| t.is_file()).then_some(path))
}

pub(crate) fn directory(path: &Path) -> Result<bool> {
    Ok(kind(path)?.is_some_and(|t| t.is_dir()))
}

pub(crate) fn code(src: &Path) -> Result<Option<PathBuf>> {
    let exefs = src.join("exefs");
    if directory(&exefs)? {
        file(exefs.join("main.npdm"))
    } else {
        Ok(None)
    }
}

fn read_npdm(path: &Path) -> Result<Npdm> {
    let mut npdm = Npdm::new();
    io::copy(&mut regular(path)?, &mut npdm)?;
    Ok(npdm)
}

pub(crate) fn program_id(path: &Path) -> Result<u64> {
    read_npdm(path)?
        .id()
        .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))
}

fn control_dirs(src: &Path, ounce: bool) -> Result<Vec<PathBuf>> {
    let ctrl = src.join("control");
    let mut dirs = Vec::new();
    if directory(&ctrl)? {
        let edition = ctrl.join("Acd_1");
        if ounce && directory(&edition)? {
            dirs.push(edition);
        }
        dirs.push(ctrl);
    }
    dirs.push(src.to_owned());
    Ok(dirs)
}

fn nacp(dirs: &[PathBuf]) -> Result<Option<PathBuf>> {
    for dir in dirs {
        if let Some(path) = file(dir.join("control.nacp"))? {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

pub(crate) fn control(src: &Path, app: u64) -> Result<Option<PathBuf>> {
    let id = code(src)?
        .as_deref()
        .and_then(|path| program_id(path).ok())
        .unwrap_or(app);
    nacp(&control_dirs(src, id >> 56 == 4)?)
}

pub(crate) fn pick_icon(dir: &Path) -> Result<Option<PathBuf>> {
    for label in LABELS {
        let name = format!("icon_{}.dat", label.replace(' ', ""));
        if let Some(path) = file(dir.join(name))? {
            return Ok(Some(path));
        }
    }
    // Unknown locales follow the known ones, in filename order.
    for entry in files::children(dir)? {
        let name = entry.file_name().unwrap().as_encoded_bytes();
        if name.starts_with(b"icon_")
            && name.ends_with(b".dat")
            && let Some(path) = file(entry)?
        {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

pub(crate) fn stage(src: &Path, out: &Path) -> Result<Npdm> {
    for dir in [src, out] {
        ensure!(
            kind(dir)?.is_some_and(|t| t.is_dir()),
            "Expected directory {}",
            dir.display()
        );
    }
    let exefs = out.join("ExeFS");
    stage_modules(src, &exefs)?;

    // Use the staged NPDM, so the metadata choice matches the copied code.
    // An unrecognized NPDM falls back to the standard control directory.
    let npdm = read_npdm(&exefs.join("main.npdm"))?;
    stage_control(src, out, npdm.id().is_ok_and(|id| id >> 56 == 4))?;
    Ok(npdm)
}

pub(crate) fn stage_modules(src: &Path, exefs: &Path) -> Result<()> {
    fs::create_dir(exefs)?;
    for entry in files::children(&src.join("exefs"))? {
        let name = entry.file_name().unwrap();
        if name.as_encoded_bytes().starts_with(b".") || entry.symlink_metadata()?.is_dir() {
            continue;
        }
        files::transfer(&entry, &exefs.join(name))?;
    }

    Ok(())
}

pub(crate) fn sources(src: &Path, ounce: bool) -> Result<[Option<PathBuf>; 2]> {
    let dirs = control_dirs(src, ounce)?;

    // A partial edition directory can supply one file without the other.
    let nacp = nacp(&dirs)?;
    let mut icon = None;
    for dir in dirs {
        icon = pick_icon(&dir)?;
        if icon.is_some() {
            break;
        }
    }
    if icon.is_none() {
        icon = file(src.join("icon.jpg"))?;
    }
    Ok([nacp, icon])
}

pub(crate) fn stage_control(src: &Path, out: &Path, ounce: bool) -> Result<()> {
    let [nacp, icon] = sources(src, ounce)?;
    for (source, dest) in [(nacp, "control.nacp"), (icon, "icon.jpg")] {
        if let Some(source) = source {
            files::transfer(&source, &out.join(dest))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn version(prefix: u8) -> Result<tempfile::TempDir> {
        let src = tempfile::tempdir()?;
        let code = src.path().join("exefs");
        fs::create_dir(&code)?;
        let mut meta = [0; 0xa8];
        meta[..4].copy_from_slice(b"META");
        meta[0x70] = 0x90;
        meta[0x74] = 0x18;
        meta[0x90..0x94].copy_from_slice(b"ACI0");
        meta[0xa7] = prefix;
        fs::write(code.join("main.npdm"), meta)?;
        Ok(src)
    }

    #[test]
    fn edition_fallback_is_independent_for_each_file() -> Result<()> {
        for prefix in [1, 4] {
            let src = version(prefix)?;
            let selected = src.path().join("control/Acd_1");
            fs::create_dir_all(&selected)?;
            fs::write(src.path().join("control.nacp"), b"loose")?;
            fs::write(src.path().join("control/control.nacp"), b"standard")?;
            fs::write(src.path().join("control/icon_AmericanEnglish.dat"), b"US")?;
            for mask in 0..4 {
                let out = tempfile::tempdir()?;
                if mask & 1 != 0 {
                    fs::write(selected.join("control.nacp"), b"edition")?;
                }
                if mask & 2 != 0 {
                    fs::write(selected.join("icon_BritishEnglish.dat"), b"GB")?;
                }
                stage(src.path(), out.path())?;
                let expected: &[u8] = if prefix == 4 && mask & 1 != 0 {
                    b"edition"
                } else {
                    b"standard"
                };
                assert_eq!(fs::read(out.path().join("control.nacp"))?, expected);
                assert_eq!(
                    fs::read(out.path().join("icon.jpg"))?,
                    if prefix == 4 && mask & 2 != 0 {
                        b"GB"
                    } else {
                        b"US"
                    }
                );
                if mask & 1 != 0 {
                    fs::remove_file(selected.join("control.nacp"))?;
                }
            }
        }
        Ok(())
    }

    #[test]
    fn loose_files_and_icon_order() -> Result<()> {
        let src = version(1)?;
        let root = src.path();
        fs::write(root.join("exefs/main"), b"code")?;
        fs::write(root.join("exefs/.other"), b"hidden")?;
        fs::create_dir(root.join("exefs/extra"))?;
        fs::write(root.join("control.nacp"), b"loose")?;
        for name in [
            "icon.jpg",
            "icon_Z.dat",
            "icon_A.dat",
            "icon_BrazilianPortuguese.dat",
            "icon_BritishEnglish.dat",
        ] {
            fs::write(root.join(name), name)?;
            let out = tempfile::tempdir()?;
            stage(root, out.path())?;
            assert_eq!(fs::read(out.path().join("control.nacp"))?, b"loose");
            assert_eq!(fs::read_to_string(out.path().join("icon.jpg"))?, name);
            assert_eq!(fs::read(out.path().join("ExeFS/main"))?, b"code");
            assert_eq!(fs::read_dir(out.path().join("ExeFS"))?.count(), 2);
        }
        Ok(())
    }

    #[test]
    fn refuse_links_in_selected_paths() -> Result<()> {
        let outside = tempfile::tempdir()?;
        fs::write(outside.path().join("file"), b"outside")?;
        for name in [
            "exefs/sdk",
            "control",
            "control/Acd_1",
            "control/control.nacp",
            "icon_A.dat",
            "icon.jpg",
        ] {
            let src = version(4)?;
            let link = src.path().join(name);
            fs::create_dir_all(link.parent().unwrap())?;
            let target = if matches!(name, "control" | "control/Acd_1") {
                outside.path().to_owned()
            } else {
                outside.path().join("file")
            };
            symlink(target, link)?;
            let out = tempfile::tempdir()?;
            assert!(stage(src.path(), out.path()).is_err(), "{name}");
        }
        Ok(())
    }
}
