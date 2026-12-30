//! Build profile-discovery input without unpacking every RomFS file.
//! Each program has its own overlay. The selected program wins on a path
//! collision, while the disk estimate must count every program separately.
use super::{Child, Table, Tree, hex};
use crate::{codec::Worker, files};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    ffi::OsStr,
    fs::{self, File},
    io::{BufWriter, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

pub(super) struct Program<'a> {
    id: Option<u16>,
    tree: Tree<'a>,
}

pub(super) fn groups<'a, 'b>(
    selected: Vec<(Table<'a>, &'a [u8; 64], bool)>,
    scopes: impl Iterator<Item = &'b OsStr>,
) -> Result<Vec<Program<'a>>> {
    let mut groups: Vec<Program<'a>> = vec![];
    for ((t, p, partial), scope) in selected.into_iter().zip(scopes) {
        let id = if scope == "-" {
            None
        } else {
            let id = scope
                .to_str()
                .context("Invalid program number")?
                .parse::<u16>()?;
            ensure!(id < 4096, "Invalid program number");
            Some(id)
        };
        if groups.last().is_none_or(|g| g.id != id) {
            ensure!(
                groups.is_empty() == id.is_none() && !groups.iter().any(|g| g.id == id),
                "Invalid program order"
            );
            groups.push(Program {
                id,
                tree: Tree(vec![BTreeMap::new()]),
            });
        }
        groups.last_mut().unwrap().tree.layer(&t, p, partial)?;
    }
    Ok(groups)
}

pub(super) fn size(programs: &[Program<'_>]) -> Result<u64> {
    let mut total = 0u64;
    for program in programs {
        let mut todo = vec![0usize];
        while let Some(folder) = todo.pop() {
            for item in program.tree.0[folder].values() {
                match item {
                    Child::Dir(id) => todo.push(*id as usize),
                    Child::File(file) => {
                        total = total
                            .checked_add(file.size)
                            .context("RomFS size overflow")?
                    }
                }
            }
        }
    }
    Ok(total)
}

pub(super) fn write(programs: &[Program<'_>], out: &Path) -> Result<usize> {
    let lock = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(out)?;
    lock.try_lock().context("Another survey is active")?;
    let manifest = out.join("romfs_manifest.tsv");
    let modules = out.join("romfs_nro");
    ensure!(
        !super::exists(&manifest)? && !super::exists(&modules)?,
        "Survey output exists"
    );
    let tmp = tempfile::tempdir_in(out)?;
    let nro = tmp.path().join("romfs_nro");
    let mut file = tempfile::NamedTempFile::new_in(out)?;
    let mut rows = BufWriter::with_capacity(256 << 10, file.as_file_mut());
    writeln!(rows, "# path\tbytes\tfirst 32 bytes (hex)")?;
    let mut worker = Worker::new();
    let mut seen = HashSet::new();
    let mut buf = [0; 32];
    let mut count = 0usize;
    let mut budget = 512usize << 20;
    for program in programs {
        let tag = program
            .id
            .map(|id| format!("\tprogram:{id}"))
            .unwrap_or_default();
        let mut folders = VecDeque::from([(0usize, String::new())]);
        while let Some((id, prefix)) = folders.pop_front() {
            for (&name, child) in &program.tree.0[id] {
                let name = std::str::from_utf8(name)?;
                ensure!(!name.contains(['\t', '\n', '\r']), "Invalid manifest path");
                budget = budget
                    .checked_sub(prefix.len() + name.len() + 1)
                    .context("Oversized manifest paths")?;
                let path = format!("{prefix}/{name}");
                let Child::File(x) = child else {
                    if let Child::Dir(dir) = child {
                        folders.push_back((*dir as usize, path));
                    }
                    continue;
                };
                if programs.len() > 1 && !seen.insert(path.clone()) {
                    continue;
                }
                let n = worker.prefix(x, &mut buf)?;
                writeln!(rows, "{path}\t{}\t{}{tag}", x.size, hex(&buf[..n]))?;
                if name
                    .as_bytes()
                    .last_chunk::<4>()
                    .is_some_and(|end| end.eq_ignore_ascii_case(b".nro"))
                {
                    let target = nro.join(&path[1..]);
                    fs::create_dir_all(target.parent().unwrap())?;
                    let mut f = File::options()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .open(target)?;
                    worker.copy(x, &mut f)?;
                    f.sync_all()?;
                }
                count += 1;
            }
        }
    }
    rows.flush()?;
    drop(rows);
    file.as_file().sync_all()?;
    let has_modules = nro.try_exists()?;
    if has_modules {
        files::swap(&nro, &modules, false)?;
    }
    if let Err(error) = file.persist_noclobber(&manifest) {
        if has_modules {
            files::swap(&modules, &nro, false)?;
        }
        return Err(error.into());
    }
    Ok(count)
}
