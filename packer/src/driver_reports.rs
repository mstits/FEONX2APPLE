//! Ordered front-end events, profile diagnostics and provisional marker repair.
//! The driver owns the live profile object and atomically publishes changed text.
use crate::{image_index::Image, regular::regular};
use anyhow::{Result, ensure};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fmt::Write,
    fs,
    path::{Path, PathBuf},
    sync::LazyLock,
};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Request {
    Game {
        app: u64,
        name: Option<String>,
        version: String,
        bundle_id: String,
        out: Option<String>,
        icon: Option<String>,
        build: Option<String>,
    },
    Fixes {
        reports: Vec<Coverage>,
        dir: PathBuf,
    },
    Status {
        artifact: String,
        derived: Option<Box<Derived>>,
        provisional: Option<(String, PathBuf)>,
    },
    Marker {
        marker: Option<String>,
        rom: PathBuf,
    },
    Rewrite {
        marker: String,
        replacement: String,
        text: String,
    },
}

// The ordered rows are from build_reuse's coverage and profile commands.
#[derive(Deserialize)]
pub(crate) struct Coverage {
    name: String,
    registered: String,
    sdk_applied: Vec<String>,
    sdk_absent: Vec<String>,
    applied: Vec<String>,
    missing: Vec<(String, String)>,
    uncovered: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Registered,
    Alias,
    Retagged,
    Unknown,
}

#[derive(Deserialize)]
pub(crate) struct Derived {
    id: String,
    dir: PathBuf,
    title: u64,
    same_title: bool,
    version: String,
    display: String,
    reason: String,
    reuse: (Kind, Vec<String>, String, Vec<String>, Vec<Coverage>),
}

// Match str.__repr__ for file and patch names. A bare apostrophe changes
// the delimiter, and controls other than LF, CR, TAB get numeric escapes.
fn quoted(s: &str) -> String {
    static ESCAPED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{C}\p{Z}]").unwrap());
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ if c == quote || c == '\\' => {
                out.push('\\');
                out.push(c);
            }
            ' '..='~' => out.push(c),
            _ if ESCAPED.is_match(c.encode_utf8(&mut [0; 4])) => {
                let n = c as u32;
                match n {
                    0..=255 => write!(out, "\\x{n:02x}"),
                    256..=65535 => write!(out, "\\u{n:04x}"),
                    _ => write!(out, "\\U{n:08x}"),
                }
                .unwrap();
            }
            _ => out.push(c),
        }
    }
    out.push(quote);
    out
}

fn fixes(lines: &mut Vec<String>, reports: &[Coverage], dir: &Path) {
    let names = |items: &[String]| {
        items
            .iter()
            .map(|s| quoted(s))
            .collect::<Vec<_>>()
            .join(", ")
    };
    for row in reports {
        let m = &row.name;
        let lost = &row.registered;
        if !row.sdk_applied.is_empty() || !row.sdk_absent.is_empty() {
            let mut line = format!("{m}: SDK-wide patches");
            if !row.sdk_applied.is_empty() {
                line.push_str(" applied: ");
                line.push_str(&names(&row.sdk_applied));
                if !row.sdk_absent.is_empty() {
                    line.push_str("; ");
                }
            }
            if !row.sdk_absent.is_empty() {
                line.push_str(" with no reviewed implementation in this build, so not applied: ");
                line.push_str(&names(&row.sdk_absent));
            }
            lines.push(line);
        }
        if row.uncovered {
            lines.push(format!("[RED] {m}: no function patch carries the registered builds' fixes to this build ({lost}), and the game may stop where they were needed; see {}", dir.join("README.md").display()));
        }
        if !row.missing.is_empty() {
            let detail = row
                .missing
                .iter()
                .map(|(name, why)| format!("{} ({why})", quoted(name)))
                .collect::<Vec<_>>()
                .join("; ");
            let mut line = format!(
                "[RED] {m}: function patches not applied, and the game may stop where they were needed: {detail}"
            );
            if !lost.is_empty() {
                write!(line, " (registered: {lost})").unwrap();
            }
            lines.push(line);
        }
        if !row.applied.is_empty() {
            lines.push(format!(
                "{m}: function patches applied: {}",
                names(&row.applied)
            ));
        }
    }
}

