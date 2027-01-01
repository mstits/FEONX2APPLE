//! Mac driver option parsing and console policy. Argument values are retained
//! verbatim. Only the interpreter resolves ~user and restores Python handles.
use anyhow::{Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::path::Path;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(super) enum Request {
    Parse {
        argv: Vec<String>,
        platform: String,
    },
    Grammar {
        platform: String,
    },
    Progress {
        want: String,
        terminal: bool,
    },
    Prompt {
        what: String,
        json: bool,
        keyboard: bool,
    },
    Input {
        line: String,
    },
    Folders {
        cli: Option<Vec<Option<String>>>,
        setting: Option<String>,
        env: Option<String>,
    },
    Folder {
        overlay: bool,
        path: String,
    },
    Work {
        names: Vec<String>,
    },
    Error {
        message: String,
    },
    Interrupt,
    Stop {
        number: u8,
        name: String,
    },
    Unexpected {
        json: bool,
        kind: String,
        message: String,
    },
}

#[derive(Clone, Copy)]
enum Kind {
    Text,
    Flag,
    Switch,
    Repeated,
    Seed,
    Program,
    Platform,
    Progress,
}

use Kind::*;

// The native parser and argparse diagnostics share one ordered option table.
// Only invalid inputs, help, and Python-specific integer spellings use the
// fallback. Keep its version-dependent line wrapping in the interpreter.
const PLATFORMS: &[&str] = &["mac-app", "mac"];
const PROGRESS: &[&str] = &["auto", "bar", "lines", "json", "off"];

struct OptionSpec {
    name: &'static str,
    kind: Kind,
    short: Option<&'static str>,
    metavar: Option<&'static str>,
    help: &'static str,
}

const OPTIONS: &[OptionSpec] = &[
    OptionSpec {
        name: "aoc-dir",
        kind: Text,
        short: None,
        metavar: Some("DIR"),
        help: "directory of DLC RomFS images named <index>.img (1 to 2000), for a NUP, dump folder without embedded DLC, or --from-seed",
    },
    OptionSpec {
        name: "allow-missing-aoc",
        kind: Flag,
        short: None,
        metavar: None,
        help: "allow --from-seed fast refresh to continue without DLC when seed expects DLC (has_aoc)",
    },
    OptionSpec {
        name: "title-id",
        kind: Text,
        short: None,
        metavar: None,
        help: "the game to pack when the folder holds several (a cartridge dump with two games): its title ID, 16 hex digits (default: the TITLE_ID setting)",
    },
    OptionSpec {
        name: "expect-title-id",
        kind: Text,
        short: None,
        metavar: None,
        help: "require the resolved program title ID to equal this 16-hex-digit ID before building (used by in-place app rebuilds)",
    },
    OptionSpec {
        name: "package",
        kind: Text,
        short: Some("-p"),
        metavar: None,
        help: "version to prepare, e.g. v0 (default is the newest)",
    },
    OptionSpec {
        name: "out",
        kind: Text,
        short: Some("-o"),
        metavar: None,
        help: "output .app path or directory (default is <game name>.app)",
    },
    OptionSpec {
        name: "app-name",
        kind: Text,
        short: None,
        metavar: None,
        help: "Mac app display name",
    },
    OptionSpec {
        name: "bundle-id",
        kind: Text,
        short: None,
        metavar: None,
        help: "Mac bundle ID (default is DM_BUNDLE_ID or org.nxnative.<title ID>)",
    },
    OptionSpec {
        name: "romfs-overlay",
        kind: Repeated,
        short: None,
        metavar: Some("DIR"),
        help: "mod folder(s) of game files (each a RomFS root, as DM_ROMFS_OVERLAY takes one) layered over the game's RomFS, in priority order: the first wins (repeatable or :-separated; packed into the Mac app, or set in the Mac run command); their shaders are built beside the game's",
    },
    OptionSpec {
        name: "exefs-patches",
        kind: Repeated,
        short: None,
        metavar: Some("DIR"),
        help: "folder(s) of Atmosphère/IPSwitch ExeFS code patches (*.ips, *.pchtxt) to bake into modules before rewriting, in priority order (repeatable or :-separated; default: EXEFS_PATCHES / DM_EXEFS_PATCHES)",
    },
    OptionSpec {
        name: "platform",
        kind: Platform,
        short: None,
        metavar: None,
        help: "mac-app builds a standalone app (default). mac prints the host run command.",
    },
    OptionSpec {
        name: "icon",
        kind: Text,
        short: None,
        metavar: None,
        help: "the app icon, a JPEG or PNG of any size (default: the ICON setting, else the game's icon from its control data; a dump or NUP may have none)",
    },
    OptionSpec {
        name: "fallback-icon",
        kind: Text,
        short: None,
        metavar: None,
        help: "the app icon only when --icon / ICON is not given and the game has none of its own (a dump or NUP without one), a JPEG or PNG of any size: a game with its own icon keeps it, so a front end can pass a stand-in without knowing what the game carries (default: the FALLBACK_ICON setting, else such an app's icon is blank)",
    },
    OptionSpec {
        name: "mac-sign",
        kind: Text,
        short: None,
        metavar: None,
        help: "--platform mac-app: the codesign identity for the app, e.g. \"Developer ID Application: <name> (<team>)\" (default: the MAC_SIGN setting, else ad-hoc)",
    },
    OptionSpec {
        name: "language",
        kind: Text,
        short: Some("-l"),
        metavar: None,
        help: "game language, a code or a name: ja, fr, de, es, it, nl, pt, ru, ko, zh-Hans, zh-Hant, en-GB, fr-CA, es-419, pt-BR, pl, th, Japanese, ... (default: the LANGUAGE setting, else English); it must be one the game supports, which the console lists",
    },
    OptionSpec {
        name: "romfs-from",
        kind: Repeated,
        short: None,
        metavar: Some("IMAGE"),
        help: "candidate unencrypted RomFS image for --from-seed refresh (repeatable)",
    },
    OptionSpec {
        name: "from-seed",
        kind: Seed,
        short: None,
        metavar: Some("SEED_DIR"),
        help: "fast refresh from a persistent build seed (uses --title-id in --seed-cache-dir, or pass a seed folder directly)",
    },
    OptionSpec {
        name: "seed-cache-dir",
        kind: Text,
        short: None,
        metavar: None,
        help: "folder holding persistent build seeds (default: app support build-seeds)",
    },
    OptionSpec {
        name: "cheat-dir",
        kind: Text,
        short: None,
        metavar: Some("DIR"),
        help: "destination for downloaded cheats",
    },
    OptionSpec {
        name: "fetch-cheats",
        kind: Switch,
        short: None,
        metavar: None,
        help: "fetch available cheats for this build ID (default is off)",
    },
    OptionSpec {
        name: "prefill-msl",
        kind: Repeated,
        short: None,
        metavar: Some("PATH"),
        help: "existing .app, .img with a DMMSLTR1 shader trailer, msl folder, or b-<chain>[.img] used for DMSH_PREFILL on shader chain changes (may be given more than once)",
    },
    OptionSpec {
        name: "keep-extracted",
        kind: Switch,
        short: None,
        metavar: None,
        help: "Mac builds always retain extracted files",
    },
    OptionSpec {
        name: "work-dir",
        kind: Text,
        short: None,
        metavar: None,
        help: "build folder for this game, including shader cache and temporary files",
    },
    OptionSpec {
        name: "build-root",
        kind: Text,
        short: None,
        metavar: Some("DIR"),
        help: "parent of per-game build folders. --work-dir takes precedence",
    },
    OptionSpec {
        name: "env-file",
        kind: Text,
        short: None,
        metavar: None,
        help: "environment switches for a diagnostic build (one KEY=VALUE per line)",
    },
    OptionSpec {
        name: "gpu",
        kind: Text,
        short: None,
        metavar: None,
        help: "pipeline archive targets, comma-separated (default is this Mac). Use none to skip",
    },
    OptionSpec {
        name: "prebake",
        kind: Switch,
        short: None,
        metavar: None,
        help: "--platform mac-app, NVN games: also make the pipelines of the prewarm list (pso_manifest.tsv) here on this Mac with the host's prebuild tool, and bundle them with the app after the pipeline archive, so its first start builds none (Ocarina of Time: about 6,400 bases, 450-475 s on an M5 Max at the first start); minutes to hours when its inputs changed and about 1.3 GB more app for such a list, made again only when its inputs change; needs the pipeline archive for this Mac's GPU; the other GPUs --gpu names get theirs from the host's pipelines scripts through metal-tt; --no-prebake: the app builds them on its first start (default: the PREBAKE setting, on)",
    },
    OptionSpec {
        name: "seen-shaders",
        kind: Switch,
        short: None,
        metavar: None,
        help: "--platform mac or mac-app: build only the shaders the profile's playtests used (its shader_seen.tsv) and those the last runs' logs reported missing, not the whole map: minutes instead of hours, but areas the list does not cover draw without the rest until this runs again (default: the SEEN_SHADERS setting, off)",
    },
    OptionSpec {
        name: "glslc-play",
        kind: Repeated,
        short: None,
        metavar: Some("DIR"),
        help: "NVN games: add outputs saved with DM_GLSLC_CAPTURE while playing this version of the game. May be repeated.",
    },
    OptionSpec {
        name: "nvn-runtime",
        kind: Flag,
        short: None,
        metavar: None,
        help: "With --platform mac, translate NVN1 vertex and pixel shaders missing from the shader map on first use.",
    },
    OptionSpec {
        name: "motion",
        kind: Switch,
        short: None,
        metavar: None,
        help: "use controller motion (default is on)",
    },
    OptionSpec {
        name: "survey-only",
        kind: Flag,
        short: None,
        metavar: None,
        help: "only survey an unregistered title",
    },
    OptionSpec {
        name: "program",
        kind: Program,
        short: None,
        metavar: None,
        help: "program index within a multi-program game",
    },
    OptionSpec {
        name: "allow-damaged",
        kind: Flag,
        short: None,
        metavar: None,
        help: "continue when a file signature differs from its extension",
    },
    OptionSpec {
        name: "allow-shader-regressions",
        kind: Flag,
        short: None,
        metavar: None,
        help: "shaders that translated in the game's previous build and fail with the current translation chain: pack the app without them instead of stopping",
    },
    OptionSpec {
        name: "allow-other-metal",
        kind: Flag,
        short: None,
        metavar: None,
        help: "an NVN game: build its shaders with this Mac's Metal compiler even when it is below the minimum (Xcode 27.0 / 32023.920; recommended/tested in dm/gfx/tools/dmsh_chain.lock: Xcode 27.2) instead of stopping; such shaders can render wrong pictures",
    },
    OptionSpec {
        name: "profile-out",
        kind: Text,
        short: None,
        metavar: None,
        help: "where the provisional profile goes (default: <build folder>/profile: <input folder>/<title ID>_build/profile, or under --work-dir)",
    },
    OptionSpec {
        name: "provisional",
        kind: Flag,
        short: None,
        metavar: None,
        help: "build from a provisional profile even when dm/games has one for the game (tests the guesses)",
    },
    OptionSpec {
        name: "no-heap-check",
        kind: Flag,
        short: None,
        metavar: None,
        help: "a provisional profile: skip the heap check and the address region check on the Mac (the alias / heap split stays a guess); a derived profile: skip the address region check",
    },
    OptionSpec {
        name: "progress",
        kind: Progress,
        short: None,
        metavar: None,
        help: "stage lines on the console: bar = one line per stage, redrawn in place; lines = a plain line every BEAT seconds; json = newline-delimited JSON events (no prompts); off = only each stage's start and end (default: the PROGRESS setting; auto = bar in a terminal or Spyder, lines when the output goes to a file or a pipe)",
    },
];

fn grammar(platform: &str) -> Value {
    let defaults = defaults(platform);
    let mut rows = Vec::with_capacity(OPTIONS.len() + 1);
    rows.push(json!([["nsp_dir"], {
        "nargs":"?",
        "help":"unencrypted NUP v1 file, extracted game folder or existing build"
    }]));
    for opt in OPTIONS {
        let mut names = Vec::with_capacity(2);
        if let Some(short) = opt.short {
            names.push(short.to_owned());
        }
        names.push(format!("--{}", opt.name));
        let mut args = json!({"help":opt.help});
        if let Some(metavar) = opt.metavar {
            args["metavar"] = Value::from(metavar);
        }
        let default = &defaults[&opt.name.replace('-', "_")];
        if !default.is_null() {
            args["default"] = default.clone();
        }
        match opt.kind {
            Text => (),
            Flag => args["action"] = Value::from("store_true"),
            Switch => args["action"] = Value::from("boolean"),
            Repeated => args["action"] = Value::from("append"),
            Seed => {
                args["nargs"] = Value::from("?");
                args["const"] = Value::from("auto");
            }
            Program => args["type"] = Value::from("int"),
            Platform => args["choices"] = json!(PLATFORMS),
            Progress => args["choices"] = json!(PROGRESS),
        }
        rows.push(json!([names, args]));
    }
    Value::Array(rows)
}

fn defaults(platform: &str) -> Map<String, Value> {
    let mut fields = Map::new();
    fields.insert("nsp_dir".into(), Value::Null);
    for &OptionSpec { name, kind, .. } in OPTIONS {
        let value = match (name, kind) {
            (_, Flag) | ("fetch-cheats", _) => Value::Bool(false),
            ("prefill-msl", _) => Value::Array(Vec::new()),
            (_, Platform) => Value::from(platform),
            _ => Value::Null,
        };
        fields.insert(name.replace('-', "_"), value);
    }
    fields
}

fn positional(s: &str) -> bool {
    let Some(tail) = s.strip_prefix('-') else {
        return true;
    };
    if tail.is_empty() {
        return true;
    }
    // Python 3.14 treats any word beginning with -DIGIT or -.DIGIT as
    // positional. Non-ASCII digits use its Unicode parser on demand.
    if tail
        .strip_prefix('.')
        .unwrap_or(tail)
        .starts_with(|c: char| c.is_ascii_digit())
    {
        return true;
    }
    // A word containing a space can be positional, but a short option
    // with attached text and a long option with '=' take priority.
    tail.contains(' ')
        && !tail.starts_with('h')
        && !tail.contains('=')
        && !OPTIONS
            .iter()
            .any(|o| o.short.is_some_and(|flag| s.starts_with(flag)))
}

fn option(token: &str) -> Option<(&str, Option<&str>)> {
    if let Some(name) = token.strip_prefix("--") {
        return Some(match name.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (name, None),
        });
    }
    let flag = token.get(..2)?;
    let name = OPTIONS.iter().find(|o| o.short == Some(flag))?.name;
    let rest = &token[2..];
    Some((
        name,
        (!rest.is_empty()).then(|| rest.strip_prefix('=').unwrap_or(rest)),
    ))
}

