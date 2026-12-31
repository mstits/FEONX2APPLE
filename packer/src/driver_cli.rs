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

const OPTIONS: &[(&str, Kind)] = &[
    ("aoc-dir", Text),
    ("allow-missing-aoc", Flag),
    ("title-id", Text),
    ("expect-title-id", Text),
    ("package", Text),
    ("out", Text),
    ("app-name", Text),
    ("bundle-id", Text),
    ("romfs-overlay", Repeated),
    ("exefs-patches", Repeated),
    ("platform", Platform),
    ("icon", Text),
    ("fallback-icon", Text),
    ("mac-sign", Text),
    ("language", Text),
    ("romfs-from", Repeated),
    ("from-seed", Seed),
    ("seed-cache-dir", Text),
    ("cheat-dir", Text),
    ("fetch-cheats", Switch),
    ("prefill-msl", Repeated),
    ("keep-extracted", Switch),
    ("work-dir", Text),
    ("build-root", Text),
    ("env-file", Text),
    ("gpu", Text),
    ("prebake", Switch),
    ("seen-shaders", Switch),
    ("glslc-play", Repeated),
    ("nvn-runtime", Flag),
    ("motion", Switch),
    ("survey-only", Flag),
    ("program", Program),
    ("allow-damaged", Flag),
    ("allow-shader-regressions", Flag),
    ("allow-other-metal", Flag),
    ("profile-out", Text),
    ("provisional", Flag),
    ("no-heap-check", Flag),
    ("progress", Progress),
];

fn defaults(platform: &str) -> Map<String, Value> {
    let mut fields = Map::new();
    fields.insert("nsp_dir".into(), Value::Null);
    for &(name, kind) in OPTIONS {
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
    tail.contains(' ') && !tail.starts_with(['o', 'p', 'l', 'h']) && !tail.contains('=')
}

fn option(token: &str) -> Option<(&str, Option<&str>)> {
    if let Some(name) = token.strip_prefix("--") {
        return Some(match name.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (name, None),
        });
    }
    let name = match token.as_bytes().get(1)? {
        b'o' => "out",
        b'l' => "language",
        b'p' => "package",
        _ => return None,
    };
    let rest = &token[2..];
    Some((
        name,
        (!rest.is_empty()).then(|| rest.strip_prefix('=').unwrap_or(rest)),
    ))
}

fn mode(value: &str) -> bool {
    matches!(value, "auto" | "bar" | "lines" | "json" | "off")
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
        let (enabled, &(name, kind)) = match OPTIONS.iter().find(|(key, _)| *key == name) {
            Some(spec) => (true, spec),
            None => {
                let positive = name.strip_prefix("no-")?;
                (
                    false,
                    OPTIONS
                        .iter()
                        .find(|(key, k)| *key == positive && matches!(k, Switch))?,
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
            Platform if !matches!(value, "mac" | "mac-app") => return None,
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