impl Derived {
    fn report(&self, artifact: &str, lines: &mut Vec<String>) {
        let (kind, matches, registered, other, reports) = &self.reuse;
        let id = &self.id;
        let label = format!("{} ({})", self.version, self.display);
        let title = format!(" under title ID {:016X}", self.title);
        lines.push(match kind {
            Kind::Registered => format!("this {artifact} uses the registered {label} builds and every fix for them, with derived shader tables ({})", self.reason),
            Kind::Alias => format!("this {artifact} is game profile {id}'s {label}{title}: its settings and every fix for its builds, with shaders split from this title's own files"),
            Kind::Retagged => {
                let suffix = if self.same_title { "" } else { &title };
                format!("this {artifact} is tagged {label}{suffix}. Its module build IDs match {} in game profile {id}. The shaders come from this package's own files.", matches.join(", "))
            }
            Kind::Unknown => {
                let mut line = format!("[RED] this {artifact} uses {label}, which game profile {id} was not brought up on ({registered}): its settings, with this version's own shaders; ");
                if other.is_empty() {
                    line.push_str("every module is a registered build, but the set does not match any one version");
                } else {
                    let verb = if other.len() == 1 { "is a build" } else { "are builds" };
                    write!(line, "{} {verb} the profile does not register, so the fixes made for the registered builds' fixed addresses do not apply there; opt-in function patches apply only on a verified code match (see rewrite logs), and the game may not run as well", other.join(", ")).unwrap();
                }
                line
            }
        });
        fixes(lines, reports, &self.dir);
    }
}

// Ties compare the complete relative name, including slashes. PathBuf's
// component-wise comparison would pick the wrong file for a/z vs a.txt.
#[derive(Default)]
struct Largest {
    size: u64,
    name: Vec<u8>,
}

impl Largest {
    fn consider(&mut self, size: u64, name: &[u8]) {
        if (size, name) > (self.size, &self.name) {
            self.size = size;
            self.name.clear();
            self.name.extend_from_slice(name);
        }
    }

    fn image(&mut self, image: &Image) {
        // The validated index supplies child ranges. Keep only one path
        // plus a cursor per depth, even for very wide or deep images.
        let children = |k| {
            let dir = image.entry(k);
            dir.start..dir.start + dir.size
        };
        let mut stack = vec![(children(0), 0)];
        let mut path = Vec::new();
        while let Some((range, len)) = stack.last_mut() {
            let Some(i) = range.next() else {
                stack.pop();
                continue;
            };
            path.truncate(*len);
            let entry = image.entry(i as usize);
            path.extend_from_slice(entry.name);
            if entry.directory {
                path.push(b'/');
                stack.push((children(i as usize), path.len()));
            } else {
                self.consider(entry.size, &path);
            }
        }
    }

    fn folder(&mut self, root: &Path) -> Result<()> {
        let mut pending = vec![root.to_owned()];
        while let Some(dir) = pending.pop() {
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            for entry in entries {
                let entry = entry?;
                let path = entry.path();
                let kind = entry.file_type()?;
                if kind.is_dir() {
                    pending.push(path);
                } else if kind.is_file() || (kind.is_symlink() && path.is_file()) {
                    // files_under measures links themselves and follows
                    // them only to decide whether they point to a file.
                    let name = path.strip_prefix(root)?.as_os_str().as_encoded_bytes();
                    self.consider(entry.metadata()?.len(), name);
                }
            }
        }
        Ok(())
    }
}

// None preserves the original profile and its object identity. An empty
// replacement clears a stale marker when the selected program has no files.
fn replacement(rom: &Path, marker: &str) -> Result<Option<String>> {
    if marker.is_empty() {
        return Ok(None);
    }
    let mut largest = Largest::default();
    if rom.is_file()
        && rom
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("img"))
    {
        let image = Image::from_file(regular(rom)?, rom, u64::MAX)?;
        if image.contains(marker)? {
            return Ok(None);
        }
        largest.image(&image);
    } else {
        if rom.join(marker).exists() {
            return Ok(None);
        }
        largest.folder(rom)?;
    }
    Ok(Some(String::from_utf8(largest.name)?))
}