fn mode(value: &str) -> bool {
    PROGRESS.contains(&value)
}

// None asks the original argument declarations to render help or an error.
// This also preserves Python-specific integer forms and version differences
// in its treatment of unusual dash-prefixed words.
fn parse(argv: &[String], platform: &str) -> Option<Value> {
    let mut fields = defaults(platform);
    let mut args = argv.iter().map(String::as_str).peekable();
    let mut input = None;
    while let Some(token) = args.next() {
        if token == "--" {
            if input.is_some() {
                return None;
            }
            input = args.next();
            if args.next().is_some() {
                return None;
            }
            break;
        }
        if positional(token) {
            if input.replace(token).is_some() {
                return None;
            }
            continue;
        }
        let (name, attached) = option(token)?;
        let (enabled, &OptionSpec { name, kind, .. }) =
            match OPTIONS.iter().find(|o| o.name == name) {
                Some(spec) => (true, spec),
                None => {
                    let positive = name.strip_prefix("no-")?;
                    (
                        false,
                        OPTIONS
                            .iter()
                            .find(|o| o.name == positive && matches!(o.kind, Switch))?,
                    )
                }
            };
        let field = fields.get_mut(&name.replace('-', "_"))?;
        if matches!(kind, Flag | Switch) {
            if attached.is_some() {
                return None;
            }
            *field = Value::Bool(enabled);
            continue;
        }
        let value = attached
            .or_else(|| args.next_if(|v| positional(v)))
            .or_else(|| matches!(kind, Seed).then_some("auto"))?;
        *field = match kind {
            Platform if !PLATFORMS.contains(&value) => return None,
            Progress if !mode(value) => return None,
            // Preserve Python's configurable digit limit even for a string
            // of zeros which would fit in i64. Larger values use its parser.
            Program if value.len() > 640 => return None,
            Program => Value::from(value.parse::<i64>().ok()?),
            Repeated => {
                if field.is_null() {
                    *field = Value::Array(Vec::new());
                }
                field.as_array_mut()?.push(Value::from(value));
                continue;
            }
            _ => Value::from(value),
        };
    }
    fields.insert("nsp_dir".into(), Value::from(input));
    Some(Value::Object(fields))
}

