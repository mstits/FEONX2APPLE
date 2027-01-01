//! Mac host, launch command and app bundle plans for the existing build
//! bridge. Keep the user's process environment out of the request. Only
//! switches from the explicitly selected environment file cross the bridge.
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fmt::Write,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
pub(super) struct Request(Action);

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Action {
    Environment {
        file: Option<PathBuf>,
        work: Option<PathBuf>,
    },
    Host {
        python: String,
        repo: PathBuf,
        work: PathBuf,
        logs: PathBuf,
        source: Option<PathBuf>,
    },
    RunPaths {
        work: PathBuf,
        game: PathBuf,
        partial: bool,
        jit: bool,
    },
    Launch(Box<Launch>),
    Library {
        gfx: String,
        msl: PathBuf,
        chain: Option<String>,
    },
    Settings(Box<Settings>),
    Bundle(Box<Bundle>),
}

// Insertion order is visible in the command, programs.tsv and build_env.txt.
// Reassigning a switch must retain its position and replace its value type.
#[derive(Default)]
struct Switches(Vec<(String, Value, bool)>);

impl Switches {
    fn insert(&mut self, key: &str, value: Value, path: bool) {
        if let Some(row) = self.0.iter_mut().find(|row| row.0 == key) {
            row.1 = value;
            row.2 = path;
        } else {
            self.0.push((key.to_owned(), value, path));
        }
    }

    fn path(&mut self, key: &str, value: &Path) {
        self.insert(key, json!(value), true);
    }

    fn read(&mut self, text: &str) {
        // Python splitlines, including Unicode line and paragraph separators.
        for line in text.split([
            '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
        ]) {
            let strip = |c: char| c.is_whitespace() || c == '\x1f';
            if let Some((key, value)) = line.trim_matches(strip).split_once('=') {
                let key = key.trim_matches(strip);
                if !key.is_empty() && !key.starts_with('#') {
                    self.insert(key, json!(value), false);
                }
            }
        }
    }

    fn environment(text: &str, work: Option<&Path>) -> Result<Value> {
        let mut vars = Self::default();
        vars.read(text);
        if let Some(work) = work {
            vars.insert("DM_MOTION", json!("0"), false);
            let mut contents = String::new();
            for (key, value, _) in vars.0 {
                writeln!(contents, "{key}={}", value.as_str().unwrap()).unwrap();
            }
            let path = work.join("build_env.txt");
            crate::driver_hostplan::at(&path, std::fs::write(&path, contents))?;
            return Ok(json!(path));
        }
        Ok(json!(
            vars.0
                .into_iter()
                .map(|(k, v, _)| (k, v))
                .collect::<Vec<_>>()
        ))
    }
}

