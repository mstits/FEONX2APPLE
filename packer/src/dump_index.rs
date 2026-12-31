//! Discover an extracted folder's base, update, add-on and program directories.
//! Keep paths relative when the driver supplied a relative root.
use crate::{
    dump,
    dump_files::{code, control, directory, program_id},
    metadata::regular,
};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use std::{
    collections::HashMap,
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
};

fn directories(root: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    if directory(root)? {
        for item in root.read_dir()? {
            let path = item?.path();
            if directory(&path)? {
                paths.push(path);
            }
        }
    }
    Ok(paths)
}

// Preserve insertion order and the original mapping's last value for
// equivalent decimal or hexadecimal spellings, such as 01 and 1.
#[derive(Default)]
struct Paths {
    entries: Vec<(u64, PathBuf)>,
    positions: HashMap<u64, usize>,
}

impl Paths {
    fn insert(&mut self, number: u64, path: PathBuf) {
        let index = *self.positions.entry(number).or_insert(self.entries.len());
        if index == self.entries.len() {
            self.entries.push((number, path));
        } else {
            self.entries[index].1 = path;
        }
    }
}

pub(crate) fn updates(root: &Path) -> Result<Vec<(u64, PathBuf)>> {
    let mut paths = Paths::default();
    for dir in directories(&root.join("updates"))? {
        let Some(name) = dir.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !name.bytes().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let number = name
            .parse()
            .with_context(|| format!("Invalid version {name}"))?;
        paths.insert(number, dir);
    }
    Ok(paths.entries)
}

pub(crate) fn complete(src: &Path) -> Result<bool> {
    Ok(directory(src)? && code(src)?.is_some() && directory(&src.join("romfs"))?)
}

// Only a valid pair takes precedence over base/ or a flat folder.
pub(crate) fn programs(root: &Path) -> Result<Vec<(u64, PathBuf, u64)>> {
    let first = root.join("game_switch1");
    let second = root.join("game_switch2");
    if complete(&first)?
        && complete(&second)?
        && let Ok(a) = program_id(&first.join("exefs/main.npdm"))
        && let Ok(b) = program_id(&second.join("exefs/main.npdm"))
        && a & 0xfff == 0
        && b & 0xfff != 0
    {
        return Ok(vec![(0, first, a), (b & 0xfff, second, b)]);
    }
    Ok(Vec::new())
}

// A version can supply the save owner, the add-on base or both. Search
// independently from newest to oldest, reading only those two NACP fields.
fn identities<'a>(app: u64, sources: impl Iterator<Item = &'a PathBuf>) -> Result<(u64, u64)> {
    let (mut owner, mut aoc) = (0, 0);
    for src in sources {
        let Some(path) = control(src, app)? else {
            continue;
        };
        let file = regular(&path)?;
        if file.metadata()?.len() < 0x3080 {
            continue;
        }
        let mut ids = [0; 16];
        file.read_exact_at(&mut ids, 0x3070)?;
        if aoc == 0 {
            aoc = u64::from_le_bytes(ids[..8].try_into().unwrap());
        }
        if owner == 0 {
            owner = u64::from_le_bytes(ids[8..].try_into().unwrap());
        }
        if owner != 0 && aoc != 0 {
            break;
        }
    }
    if owner == 0 {
        owner = app & !0xfff;
    }
    if aoc == 0 {
        aoc = owner
            .checked_add(0x1000)
            .context("Add-on content base ID overflow")?;
    }
    Ok((owner, aoc))
}

fn title_id(name: &str) -> Option<u64> {
    let name = name.trim();
    let name = name.strip_prefix('+').unwrap_or(name);
    let prefix = name.strip_prefix("0x").or_else(|| name.strip_prefix("0X"));
    let digits = match prefix {
        Some(s) => s.strip_prefix('_').unwrap_or(s),
        None => name,
    };
    if !digits
        .split('_')
        .all(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_hexdigit()))
    {
        return None;
    }
    u64::from_str_radix(&digits.replace('_', ""), 16).ok()
}

