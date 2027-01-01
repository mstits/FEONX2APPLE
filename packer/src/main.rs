//! Assemble signed Mac apps from a prepared arm64 host and local game assets.
#[cfg(not(all(target_arch = "aarch64", target_os = "macos")))]
compile_error!("The game packer only supports Apple silicon macOS");
mod build_inputs;
mod build_plan;
mod build_reuse;
mod build_scheduler;
mod build_space;
mod capabilities;
mod changed_runs;
mod check_formats;
mod clear_storage;
mod codec;
mod container_inventory;
mod derive;
mod driver_lib;
mod driver_modules;
mod driver_split;
mod dump;
mod dump_files;
mod dump_image;
mod dump_index;
mod dump_pack;
mod dump_prune;
mod dump_stage;
mod dump_tree;
mod existing_build;
mod extraction;
mod files;
mod fingerprints;
mod guest_order;
mod guest_registers;
mod host;
mod image_index;
mod image_reuse;
mod languages;
mod mac_manifest;
mod metadata;
mod metal_jobs;
mod module_plan;
mod module_unwind;
mod nacp_meta;
mod obsolete;
mod plan;
mod prewarm;
mod profile_guess;
mod profile_programs;
mod profile_writer;
mod pso_archive;
mod pso_batch;
mod pso_build;
mod pso_compiler;
mod pso_config;
mod pso_digest;
mod pso_export;
mod pso_identity;
mod pso_keys;
mod pso_libs;
mod pso_pairs;
mod pso_planner;
mod pso_prebuild;
mod pso_records;
mod pso_schedule;
mod pso_targets;
mod pso_tools;
mod pso_warm;
mod pso_worker;
mod regular;
mod rewrite_plan;
mod seen_shaders;
mod settings;
mod shader_cache;
mod shader_dryrun;
mod shader_keys;
mod shader_live;
mod shader_rows;
mod shaders;
mod smolv;
mod tool_probe;
mod versions;

use anyhow::{Context, Result, bail, ensure};
use files::{Stamp, copies, transfer};
use plan::Plan;
use std::{
    env, fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
};