// Match shlex.quote. This command is printed for the user, never executed.
fn quoted(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&c))
    {
        return s.into();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

fn romfs(game: &Path, supplied: Option<&Path>) -> PathBuf {
    if let Some(path) = supplied {
        return path.to_owned();
    }
    let image = game.join("RomFS.img");
    if image.is_file() {
        image
    } else {
        game.join("RomFS")
    }
}

#[derive(Deserialize)]
struct Launch {
    work: PathBuf,
    game: PathBuf,
    patched: String,
    host: String,
    font: PathBuf,
    msl: PathBuf,
    aoc: Option<PathBuf>,
    lang: String,
    shader_map: Option<PathBuf>,
    obsolete: PathBuf,
    runtime: Option<(String, PathBuf)>,
    partial: bool,
    play: Option<PathBuf>,
    selected: Option<u32>,
    program: Option<u32>,
    text: String,
    overlay: String,
    prebuild: Option<(Option<PathBuf>, BTreeMap<String, String>)>,
    romfs: Option<PathBuf>,
    logs: PathBuf,
}

impl Launch {
    fn plan(&self) -> Value {
        let cwd = self.work.join("run");
        let mut vars = Switches::default();
        vars.path("DM_ROOT", &self.work);
        vars.path("DM_ROMFS", &romfs(&self.game, self.romfs.as_deref()));
        vars.path("DM_SAVE", &cwd.join("save"));
        vars.path("DM_TEMP", &cwd.join("temp"));
        vars.path("DM_MSL_DIR", &self.msl);
        vars.path("DM_FONT_DIR", &self.font);
        vars.path("DM_OBSOLETE", &self.work.join(&self.obsolete));
        if let Some(path) = &self.aoc {
            vars.path("DM_AOC_DIR", path);
        }
        if let Some(path) = &self.shader_map {
            vars.path("DM_NVN_SHMAP", path);
        }
        if let Some((python, compiler)) = &self.runtime {
            vars.insert("DM_NVN_RUNTIME_PYTHON", json!(python), false);
            vars.path("DM_NVN_RUNTIME_COMPILER", compiler);
        }
        if self.partial {
            vars.path("DM_PSO_ARCHIVE", &cwd.join("pso_archive_partial"));
        }
        if let Some(path) = &self.play {
            vars.path("DM_JIT_CAPTURE", path);
        }
        if let Some(program) = self.program.or(self.selected).filter(|&id| id != 0) {
            vars.insert("DM_PROGRAM", json!(program), false);
        }
        vars.insert("DM_LANG", json!(self.lang), false);
        vars.insert("DM_WINDOW", json!(1), false);
        vars.insert("DM_AUDIO", json!(1), false);
        vars.read(&self.text);
        if !self.overlay.is_empty() {
            let old = vars
                .0
                .iter()
                .find(|row| row.0 == "DM_ROMFS_OVERLAY")
                .and_then(|row| row.1.as_str())
                .unwrap_or("")
                .trim_matches(':');
            let merged = if old.is_empty() {
                self.overlay.clone()
            } else {
                format!("{old}:{}", self.overlay)
            };
            vars.insert("DM_ROMFS_OVERLAY", json!(merged), false);
        }
        // The prebuild sees the player's switches before the partial run
        // overrides the missing-shaders log. The prebuild flags win only
        // for this invocation. Never copy the parent process environment.
        let prebuild = self.prebuild.as_ref().map(|(split, flags)| {
            if let Some(path) = split {
                vars.path("DM_PSO_PAIRS", path);
            }
            let mut values: BTreeMap<_, _> = vars
                .0
                .iter()
                .map(|(key, value, _)| {
                    (
                        key,
                        value
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| value.to_string()),
                    )
                })
                .collect();
            values.extend(flags.iter().map(|(key, value)| (key, value.clone())));
            json!(values)
        });
        if self.partial {
            vars.path("DM_NVN_MISSING_KEYS", &cwd.join("shader_missing.txt"));
        }
        let mut command = format!("cd {} &&", quoted(&cwd.to_string_lossy()));
        for (key, value, _) in &vars.0 {
            let arg = value
                .as_str()
                .map(quoted)
                .unwrap_or_else(|| value.to_string());
            write!(command, " {key}={arg}").unwrap();
        }
        write!(command, " {} {}", quoted(&self.host), quoted(&self.patched)).unwrap();
        if self.partial {
            write!(
                command,
                " 2>&1 | tee {}",
                quoted(&cwd.join("host.log").to_string_lossy())
            )
            .unwrap();
        }
        json!({"command":command, "env":vars.0, "prebuild":prebuild,
               "cwd":cwd, "log":self.logs.join("pso_prebuild.log")})
    }
}

#[derive(Deserialize)]
struct Settings {
    work: PathBuf,
    repo: PathBuf,
    game: PathBuf,
    host: PathBuf,
    patched: PathBuf,
    logs: PathBuf,
    profile: PathBuf,
    control: Option<PathBuf>,
    gfx: String,
    lang: String,
    programs: Vec<(String, String)>,
    pairs: Option<PathBuf>,
    prebake: bool,
}

impl Settings {
    fn plan(&self) -> Value {
        let settings = self.work.join("app/launcher.json");
        let gfx = if self.gfx == "none" && self.programs.iter().any(|(gfx, _)| gfx == "nvn") {
            "nvn"
        } else {
            &self.gfx
        };
        let control = self
            .control
            .clone()
            .unwrap_or_else(|| self.game.join("control.nacp"));
        let mut command = vec![
            self.repo.join("dm/mac/feo-pack"),
            PathBuf::from("settings"),
            self.repo.join("dm/games/settings.tsv"),
            self.profile.join("game.tsv"),
            self.host.with_file_name("game_profile.tsv"),
            self.patched.clone(),
            control.clone(),
            settings.clone(),
        ];
        command.extend(self.programs.iter().map(|(_, p)| PathBuf::from(p)));
        json!({"command":command, "settings":settings, "control":control, "log":self.logs.join("mac_settings.log"),
               "env":{"GFXAPI":gfx, "SETTINGS_PLATFORM":"mac", "DM_LANG":self.lang},
               "archive":self.pairs.as_ref().is_some_and(|p| p.is_file()), "warm":self.prebake})
    }
}