fn addons(root: &Path, owner: u64, aoc: u64) -> Result<Vec<(u64, PathBuf)>> {
    let mut dirs = directories(&root.join("dlc"))?;
    dirs.sort_unstable();
    let mut result = Paths::default();
    for dir in dirs {
        let id = dir
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(title_id)
            .with_context(|| format!("{}: not a DLC title ID", dir.display()))?;
        ensure!(
            id.checked_sub(aoc).is_some_and(|n| (1..=2000).contains(&n)),
            "{}: {id:016X} is not a DLC of {owner:016X} (its add-on content IDs start at {aoc:016X})",
            dir.display()
        );
        let mut roots = Vec::new();
        for sub in directories(&dir)? {
            let candidate = sub.join("romfs");
            if directory(&candidate)? {
                roots.push(candidate);
            }
        }
        let flat = dir.join("romfs");
        if roots.is_empty() && directory(&flat)? {
            roots.push(flat);
        }
        ensure!(
            roots.len() == 1,
            "{}: expected one <n>/romfs folder, found {}",
            dir.display(),
            roots.len()
        );
        result.insert(id, roots.pop().unwrap());
    }
    Ok(result.entries)
}

pub(crate) fn base(root: &Path, programs: &[(u64, PathBuf, u64)]) -> Result<Option<PathBuf>> {
    let named = root.join("base");
    let base = if let Some((_, path, _)) = programs.first() {
        Some(path.clone())
    } else if directory(&named)? && code(&named)?.is_some() {
        Some(named)
    } else if complete(root)? {
        Some(root.to_owned())
    } else {
        None
    };
    Ok(base)
}

pub(crate) fn source<'a>(
    base: &'a Option<PathBuf>,
    newest: &[&'a (u64, PathBuf)],
) -> Result<Option<&'a PathBuf>> {
    // A base can supply only code when an update supplies its RomFS.
    // With no base, take the latest update that supplies both.
    for path in base.iter().chain(newest.iter().map(|(_, p)| p)) {
        if directory(&path.join("romfs"))? && (base.is_some() || code(path)?.is_some()) {
            return Ok(Some(base.as_ref().unwrap_or(path)));
        }
    }
    Ok(None)
}

#[derive(Serialize)]
pub(crate) struct Inventory {
    pub app: u64,
    pub aoc_base: u64,
    pub base: Option<PathBuf>,
    pub updates: Vec<(u64, PathBuf)>,
    pub dlc: Vec<(u64, PathBuf)>,
    pub programs: Vec<(u64, PathBuf, u64)>,
}

pub(crate) fn scan(root: &Path) -> Result<Inventory> {
    dump::folder(root)?;
    let programs = programs(root)?;
    let base = base(root, &programs)?;
    let updates = updates(root)?;
    let mut newest: Vec<_> = updates.iter().collect();
    newest.sort_unstable_by_key(|(n, _)| std::cmp::Reverse(*n));
    let source = source(&base, &newest)?.with_context(|| format!("{}: no base/exefs/main.npdm with a RomFS in base/ or updates/<version>/, nor exefs/main.npdm and romfs in the folder or in updates/<version>/", root.display()))?;
    let app = match programs.first() {
        Some((_, _, id)) => *id,
        None => program_id(&source.join("exefs/main.npdm"))?,
    };
    ensure!(
        app & 0x800 == 0,
        "{}: base program ID {app:016X} is not a base title ID",
        root.display()
    );
    let sources = newest.into_iter().map(|(_, p)| p).chain(&base);
    let (owner, aoc_base) = identities(app, sources)?;
    let dlc = addons(root, owner, aoc_base)?;
    Ok(Inventory {
        app,
        aoc_base,
        base,
        updates,
        dlc,
        programs,
    })
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let [root] = args else {
        bail!("Expected one dump directory")
    };
    println!("{}", serde_json::to_string(&scan(root)?)?);
    Ok(())
}
