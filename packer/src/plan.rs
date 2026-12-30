use crate::{files, shaders};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::{Component, Path, PathBuf},
};

pub type Options = BTreeMap<String, String>;
pub struct Plan {
    pub out: PathBuf,
    pub key: PathBuf,
    pub runner: PathBuf,
    pub host: PathBuf,
    pub bundle: String,
    pub options: Options,
    pub programs: Vec<Program>,
    pub mods: Vec<PathBuf>,
    pub pso: Vec<PathBuf>,
    pub fonts: Vec<PathBuf>,
    pub assets: BTreeMap<PathBuf, PathBuf>,
    pub copies: BTreeMap<String, PathBuf>,
}
pub struct Program {
    pub id: u8,
    pub modules: Vec<PathBuf>,
    pub tables: Vec<PathBuf>,
    pub folder: PathBuf,
    pub rom: PathBuf,
    pub msl: PathBuf,
    pub shaders: Vec<PathBuf>,
    pub html: Option<PathBuf>,
}
fn leaf(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', ':', '\t', '\r', '\n'])
}
fn modules(path: &Path) -> Result<Vec<PathBuf>> {
    let list = files::selected(path, |name| {
        name == "nro.tsv"
            || [
                ".bin",
                ".tr.idx",
                ".fixups.tsv",
                ".gates.tsv",
                ".cuts.tsv",
                ".obs.tsv",
                ".changed.tsv",
                ".exefs.tsv",
            ]
            .iter()
            .any(|suffix| name.ends_with(suffix))
    })?;
    let mut arm32 = BTreeSet::new();
    let mut arm64 = false;
    for item in &list {
        let name = item
            .file_name()
            .unwrap()
            .to_str()
            .context("Invalid module name")?;
        if let Some(stem) = name.strip_suffix(".patched.bin") {
            arm64 = true;
            ensure!(
                list.contains(&path.join(format!("{stem}.fixups.tsv"))),
                "No fixups for {name}"
            );
        } else if let Some(stem) = name
            .strip_suffix(".tr.bin")
            .or_else(|| name.strip_suffix(".tr.idx"))
            .or_else(|| name.strip_suffix(".bin"))
        {
            arm32.insert(stem);
        } else if let Some(stem) = name.strip_suffix(".fixups.tsv") {
            use std::io::{BufRead, BufReader};
            for line in BufReader::new(fs::File::open(item)?).lines().take(64) {
                let line = line?;
                if let Some(arch) = line.strip_prefix("# ARCH")
                    && matches!(arch.trim(), "32" | "0x32")
                {
                    arm32.insert(stem);
                    break;
                }
            }
        }
    }
    ensure!(arm64 || !arm32.is_empty(), "No rewritten modules");
    ensure!(
        !arm64 || arm32.is_empty(),
        "Mixed ARM64 and translated guest modules"
    );
    for name in arm32 {
        for ext in ["bin", "tr.bin", "tr.idx", "fixups.tsv"] {
            ensure!(
                list.contains(&path.join(format!("{name}.{ext}"))),
                "Incomplete translated module {name}"
            );
        }
    }
    Ok(list)
}
impl Program {
    fn from(id: u8, patch: &str, rom: &str, msl: &str, tables: &str, html: &str) -> Result<Self> {
        ensure!(
            id < 16 && !rom.is_empty() && !patch.is_empty() && !tables.is_empty(),
            "Incomplete program arguments"
        );
        let modules = modules(Path::new(patch))?;
        let rom = PathBuf::from(rom);
        let meta = rom.symlink_metadata()?;
        ensure!(meta.is_file() || meta.is_dir(), "Invalid game data");
        let msl = PathBuf::from(msl);
        let folder = PathBuf::from(tables);
        ensure!(
            folder.symlink_metadata()?.is_dir(),
            "Invalid table directory"
        );
        let mut tables = files::selected(&folder, |s| {
            matches!(
                s,
                "shader_map.tsv"
                    | "c1_full.tsv"
                    | "cb_extent.tsv"
                    | "shader_pairs.tsv"
                    | "pso_pairs.tsv"
            )
        })?;
        if let Some(file) = ["pso_manifest.tsv.gz", "pso_manifest.tsv"]
            .iter()
            .map(|name| folder.join(name))
            .find(|p| p.is_file())
        {
            tables.push(file)
        }
        let shaders = shaders::inputs(&msl, &folder)?;
        let html = (!html.is_empty() && Path::new(html).is_dir()).then(|| PathBuf::from(html));
        Ok(Self {
            id,
            modules,
            tables,
            folder,
            rom,
            msl,
            shaders,
            html,
        })
    }
    pub fn room(&self) -> &'static str {
        if self.rom.is_file() {
            "romfs.img"
        } else {
            "romfs"
        }
    }
}
impl Plan {
    pub fn read(args: impl IntoIterator<Item = String>, executable: &Path) -> Result<Self> {
        let mut args = args.into_iter();
        let raw = PathBuf::from(args.next().context("Expected output.app")?);
        ensure!(
            raw.extension().is_some_and(|s| s == "app"),
            "Output must end in .app"
        );
        let parent = raw.parent().context("Missing app parent")?;
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
        let out = env::current_dir()?
            .join(parent)
            .canonicalize()?
            .join(raw.file_name().context("Missing app filename")?);
        let mut opt = Options::new();
        let mut mods = Vec::new();
        let mut extra = Vec::new();
        while let Some(flag) = args.next() {
            let name = flag.strip_prefix("--").context("Expected option name")?;
            let value = args
                .next()
                .with_context(|| format!("Missing value for {flag}"))?;
            match name {
                "romfs-overlay" => {
                    ensure!(
                        Path::new(&value).symlink_metadata()?.is_dir(),
                        "Missing overlay"
                    );
                    mods.push(PathBuf::from(value));
                }
                "program" => extra.push(value),
                "runtime-python" => bail!("Only offline shaders are supported"),
                "prewarm-upload-url" => {}
                "host" | "patched" | "romfs" | "msl" | "msl-name" | "tables" | "font" | "aoc"
                | "pso" | "pso-pairs" | "html" | "control-nacp" | "env-file" | "settings"
                | "title-id" | "name" | "version" | "package-version" | "bundle-id"
                | "category" | "lang" | "marker" | "icon" | "control" | "sign" | "key" => {
                    ensure!(opt.insert(name.into(), value).is_none(), "Duplicate {flag}");
                }
                _ => bail!("Unknown option {flag}"),
            }
        }
        for k in [
            "host", "patched", "romfs", "msl", "tables", "font", "title-id", "name",
        ] {
            ensure!(
                opt.get(k).is_some_and(|s| k == "msl" || !s.is_empty()),
                "Missing --{k}"
            );
        }
        let title = &opt["title-id"];
        ensure!(
            title.len() == 16 && title.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid title ID"
        );
        let bundle = opt
            .get("bundle-id")
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| format!("org.nxnative.{}", title.to_ascii_lowercase()));
        ensure!(
            bundle.len() <= 255
                && bundle
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')),
            "Invalid bundle ID"
        );
        if let Some(name) = opt.get("msl-name") {
            ensure!(leaf(name), "Unsafe shader library name");
        }
        let runner = executable.with_file_name("feo-runner");
        let host = PathBuf::from(&opt["host"]);
        let mut first = Program::from(
            0,
            &opt["patched"],
            &opt["romfs"],
            &opt["msl"],
            &opt["tables"],
            opt.get("html").map_or("", String::as_str),
        )?;
        if let Some(marker) = opt.get("marker").filter(|m| !m.is_empty()) {
            ensure!(
                Path::new(marker)
                    .components()
                    .all(|c| matches!(c, Component::Normal(_))),
                "Invalid marker path"
            );
            ensure!(
                if first.rom.is_dir() {
                    first.rom.join(marker).try_exists()?
                } else {
                    shaders::has_marker(&first.rom, marker)?
                },
                "Missing game marker"
            );
        }
        if let Some(p) = opt.get("pso-pairs")
            && !first.tables.iter().any(|p| p.ends_with("pso_pairs.tsv"))
        {
            ensure!(
                Path::new(p).ends_with("pso_pairs.tsv"),
                "Invalid pipeline pairs name"
            );
            first.tables.push(p.into());
        }
        let mut programs = vec![first];
        for record in extra {
            let parts: Vec<_> = record.split('\t').collect();
            ensure!(parts.len() == 6, "Invalid additional program");
            let id = parts[0].parse::<u8>()?;
            ensure!(
                !programs.iter().any(|p| p.id == id),
                "Duplicate program index"
            );
            programs.push(Program::from(
                id, parts[1], parts[2], parts[3], parts[4], parts[5],
            )?);
        }
        let pso = if let Some(dir) = opt.get("pso") {
            let paths = files::selected(Path::new(dir), |n| {
                n.ends_with(".mtl4a")
                    || n.ends_with(".keys")
                    || matches!(
                        n,
                        "prebuilt.tsv" | "rest_pairs.tsv" | "archive.tsv" | "prewarm.tsv"
                    )
            })?;
            ensure!(
                paths.iter().any(|p| p.ends_with("prebuilt.tsv"))
                    && paths
                        .iter()
                        .any(|p| p.extension().is_some_and(|e| e == "mtl4a")),
                "Incomplete pipeline archive"
            );
            paths
        } else {
            vec![]
        };
        let fonts = files::selected(Path::new(&opt["font"]), |s| s.ends_with(".ttf"))?;
        let mut assets = BTreeMap::from([
            (
                PathBuf::from("game_profile.tsv"),
                host.with_file_name("game_profile.tsv"),
            ),
            (
                PathBuf::from("mac_menu_l10n.json"),
                runner.with_file_name("mac_menu_l10n.json"),
            ),
        ]);
        for (key, dest) in [
            ("settings", "dm/launcher.json"),
            ("env-file", "dm/env.txt"),
            ("control-nacp", "control.nacp"),
        ] {
            if let Some(v) = opt.get(key) {
                assets.insert(dest.into(), v.into());
            }
        }
        if programs[0].rom.is_file() {
            let id = PathBuf::from(format!("{}.id", opt["romfs"]));
            if id.is_file() {
                assets.insert("romfs.img.id".into(), id);
            }
        }
        let mut copies = BTreeMap::new();
        if let Some(dir) = opt.get("aoc") {
            ensure!(
                Path::new(dir).symlink_metadata()?.is_dir(),
                "Invalid add-on content directory"
            );
            copies.insert("AddOnContent".into(), dir.into());
        }
        let extra = programs[0].rom.with_file_name("romfs_programs");
        if extra.is_dir() {
            copies.insert("GameDataPrograms".into(), extra);
        }
        let key = opt
            .get("key")
            .map_or_else(|| out.with_extension("app.key"), PathBuf::from);
        ensure!(
            key.extension().is_some_and(|s| s == "key"),
            "Expected a .key cache path"
        );
        Ok(Self {
            out,
            key,
            host,
            runner,
            bundle,
            options: opt,
            programs,
            mods,
            pso,
            fonts,
            assets,
            copies,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inventory() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let t = tmp.path();
        for i in 0..200 {
            let d = t.join(i.to_string());
            fs::create_dir(&d)?;
            fs::write(d.join("main.patched.bin"), [1])?;
            assert!(modules(&d).is_err());
            fs::write(d.join("main.fixups.tsv"), "# data")?;
            assert_eq!(modules(&d)?.len(), 2);
            fs::write(d.join("main.tr.idx"), [2])?;
            assert!(modules(&d).is_err());
            fs::remove_file(d.join("main.patched.bin"))?;
            fs::write(d.join("main.bin"), [3])?;
            assert!(modules(&d).is_err());
            fs::write(d.join("main.tr.bin"), [4])?;
            assert_eq!(modules(&d)?.len(), 4);
        }
        Ok(())
    }
}