fn rewrite(text: &str, replacement: &str) -> String {
    const KEY: &str = "romfs_marker";
    let mut out = String::with_capacity(text.len());
    let mut put = false;
    // read_text() has already translated CRLF and CR to LF. Include the
    // remaining Unicode line breaks accepted by str.splitlines().
    for line in text.split_terminator([
        '\n', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
    ]) {
        let key = line
            .split_once('\t')
            .map_or(line, |(key, _)| key)
            .trim_matches(|c: char| c.is_whitespace() || c == '\x1f');
        if key != KEY {
            writeln!(out, "{line}").unwrap();
        } else if !put {
            writeln!(out, "{KEY}\t{replacement}").unwrap();
            put = true;
        }
    }
    if !put {
        writeln!(out, "{KEY}\t{replacement}").unwrap();
    }
    out
}

impl Request {
    pub(crate) fn plan(self) -> Result<Value> {
        let mut lines = Vec::new();
        match self {
            Self::Game {
                app,
                name,
                version,
                bundle_id,
                out,
                icon,
                build,
            } => {
                let mut message = format!(
                    "app name: {}; version: {version}; bundle ID: {bundle_id}",
                    name.as_deref().unwrap_or("None")
                );
                if let Some(path) = &out
                    && Path::new(path).extension().is_some_and(|e| e == "app")
                {
                    write!(message, "; app: {path}").unwrap();
                }
                // Ordered pairs preserve the front end's JSON field order.
                return Ok(json!([
                    [
                        ["title_id", format!("{app:016X}")],
                        ["name", name],
                        ["version", version],
                        ["bundle_id", bundle_id],
                        ["out", out],
                        ["icon", icon],
                        ["build", build]
                    ],
                    message
                ]));
            }
            Self::Fixes { reports, dir } => fixes(&mut lines, &reports, &dir),
            Self::Status {
                artifact,
                derived,
                provisional,
            } => {
                if let Some(profile) = derived {
                    profile.report(&artifact, &mut lines);
                }
                if let Some((id, dir)) = provisional {
                    let root = dir
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or_else(|| {
                            if dir.is_absolute() {
                                &dir
                            } else {
                                Path::new(".")
                            }
                        });
                    lines.push(format!("[RED] this {artifact} was built from a provisional game profile and the game may not boot: {}", dir.display()));
                    lines.push(format!("  bring-up on the Mac: DM_GAMES_DIR=\"{}\" make -C dm/host GAME={id} dmhost, see docs/agents",root.display()));
                }
            }
            Self::Marker { rom, marker } => {
                return Ok(json!(replacement(
                    &rom,
                    marker.as_deref().unwrap_or_default()
                )?));
            }
            Self::Rewrite {
                marker,
                replacement,
                text,
            } => {
                ensure!(!marker.is_empty(), "Missing provisional marker");
                let detail = if replacement.is_empty() {
                    "empty RomFS: cleared".to_owned()
                } else {
                    format!("RomFS: updated to {}", quoted(&replacement))
                };
                let message = format!(
                    "provisional profile romfs_marker {} is not in this program's {detail}",
                    quoted(&marker)
                );
                return Ok(json!([rewrite(&text, &replacement), message]));
            }
        }
        Ok(json!(lines))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserve_rows_and_reduce_duplicate_markers() {
        let text =
            "# romfs_marker\told\n romfs_marker \told\n\ncustom\tx\u{2028}romfs_marker\tsecond";
        assert_eq!(
            rewrite(text, "new"),
            "# romfs_marker\told\nromfs_marker\tnew\n\ncustom\tx\n"
        );
        assert_eq!(rewrite("", ""), "romfs_marker\t\n");
        assert_eq!(
            rewrite("other\t1\n", "value"),
            "other\t1\nromfs_marker\tvalue\n"
        );
    }

    #[test]
    fn format_nonprinting_names() {
        assert_eq!(quoted("a'\t\r\n\0\u{a0}\\b"), r#""a'\t\r\n\x00\xa0\\b""#);
        assert_eq!(quoted("'\"\u{200b}β"), r#"'\'"\u200bβ'"#);
    }
}
