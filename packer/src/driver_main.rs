//! Mac preparation before the build pipeline. Return ordered work for the
//! live package and profile objects without transferring ownership of them.
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

#[derive(Deserialize, Clone, Copy, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Input {
    Nup,
    Folder,
    Existing,
}

#[derive(Deserialize)]
pub(super) struct Package {
    count: usize,
    name: String,
    application: u64,
    multi: bool,
    siblings: Vec<(u64, u64)>,
    apart: BTreeSet<u64>,
    programs: String,
    no_base: Option<String>,
}

impl Package {
    fn describe(mut self, app: u64, updates: usize, dlc: usize) -> Vec<String> {
        let label = if self.count == 1 {
            "a NUP".to_owned()
        } else {
            format!("{} NUPs", self.count)
        };
        let mut lines = vec![format!(
            "{label}: {}, {app:016X}, {updates} update(s), {dlc} DLC",
            self.name
        )];
        if !self.siblings.is_empty() {
            self.siblings.sort_unstable_by_key(|&(i, _)| i);
            let list = |apart: bool| {
                self.siblings
                    .iter()
                    .filter(|(i, _)| self.multi || self.apart.contains(i) == apart)
                    .map(|(i, pid)| format!("{i} ({pid:016X})"))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let index = app & 0xfff;
            let application = self.application;
            if self.multi {
                lines.push(format!("program {index} of multi-program application {application:016X}; sibling program(s) {}", list(false)));
            } else {
                let mut line = format!("program {index} of application {application:016X}");
                if self.apart.len() < self.siblings.len() {
                    line.push_str(&format!(
                        "; the RomFS of its program(s) {} go beside its own ({}/)",
                        list(false),
                        self.programs
                    ));
                }
                if !self.apart.is_empty() {
                    line.push_str(&format!("; its program(s) {} go into the app as programs of their own, with their own RomFS", list(true)));
                }
                line.push_str(", --program picks another");
                lines.push(line);
            }
        }
        lines.extend(self.no_base);
        lines
    }
}

// A merged image has already been measured by its package reader. Plain
// dump folders still need a tree walk. Ignore unavailable entries and count
// links themselves, matching the driver's no-follow space accounting.
#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum Image {
    Measured(u64),
    Folder(PathBuf),
}

pub(crate) fn tree_size(root: PathBuf) -> Result<(u64, u64)> {
    let mut count = 0_u64;
    let mut total = 0_u64;
    let mut pending = vec![root];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                pending.push(entry.path());
            } else {
                count += 1;
                let Ok(meta) = entry.metadata() else { continue };
                total = total
                    .checked_add(meta.len())
                    .context("Folder size overflow")?;
            }
        }
    }
    Ok((count, total))
}

fn measure(images: Vec<(String, Image)>, siblings: Vec<PathBuf>) -> Result<Value> {
    // Each version includes the same set of sibling images. Walk those
    // trees only once, regardless of the number of versions in a profile.
    let shared = siblings.into_iter().try_fold(0_u64, |sum, dir| {
        sum.checked_add(tree_size(dir)?.1)
            .context("Sibling image size overflow")
    })?;
    let mut totals = json!({});
    for (v, image) in images {
        let bytes = match image {
            Image::Measured(size) => size,
            Image::Folder(path) => tree_size(path)?.1,
        };
        totals[v] = json!(bytes.checked_add(shared).context("Image size overflow")?);
    }
    Ok(totals)
}

fn dlc_images(folder: &Path) -> Result<Vec<PathBuf>> {
    let mut files = vec![];
    for entry in fs::read_dir(folder).with_context(|| format!("Reading {}", folder.display()))? {
        let entry = entry?;
        if entry.file_name().as_encoded_bytes().starts_with(b"._") {
            continue;
        }
        let path = entry.path();
        if path.is_dir()
            || path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("img"))
        {
            ensure!(path.to_str().is_some(), "Invalid DLC file name");
            files.push(path);
        }
    }
    files.sort_unstable();
    Ok(files)
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(super) enum Request {
    Tree {
        root: PathBuf,
    },
    Progress {
        parts: Vec<PathBuf>,
    },
    Program {
        index: String,
        explicit: bool,
    },
    Host {
        platform: String,
        silicon: bool,
    },
    Input {
        folder: String,
        nup: bool,
        dump: bool,
        existing: bool,
        external: bool,
        work: Option<String>,
    },
    Scan {
        source: Input,
        selected: bool,
        available: bool,
    },
    Overview {
        app: u64,
        updates: usize,
        dlc: usize,
        package: Option<Package>,
        source: Input,
    },
    Lookup {
        forced: bool,
        registered: bool,
        root: Option<String>,
        requested: String,
    },
    Survey {
        app: u64,
        only: bool,
        cached: bool,
        forced: bool,
        home: String,
        folder: String,
        source: Input,
    },
    Workspace {
        work: String,
        output: Option<String>,
        pack: bool,
        repo: String,
        parent: Option<String>,
    },
    Schedule {
        source: Input,
        siblings: Vec<PathBuf>,
        images: Vec<(String, Image)>,
    },
    Sources {
        id: String,
        graphics: String,
        gl: bool,
        vk: bool,
    },
    Dlc {
        folder: PathBuf,
    },
    Finish {
        upgrade: bool,
        provisional: bool,
        keep_base: bool,
        child: bool,
        source: Input,
    },
}