fn folders(
    cli: Option<Vec<Option<String>>>,
    setting: Option<String>,
    env: Option<String>,
) -> Vec<String> {
    // A supplied list, even a list of empty entries, shadows the setting.
    let sources = cli
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| vec![setting.filter(|s| !s.is_empty()).or(env)]);
    let mut paths = Vec::new();
    for source in sources.into_iter().flatten() {
        paths.extend(
            source
                .split(':')
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        );
    }
    paths
}

fn workspace(name: &str) -> bool {
    name.strip_suffix("-work")
        .is_some_and(|id| id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

impl Request {
    pub(super) fn plan(self) -> Result<Value> {
        match self {
            Self::Grammar { platform } => Ok(grammar(&platform)),
            Self::Parse { argv, platform } => Ok(parse(&argv, &platform).unwrap_or(Value::Null)),
            Self::Progress { want, terminal } => {
                ensure!(
                    mode(&want),
                    "PROGRESS / --progress must be auto, bar, lines, json or off: {want}"
                );
                Ok(match want.as_str() {
                    "auto" if terminal => Value::from("bar"),
                    "auto" => Value::from("lines"),
                    _ => Value::from(want),
                })
            }
            Self::Prompt {
                what,
                json,
                keyboard,
            } => {
                if json {
                    bail!(
                        "{what} not given: JSON mode does not prompt; give it on the command line (-h for usage)"
                    );
                }
                ensure!(
                    keyboard,
                    "{what} not given and there is no keyboard input to ask for it: give it on the command line (-h for usage)"
                );
                Ok(Value::Null)
            }
            Self::Input { line } => {
                let input = line
                    .trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
                    .trim_matches('"')
                    .trim_matches('\'')
                    .replace("\\ ", " ");
                Ok(Value::from(input))
            }
            Self::Folders { cli, setting, env } => Ok(json!(folders(cli, setting, env))),
            Self::Folder { overlay, path } => {
                let label = if overlay {
                    "--romfs-overlay"
                } else {
                    "--exefs-patches / DM_EXEFS_PATCHES"
                };
                ensure!(
                    Path::new(&path).is_dir(),
                    "{label} folder does not exist: {path}"
                );
                Ok(Value::from(path))
            }
            Self::Work { names } => Ok(json!(
                names
                    .into_iter()
                    .filter(|name| workspace(name))
                    .collect::<Vec<_>>()
            )),
            Self::Error { message } => Ok(json!([1, format!("[RED] {message}")])),
            Self::Interrupt => Ok(json!([130, "[RED] interrupted"])),
            Self::Stop { number, name } => Ok(json!([
                128 + u16::from(number),
                format!("[RED] stopped ({name})")
            ])),
            Self::Unexpected {
                json,
                kind,
                message,
            } => Ok(json!([
                null,
                json.then(|| format!("[RED] {kind}: {message}"))
            ])),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grammar_defaults_match_parser_for_all_switches_and_platforms() {
        for platform in ["mac", "mac-app"] {
            let rows = grammar(platform);
            let rows = rows.as_array().unwrap();
            assert_eq!(rows.len(), OPTIONS.len() + 1);
            assert_eq!(rows[0][0], json!(["nsp_dir"]));
            let defaults = parse(&[], platform).unwrap();
            for (row, spec) in rows[1..].iter().zip(OPTIONS) {
                let field = spec.name.replace('-', "_");
                assert_eq!(row[1]["default"], defaults[&field]);
                let flags = row[0].as_array().unwrap();
                assert_eq!(flags.last().unwrap(), &format!("--{}", spec.name));
                assert!(!spec.help.is_empty());
                for flag in flags {
                    let token = flag.as_str().unwrap();
                    assert_eq!(option(token), Some((spec.name, None)));
                }
            }
        }
    }

    #[test]
    fn repeated_options_and_boolean_pairs() {
        for i in 0..256 {
            let argv = vec![
                "--no-prebake".into(),
                "--prebake".into(),
                "--no-motion".into(),
                "--no-heap-check".into(),
                format!("-pv{i}"),
                format!("-o=result {i}.app"),
                "--from-seed".into(),
                "--program".into(),
                format!("-{i}"),
                format!("--prefill-msl=--{i}"),
                "--prefill-msl".into(),
                "a b".into(),
                "--".into(),
                format!("--input-{i}"),
            ];
            let result = parse(&argv, "mac").unwrap();
            assert_eq!(result["program"], -i);
            assert_eq!(result["prefill_msl"], json!([format!("--{i}"), "a b"]));
            assert_eq!(result["nsp_dir"], format!("--input-{i}"));
            assert_eq!(result["platform"], "mac");
            assert_eq!(result["from_seed"], "auto");
            assert_eq!(result["package"], format!("v{i}"));
            assert_eq!(result["out"], format!("result {i}.app"));
            assert_eq!(result["motion"], false);
            assert_eq!(result["prebake"], true);
            assert_eq!(result["no_heap_check"], true);
        }
    }

    #[test]
    fn diagnostics_and_work_names() {
        for bad in [
            "--help",
            "--prog",
            "--platform=ios",
            "--title_id=1",
            "--motion=no",
            "--no-provisional",
            "--program=a",
            "--progress=quieter",
        ] {
            assert!(parse(&[bad.into()], "mac-app").is_none(), "{bad}");
        }
        assert!(workspace("abcdef0123456789-work"));
        for name in [
            "../abcdef0123456789-work",
            "abcdef012345678g-work",
            "abcdef0123456789-WORK",
            "abc-work",
        ] {
            assert!(!workspace(name));
        }
    }
}