#[derive(Deserialize)]
struct Program {
    patched: String,
    romfs: String,
    msl: String,
    tables: String,
    html: String,
}

#[derive(Deserialize)]
struct Bundle {
    repo: PathBuf,
    out: PathBuf,
    app: u64,
    work: PathBuf,
    game: PathBuf,
    patched: String,
    host: String,
    font: String,
    lib: String,
    aoc: Option<String>,
    lang: String,
    tables: PathBuf,
    name: String,
    version: Option<String>,
    bundle_id: String,
    icon: Option<String>,
    sign: Option<String>,
    logs: PathBuf,
    env_file: Option<String>,
    programs: Vec<(u32, Program)>,
    control: PathBuf,
    settings: String,
    romfs: Option<PathBuf>,
    overlay: String,
    package: Option<String>,
    romfs_dir: Option<PathBuf>,
    category: Option<String>,
    marker: Option<String>,
    pso: Option<String>,
    supplemental: Option<PathBuf>,
}

impl Bundle {
    fn plan(&self) -> Result<Value> {
        let mut args = vec![self.repo.join("dm/mac/feo-pack"), self.out.clone()];
        let mut option = |key: &str, arg: &Path| {
            args.push(key.into());
            args.push(arg.to_owned());
        };
        let root = self.romfs_dir.as_deref().unwrap_or(&self.game);
        let file = self
            .out
            .file_name()
            .context("Missing app name")?
            .to_string_lossy();
        let sign = self
            .sign
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("-");
        option("--host", self.host.as_ref());
        option("--patched", self.patched.as_ref());
        option("--romfs", &romfs(root, self.romfs.as_deref()));
        option("--msl", self.lib.as_ref());
        option(
            "--tables",
            self.tables
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        );
        option("--font", self.font.as_ref());
        option("--title-id", format!("{:016X}", self.app).as_ref());
        option("--name", self.name.as_ref());
        option("--bundle-id", self.bundle_id.as_ref());
        option("--lang", self.lang.as_ref());
        option("--sign", sign.as_ref());
        option("--key", &self.work.join("app").join(format!("{file}.key")));
        for (key, value) in [
            ("--version", &self.version),
            ("--package-version", &self.package),
            ("--category", &self.category),
            ("--marker", &self.marker),
            ("--aoc", &self.aoc),
            ("--icon", &self.icon),
            ("--pso", &self.pso),
        ] {
            if let Some(arg) = value.as_deref().filter(|v| !v.is_empty()) {
                option(key, arg.as_ref());
            }
        }
        if self.supplemental.as_ref().is_some_and(|p| !p.is_file()) {
            let split = self.work.join("shader/pso_pairs.tsv");
            if split.is_file() {
                option("--pso-pairs", &split);
            }
        }
        if let Some(path) = &self.env_file {
            option("--env-file", path.as_ref());
        }
        option("--settings", self.settings.as_ref());
        let fallback = self.game.join("control.nacp");
        if let Some(path) = [&self.control, &fallback].into_iter().find(|p| p.is_file()) {
            option("--control-nacp", path);
        }
        option("--control", &self.control);
        for overlay in self.overlay.split(':').filter(|s| !s.is_empty()) {
            option("--romfs-overlay", overlay.as_ref());
        }
        for (index, p) in &self.programs {
            let row = format!(
                "{index}\t{}\t{}\t{}\t{}\t{}",
                p.patched, p.romfs, p.msl, p.tables, p.html
            );
            option("--program", row.as_ref());
        }
        if let Some(path) = [&self.game, root]
            .into_iter()
            .map(|d| d.join("html"))
            .find(|p| p.is_dir())
        {
            option("--html", &path);
        }
        Ok(
            json!({"command":args, "log":self.logs.join("mac_app.log"), "check":self.out.join("Contents/MacOS/dmhost")}),
        )
    }
}