impl Request {
    pub(super) fn plan(self) -> Result<Value> {
        Ok(match self {
            // Keep arbitrary-size Python program indices until scan_nup or
            // scan_dump validates the index against an actual inventory.
            Self::Program { index, explicit } => {
                ensure!(
                    !index.is_empty() && index.bytes().all(|b| b.is_ascii_digit()),
                    "--program / PROGRAM_INDEX must be a non-negative integer: {index}"
                );
                json!(explicit || index != "0")
            }
            Self::Host { platform, silicon } => {
                ensure!(
                    silicon,
                    "--platform {platform} runs the game in the Mac host, which runs the game's own arm64 code natively: it needs a Mac with Apple silicon, and this Mac has an Intel processor"
                );
                Value::Null
            }
            Self::Input {
                folder,
                nup,
                dump,
                existing,
                external,
                work,
            } => {
                ensure!(
                    !external || dump,
                    "--aoc-dir requires a NUP without embedded DLC, or a dump folder without DLC of its own"
                );
                if nup {
                    json!("nup")
                } else if dump {
                    json!("folder")
                } else if existing {
                    if let Some(work) = work {
                        ensure!(
                            folder == work,
                            "{folder} is already the work folder; --work-dir must be omitted or name the same folder, not {work}"
                        );
                    }
                    json!("existing")
                } else {
                    bail!(
                        "Choose an unencrypted NUP v1 file, an extracted game folder or an existing build"
                    )
                }
            }
            Self::Scan {
                source,
                selected,
                available,
            } => {
                if selected
                    && (source == Input::Existing || (source == Input::Folder && !available))
                {
                    let name = if source == Input::Existing {
                        "an existing build folder"
                    } else {
                        "a dump folder"
                    };
                    bail!(
                        "--program / PROGRAM_INDEX picks a program from a multi-program application's NSPs or NUP; {name} is read as one program's files"
                    )
                }
                json!(match source {
                    Input::Nup => "nup",
                    Input::Folder => "dump",
                    Input::Existing => "existing_build",
                })
            }
            Self::Overview {
                app,
                updates,
                dlc,
                package,
                source,
            } => match (source, package) {
                (Input::Nup, Some(package)) => json!(package.describe(app, updates, dlc)),
                (Input::Folder, None) => json!([format!(
                    "a dump folder: {app:016X}, {updates} update(s), {dlc} DLC"
                )]),
                (Input::Existing, None) => json!([format!(
                    "an existing build folder: {app:016X}, {updates} extracted version(s)"
                )]),
                _ => bail!("Incomplete input overview"),
            },
            Self::Lookup {
                forced,
                registered,
                root,
                requested,
            } => {
                let mut options = json!({});
                if let Some(home) = root {
                    options["home"] = json!(home);
                }
                let alias_options = (!forced && !registered).then(|| options.clone());
                if !requested.is_empty() {
                    options["requested"] = json!(requested);
                }
                json!([alias_options, options])
            }
            Self::Survey {
                app,
                only,
                cached,
                forced,
                home,
                folder,
                source,
            } => {
                // Survey-only runs always survey, even with a cached profile.
                // In particular, they must not prune or rewrite the cache.
                let reuse = (cached && !only).then(|| format!("no game profile for {app:016X}: reusing the provisional profile from the last run (delete it to survey again)"));
                let dir = Path::new(&folder);
                let home = if source == Input::Existing {
                    dir.parent().unwrap_or(dir)
                } else {
                    Path::new(&home)
                };
                let report = home.join(format!("{app:016X}_survey/survey.md"));
                json!({"clear":!only, "reuse":reuse, "report":(!only).then_some(report), "shadow":!only && forced})
            }
            Self::Workspace {
                work,
                output,
                pack,
                repo,
                parent,
            } => {
                if let Some(output) = output {
                    ensure!(
                        !pack
                            || Path::new(&output)
                                .extension()
                                .is_some_and(|ext| ext == "app"),
                        "Expected an .app path, got {output}"
                    );
                }
                let work = Path::new(&work);
                let mount = parent.map(|p| format!("0\tDM_ROMFS={p}\n"));
                json!([
                    [
                        Path::new(&repo).join("dm/gfx/tools/dmsh_xlate_bin/dmsh_xlate"),
                        work.join("tmp"),
                        work.join("logs"),
                        work.join("extract")
                    ],
                    mount
                ])
            }
            Self::Tree { root } => json!(tree_size(root)?),
            Self::Progress { parts } => {
                // Count only completed predecessors of the current .part
                // image. Later siblings can be left over from an old build.
                let Some((i, active)) = parts
                    .iter()
                    .enumerate()
                    .find_map(|(i, p)| p.metadata().ok().map(|m| (i, m.len())))
                else {
                    return Ok(Value::Null);
                };
                let done = parts[..i].iter().try_fold(active, |n, p| {
                    n.checked_add(p.with_extension("").metadata()?.len())
                        .context("Image size overflow")
                })?;
                json!({"done":done})
            }
            Self::Schedule {
                source,
                siblings,
                images,
            } => {
                let (reader, sizes) = match source {
                    Input::Nup => ("nup", measure(images, vec![])?),
                    Input::Folder => ("dump", measure(images, siblings)?),
                    Input::Existing => ("reuse", json!({})),
                };
                json!([reader, sizes])
            }
            Self::Sources {
                id,
                graphics,
                gl,
                vk,
            } => {
                ensure!(
                    matches!(graphics.as_str(), "" | "gl" | "nvn" | "vulkan"),
                    "{id}: graphics must be vulkan, nvn or gl: {graphics}"
                );
                json!(gl && !vk)
            }
            Self::Dlc { folder } => json!(dlc_images(&folder)?),
            Self::Finish {
                upgrade,
                provisional,
                keep_base,
                child,
                source,
            } => {
                json!({"game": !upgrade, "split": keep_base,
                       "reconcile":provisional && upgrade, "edition":!child,
                       "dump":source == Input::Folder})
            }
        })
    }
}