fn verify(app: &Path) -> Result<()> {
    let out = Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict", "--deep"])
        .arg(app)
        .output()?;
    ensure!(
        out.status.success(),
        "Signature verification failed for {}. {}",
        app.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}
fn sign(path: &Path, identity: &str) -> Result<()> {
    let attempt = || {
        Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", identity])
            .arg(path)
            .output()
    };
    let mut out = attempt()?;
    if !out.status.success() && String::from_utf8_lossy(&out.stderr).contains("detritus") {
        // Strip Finder attributes only in this invocation's private staging area.
        ensure!(
            Command::new("/usr/bin/xattr")
                .arg("-cr")
                .arg(path)
                .status()?
                .success(),
            "Cannot clean staged attributes"
        );
        out = attempt()?;
    }
    ensure!(
        out.status.success(),
        "Signing {} failed. {}",
        path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}
fn join_label(name: &str, top: &str) -> String {
    format!("@C@/PlugIns/{name}.bundle/Contents/Resources/{top}")
}
fn data(contents: &Path, id: &str, name: &str) -> Result<PathBuf> {
    let dst = contents
        .join("PlugIns")
        .join(format!("{name}.bundle/Contents"));
    fs::create_dir_all(dst.join("Resources"))?;
    metadata::data_bundle(&dst, id, name)?;
    Ok(dst.join("Resources"))
}
impl Plan {
    fn stamp(&self) -> Result<String> {
        let mut stamp = Stamp::default();
        stamp.field(&serde_json::to_vec(&self.options)?);
        stamp.field(self.bundle.as_bytes());
        let exe = env::current_exe()?;
        let fork = self
            .runner
            .parent()
            .and_then(Path::parent)
            .context("Missing host folder")?
            .join("fork_patches.txt");
        stamp.record(&exe, &self.out)?;
        if fork.is_file() {
            stamp.record(&fork, &self.out)?;
        }
        let commit = fork
            .parent()
            .and_then(Path::parent)
            .context("Missing engine directory")?
            .join(".nxnative-commit");
        if commit.is_file() {
            stamp.record(&commit, &self.out)?;
        }
        for file in [&self.runner, &self.host]
            .into_iter()
            .chain(self.mods.iter())
            .chain(&self.pso)
            .chain(&self.fonts)
            .chain(self.assets.values())
            .chain(self.copies.values())
        {
            stamp.record(file, &self.out)?;
        }
        for key in ["icon", "control"] {
            if let Some(path) = self.options.get(key).map(Path::new).filter(|p| p.is_file()) {
                stamp.record(path, &self.out)?;
            }
        }
        for p in &self.programs {
            stamp.field(&[p.id]);
            stamp.field(p.msl.as_os_str().as_encoded_bytes());
            for file in std::iter::once(&p.rom)
                .chain(&p.modules)
                .chain(&p.tables)
                .chain(&p.shaders)
                .chain(&p.html)
            {
                stamp.record(file, &self.out)?;
            }
        }
        Ok(stamp.finish())
    }
    fn build(&self, app: &Path) -> Result<()> {
        let contents = app.join("Contents");
        let bin = contents.join("MacOS");
        let res = contents.join("Resources");
        let dm = res.join("dm");
        fs::create_dir_all(&bin)?;
        fs::create_dir_all(&dm)?;
        transfer(&self.runner, &bin.join("nxnative"))?;
        transfer(&self.host, &bin.join("dmhost"))?;
        for (name, path) in &self.assets {
            transfer(path, &res.join(name))?;
        }
        copies(&self.fonts, &dm.join("font"))?;
        let resources = |name: &str| data(&contents, &self.bundle, name);
        for (name, path) in &self.copies {
            let dst = if name == "AddOnContent" {
                "aoc"
            } else {
                "romfs_programs"
            };
            transfer(path, &resources(name)?.join(dst))?;
        }
        if !self.mods.is_empty() {
            let dest = resources("Mods")?.join("mods");
            fs::create_dir(&dest)?;
            for (idx, path) in self.mods.iter().enumerate() {
                transfer(path, &dest.join(format!("{idx:03}")))?;
            }
        }
        if !self.pso.is_empty() {
            copies(&self.pso, &resources("PipelineArchive")?.join("pso"))?;
        }
        let shader_folder = resources("ShaderLibraries")?.join("msl");
        fs::create_dir_all(&shader_folder)?;
        let mut rows = Vec::new();
        let mut more = Vec::new();
        for p in &self.programs {
            let idx = p.id;
            let primary = idx == 0;
            let folder = if primary {
                String::new()
            } else {
                format!("p{idx}/")
            };
            let bundle = if primary {
                "GameData".into()
            } else {
                format!("GameData{idx}")
            };
            let dest = dm.join(&folder);
            copies(&p.modules, &dest)?;
            copies(&p.tables, &dest)?;
            if !primary {
                more.extend_from_slice(&p.modules);
            }
            let top = format!("{folder}{}", p.room());
            let place = resources(&bundle)?;
            fs::create_dir_all(place.join(&folder))?;
            transfer(&p.rom, &place.join(&top))?;
            let shader_name = if primary {
                self.options.get("msl-name").map(String::as_str)
            } else {
                None
            };
            shaders::copy(&p.msl, &p.folder, shader_name, &shader_folder.join(&folder))?;
            let arg = format!("@R@/dm/{folder}").trim_end_matches('/').to_owned();
            let mut fields = vec![
                idx.to_string(),
                "exe=@C@/MacOS/dmhost".into(),
                format!("arg={arg}"),
                "cwd=@S@".into(),
                format!("DM_ROMFS={}", join_label(&bundle, &top)),
                format!(
                    "DM_MSL_DIR={}",
                    join_label(
                        "ShaderLibraries",
                        format!("msl/{folder}").trim_end_matches('/')
                    )
                ),
            ];
            if dest.join("shader_map.tsv").is_file() {
                fields.push(format!("DM_NVN_SHMAP={arg}/shader_map.tsv"));
            }
            if primary && !self.pso.is_empty() {
                fields.push(format!(
                    "DM_PSO_BUNDLE={}",
                    join_label("PipelineArchive", "pso")
                ));
            }
            if let Some(src) = &p.html {
                fs::create_dir_all(res.join(&folder))?;
                transfer(src, &res.join(&folder).join("html"))?;
                fields.push(format!("DM_HTML=@R@/{folder}html"));
            }
            if !primary {
                fields.push(format!("DM_PROGRAM={idx}"));
            }
            rows.push(fields.join("\t"));
        }
        if rows.len() > 1 {
            fs::write(dm.join("programs.tsv"), format!("{}\n", rows.join("\n")))?;
        }
        metadata::write(
            &contents,
            &metadata::Info {
                title: &self.options["title-id"],
                name: &self.options["name"],
                bundle: &self.bundle,
                options: &self.options,
                modules: &self.programs[0].modules,
                extra_modules: &more,
                runner: &self.runner,
            },
        )?;
        let id = self
            .options
            .get("sign")
            .filter(|s| !s.is_empty())
            .map_or("-", String::as_str);
        println!("step: signing");
        let nested = files::children(&contents.join("PlugIns"))?;
        // Bound parallel signing jobs to avoid starving disk IO on large games.
        for group in nested.chunks(4) {
            std::thread::scope(|s| -> Result<()> {
                let jobs: Vec<_> = group.iter().map(|p| s.spawn(move || sign(p, id))).collect();
                for job in jobs {
                    job.join()
                        .map_err(|_| anyhow::anyhow!("Signing worker failed"))??;
                }
                Ok(())
            })?;
        }
        sign(&bin.join("dmhost"), id)?;
        sign(app, id)?;
        verify(app)
    }
    fn publish(self) -> Result<()> {
        let parent = self.out.parent().context("Missing output directory")?;
        let lock = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .mode(0o600)
            .truncate(false)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.out.with_extension("app.feo-lock"))?;
        lock.try_lock()
            .context("Another build has this destination open")?;
        let old = match self.out.symlink_metadata() {
            Ok(m) => {
                ensure!(
                    m.is_dir()
                        && self.out.join("Contents/MacOS/nxnative").is_file()
                        && self.out.join("Contents/MacOS/dmhost").is_file(),
                    "Refusing to replace an unrelated app"
                );
                let info = plist::Value::from_file(self.out.join("Contents/Info.plist"))?;
                let title = info
                    .as_dictionary()
                    .and_then(|d| d.get("DMTitleID"))
                    .and_then(|s| s.as_string());
                ensure!(
                    title.is_some_and(|s| s.eq_ignore_ascii_case(&self.options["title-id"])),
                    "Existing game has a different title ID"
                );
                true
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(e.into()),
        };
        let signature = self.stamp()?;
        let stamp = |path: &Path| -> Result<String> {
            let mut values = Stamp::default();
            values.record(path, Path::new(""))?;
            Ok(values.finish())
        };
        let dest = self.key.parent().context("Missing cache directory")?;
        let dest = env::current_dir()?.join(dest);
        fs::create_dir_all(&dest)?;
        ensure!(
            !dest.canonicalize()?.starts_with(&self.out),
            "Cache must be external to the app"
        );
        if let Ok(meta) = self.key.symlink_metadata() {
            ensure!(
                meta.is_file() && meta.len() <= 128 * 1024 * 1024,
                "Invalid app cache"
            );
            let key: serde_json::Value = serde_json::from_reader(fs::File::open(&self.key)?)?;
            ensure!(
                key["inputs"].is_string(),
                "Refusing to overwrite unrelated data"
            );
            if old
                && key["inputs"] == signature
                && key["bundle"] == stamp(&self.out)?
                && verify(&self.out).is_ok()
            {
                println!("app: {}, reused (inputs unchanged)", self.out.display());
                return Ok(());
            }
        }
        let work = tempfile::Builder::new()
            .prefix(".feo-stage-")
            .tempdir_in(parent)?;
        let next = work.path().join("Game.app");
        println!("step: assembling arm64 game app");
        self.build(&next)?;
        ensure!(
            self.stamp()? == signature,
            "Inputs changed during app assembly"
        );
        files::swap(&next, &self.out, old)?;
        let update = || -> Result<()> {
            let key = serde_json::json!({"inputs":signature,"bundle":stamp(&self.out)?});
            let mut file = tempfile::NamedTempFile::new_in(&dest)?;
            file.write_all(&serde_json::to_vec(&key)?)?;
            file.as_file().sync_all()?;
            file.persist(&self.key)?;
            Ok(())
        };
        if let Err(error) = update() {
            if let Err(rollback) = files::swap(&self.out, &next, old) {
                let backup = work.keep();
                bail!(
                    "Cache write failed ({error}) and app rollback failed ({rollback}). Staged data retained at {}",
                    backup.display()
                );
            }
            return Err(error);
        }
        println!("app: {}", self.out.display());
        Ok(())
    }
}
fn main() -> Result<()> {
    let exe = env::current_exe()?;
    let paths = || {
        env::args_os()
            .skip(2)
            .map(PathBuf::from)
            .collect::<Vec<_>>()
    };
    match env::args().nth(1).as_deref() {
        Some(
            "nup-exefs" | "nup-romfs" | "nup-survey" | "nup-size" | "nup-dlc" | "nup-verify"
            | "nup-scan" | "nup-control" | "nup-label" | "nup-index",
        ) => extraction::run(env::args_os().skip(1).collect()),
        Some("shader-key") => shader_keys::run(&paths()),
        Some("check-formats") => check_formats::run(&paths()),
        Some("existing-build") => existing_build::run(&paths()),
        Some("nacp-meta") => nacp_meta::run(&paths()),
        Some("derive") => derive::run(&paths()),
        Some("fingerprints") => fingerprints::run(&paths()),
        Some("module-plan") => module_plan::run(&paths()),
        Some("mac-manifest") => mac_manifest::run(&paths()),
        Some("shader-rows") => shader_rows::run(&paths()),
        Some("seen-shaders") => seen_shaders::run(&paths()),
        Some("shader-dryrun") => shader_dryrun::run(&paths()),
        Some("shader-live") => shader_live::run(&paths()),
        Some("shader-cache") => shader_cache::run(&paths()),
        Some("smolv") => smolv::run(&paths()),
        Some("obsolete") => obsolete::run(&paths()),
        Some("pso-pairs") => pso_pairs::run(&paths()),
        Some("pso-planner") => pso_planner::run(&paths()),
        Some("pso-prebuild") => pso_prebuild::run(&paths()),
        Some("pso-keys") => pso_keys::run(&paths()),
        Some("pso-archive") => pso_archive::run(&paths()),
        Some("pso-identity") => pso_identity::run(&paths()),
        Some("pso-batch") => pso_batch::run(&paths()),
        Some("languages") => languages::run(&paths()),
        Some("profile-guess") => profile_guess::run(&paths()),
        Some("write-profile") => profile_writer::run(&paths()),
        Some("versions") => versions::run(&paths()),
        Some("build-inputs") => build_inputs::run(&paths()),
        Some("build-plan") => build_plan::run(&paths()),
        Some("pso-compiler") => pso_compiler::run(&paths()),
        Some("pso-config") => pso_config::run(&paths()),
        Some("pso-digest") => pso_digest::run(&paths()),
        Some("pso-records") => pso_records::run(&paths()),
        Some("pso-targets") => pso_targets::run(&paths()),
        Some("pso-tools") => pso_tools::run(&paths()),
        Some("pso-build") => pso_build::run(&paths()),
        Some("pso-export") => pso_export::run(&paths()),
        Some("pso-libs") => pso_libs::run(&paths()),
        Some("pso-warm") => pso_warm::run(&paths()),
        Some("pso-worker") => pso_worker::run(&paths()),
        Some("driver-lib") => driver_split::run(&paths()),
        Some("driver-modules") => driver_modules::run(&paths()),
        Some("metal-jobs") => metal_jobs::run(&paths()),
        Some("build-reuse") => build_reuse::run(&paths()),
        Some("profile-programs") => profile_programs::run(&paths()),
        Some("build-scheduler") => build_scheduler::run(&paths()),
        Some("build-space") => build_space::run(&paths()),
        Some("module-unwind") => module_unwind::run(&paths()),
        Some("guest-registers") => guest_registers::run(&paths()),
        Some("guest-order") => guest_order::run(&paths()),
        Some("changed-runs") => changed_runs::run(&paths()),
        Some("rewrite-plan") => rewrite_plan::run(&paths()),
        Some("container-inventory") => container_inventory::run(&paths()),
        Some("image-reuse") => image_reuse::run(&paths()),
        Some("clear-storage") => clear_storage::run(&paths()),
        Some("prewarm") => prewarm::run(&paths()),
        Some("settings") => settings::run(&paths()),
        Some("dump-survey") => dump::run(&paths()),
        Some("dump-pack") => dump_pack::run(&paths()),
        Some("dump-image") => {
            let args = paths();
            let [own, out, rest @ ..] = args.as_slice() else {
                bail!("Expected RomFS source, destination and optional underlying RomFS");
            };
            ensure!(rest.len() <= 1, "Too many image arguments");
            let (entries, reused) = dump_image::pack(own, out, rest.first().map(PathBuf::as_path))?;
            println!("{}", serde_json::json!({"entries":entries,"reused":reused}));
            Ok(())
        }
        Some("dump-size") => {
            let args = paths();
            ensure!(
                (1..=2).contains(&args.len()),
                "Expected RomFS source and optional underlying RomFS"
            );
            let tree = dump_tree::scan(&args[0], args.get(1).map(PathBuf::as_path))?;
            println!("{}", tree.bytes);
            Ok(())
        }
        Some("dump-prune") => dump_prune::run(&paths()),
        Some("dump-stage") => dump_stage::run(&paths()),
        Some("dump-scan") => dump_index::run(&paths()),
        Some("host") => {
            let root = exe
                .ancestors()
                .nth(3)
                .context("Missing runtime directory")?;
            let args = env::args().skip(2).collect::<Vec<_>>();
            ensure!(args.len() == 2, "Expected profile ID and host destination");
            host::stage(root, &args[0], Path::new(&args[1]))
        }
        _ => Plan::read(env::args().skip(1), &exe)?.publish(),
    }
}