impl Request {
    pub(super) fn plan(&self) -> Result<Value> {
        Ok(match &self.0 {
            Action::Environment { file, work } => {
                let text = file
                    .as_deref()
                    .map(crate::driver_hostplan::env_text)
                    .transpose()?
                    .unwrap_or_default();
                crate::driver_hostplan::file_result(Switches::environment(&text, work.as_deref()))?
            }
            Action::Host {
                python,
                repo,
                work,
                logs,
                source,
            } => {
                let source = source.as_deref().unwrap_or(Path::new(
                    "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
                ));
                let font = work.join("font");
                let tool = repo.join("dm/tools/make_shared_fonts.py");
                json!({"host":work.join("tools/dmhost"), "font":font,
                    "files":[tool,repo.join("dm/tools/make_ext_font.py")], "source":source,
                    "command":[python,tool,font,source], "log":logs.join("make_shared_fonts.log")})
            }
            Action::RunPaths {
                work,
                game,
                partial,
                jit,
            } => crate::driver_hostplan::file_result(crate::driver_hostplan::run_paths(
                work, game, *partial, *jit,
            ))?,
            Action::Launch(run) => run.plan(),
            Action::Library { gfx, msl, chain } => match gfx.as_str() {
                "none" => json!(""),
                "nvn" => json!(msl.join(format!("b-{}", chain.as_deref().unwrap_or("None")))),
                "vulkan" => json!(msl.join("vk")),
                "gl" => json!(msl.join("gl")),
                _ => bail!("Unknown Mac graphics API {gfx}"),
            },
            Action::Settings(settings) => settings.plan(),
            Action::Bundle(bundle) => return bundle.plan(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environment_order_and_motion() -> Result<()> {
        let text = "\x1f # ignored=x\rB=1\nA =  x=y  \u{85}=empty\u{2028}B=b\x1cC=\x1eDM_MOTION=1\nD=4\x1f";
        assert_eq!(
            Switches::environment(text, None)?,
            json!([
                ["B", "b"],
                ["A", "  x=y"],
                ["C", ""],
                ["DM_MOTION", "1"],
                ["D", "4"]
            ])
        );
        let root = tempfile::tempdir()?;
        let path = root.path().join("build_env.txt");
        assert_eq!(Switches::environment(text, Some(root.path()))?, json!(path));
        assert_eq!(
            std::fs::read_to_string(path)?,
            "B=b\nA=  x=y\nC=\nDM_MOTION=0\nD=4\n"
        );
        Ok(())
    }

    #[test]
    fn launch_isolated_from_prebuild() -> Result<()> {
        for mask in 0u32..256 {
            let partial = mask & 1 != 0;
            let program = (mask & 2 != 0).then_some(if mask & 4 != 0 { 3 } else { 0 });
            let selected = (mask & 8 != 0).then_some(7);
            let split = (mask & 16 != 0).then_some("split");
            let play = (mask & 32 != 0).then_some("play");
            let overlay = if mask & 64 != 0 { "second" } else { "" };
            let request: Request = serde_json::from_value(json!({
                "op":"launch", "work":"dir", "game":"game", "romfs":"image", "font":"font",
                "host":"we're here", "patched":"ü", "lang":"en", "msl":"lib", "obsolete":"old",
                "partial":partial, "selected":selected, "program":program, "play":play,
                "overlay":overlay, "logs":"logs", "prebuild":[split, {"DM_PSO_PREBUILD":"tool"}],
                "text":if mask & 128 == 0 {""} else {"DM_ROMFS_OVERLAY=::first::\nDM_PSO_PREBUILD=user\nDM_NVN_MISSING_KEYS=manual"}
            }))?;
            let plan = request.plan()?;
            let cmd = plan["command"].as_str().unwrap();
            assert!(cmd.contains(r#" 'we'"'"'re here' 'ü'"#));
            assert_eq!(cmd.ends_with(" 2>&1 | tee dir/run/host.log"), partial);
            assert_eq!(cmd.contains("DM_PSO_PAIRS=split"), split.is_some());
            assert_eq!(cmd.contains("DM_JIT_CAPTURE=play"), play.is_some());
            assert_eq!(
                cmd.contains("DM_PROGRAM="),
                program.or(selected).is_some_and(|id| id != 0)
            );
            assert_eq!(
                cmd.contains("DM_ROMFS_OVERLAY=first:second"),
                mask & 192 == 192
            );
            assert!(!cmd.contains("DM_PSO_PREBUILD=tool"));
            assert_eq!(plan["prebuild"]["DM_PSO_PREBUILD"], "tool");
            assert_eq!(
                plan["prebuild"]["DM_NVN_MISSING_KEYS"],
                json!((mask & 128 != 0).then_some("manual"))
            );
        }
        Ok(())
    }
}
