//! Resolve the Mac launcher's setting table against the exact profile emitted
//! for this host. Only the primary program sets defaults. Any program may
//! enable additional device capabilities.
use crate::{
    capabilities::{self, Capabilities},
    metadata::{LANGS, regular},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    env,
    io::{BufRead, BufReader, Read, Write},
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
};

const LABELS: [&str; 18] = [
    "American English",
    "British English",
    "Japanese",
    "French",
    "German",
    "Latin American Spanish",
    "Spanish",
    "Italian",
    "Dutch",
    "Canadian French",
    "Portuguese",
    "Russian",
    "Korean",
    "Traditional Chinese",
    "Simplified Chinese",
    "Brazilian Portuguese",
    "Polish",
    "Thai",
];
const UNKNOWN: &str = "This game's files do not list its languages, so some of these may not be in the game. It may then show another one.";

fn text(path: &Path) -> Result<String> {
    let mut result = String::new();
    regular(path)?
        .take(4 * 1024 * 1024 + 1)
        .read_to_string(&mut result)?;
    ensure!(result.len() <= 4 * 1024 * 1024, "Oversized settings table");
    Ok(result)
}
fn language_mask(path: &Path) -> Result<u32> {
    if !path.try_exists()? {
        return Ok(0);
    }
    let file = regular(path)?;
    if file.metadata()?.len() < 0x3030 {
        return Ok(0);
    }
    let mut flags = [0; 4];
    file.read_exact_at(&mut flags, 0x302c)?;
    Ok(u32::from_le_bytes(flags) & ((1 << LANGS.len()) - 1))
}
fn dimensions(input: &str) -> Result<Value> {
    let mut sizes = input.split_whitespace();
    let mut size = || -> Result<_> {
        let (w, h) = sizes
            .next()
            .and_then(|s| s.split_once('x'))
            .context("Expected render size WxH")?;
        Ok([w.parse::<u32>()?, h.parse::<u32>()?])
    };
    let result = json!({"docked":size()?,"handheld":size()?});
    ensure!(sizes.next().is_none(), "Unexpected render sizes");
    Ok(result)
}
struct Mac<'a> {
    profile: BTreeMap<&'a str, &'a str>,
    fixups: BTreeMap<String, String>,
    base: Option<Value>,
    languages: u32,
    capabilities: Capabilities,
    gfx: String,
    language: String,
}
impl Mac<'_> {
    fn field(&self, name: &str) -> Result<&str> {
        let key = name
            .strip_prefix("DM_GAME_")
            .context("Invalid property")?
            .to_ascii_lowercase();
        self.profile
            .get(key.as_str())
            .copied()
            .with_context(|| format!("Profile missing {key}"))
    }
    fn shown(&self, condition: &str) -> Result<bool> {
        for test in condition.split('&') {
            let applies = match test {
                "always" | "platform:mac" => true,
                "platform:ios" => false,
                "audio-mic" => self.capabilities.audio_mic,
                "vi-hdr" => self.capabilities.vi_hdr,
                "vi-res" => self.capabilities.vi_res,
                "languages>1" => self.languages.count_ones() != 1,
                _ if test.starts_with("fixups:") => self.fixups.contains_key(&test[7..]),
                _ if test.starts_with("gfxapi:") => self.gfx == test[7..],
                _ => {
                    if let Some((k, v)) = test.split_once("==") {
                        self.field(k)? == v
                    } else if let Some((k, v)) = test.split_once("!=") {
                        self.field(k)? != v
                    } else {
                        bail!("Unsupported settings condition {test}")
                    }
                }
            };
            if !applies {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn row(&self, line: &str) -> Result<Option<Value>> {
        let mut cells = line.split('\t').collect::<Vec<_>>();
        ensure!((7..=9).contains(&cells.len()), "Invalid settings columns");
        cells.resize(9, "");
        let [var, kind, values, default, cond, section, label, note, meta]: [&str; 9] =
            cells.try_into().unwrap();
        if !self.shown(cond)? {
            return Ok(None);
        }
        ensure!(
            matches!(section, "Game" | "Controls" | "Performance") && var.starts_with("DM_"),
            "Invalid setting"
        );
        let default = default.split_once('|').map_or(default, |(_, mac)| mac);
        let default = match default {
            "build:DM_LANG" => match self.language.as_str() {
                "" | "NO" => "0",
                "YES" => "1",
                s => s,
            },
            s if s.starts_with("DM_GAME_") => self.field(s)?,
            s if s.starts_with("build:") => bail!("Unexpected build variable {s}"),
            s => s,
        };
        let mut row = json!({"env":var,"kind":kind,"section":section,"label":label,"note":note,"default":default});
        for pair in meta.split(';').map(str::trim).filter(|s| !s.is_empty()) {
            let (k, v) = pair.split_once('=').context("Expected metadata field")?;
            ensure!(
                row.get(k).is_none()
                    && match k {
                        "level" => v == "basic",
                        "needs" => v
                            .split_once('=')
                            .is_some_and(|(name, want)| name.starts_with("DM_")
                                && !want.is_empty()
                                && !want.contains('=')),
                        _ => false,
                    },
                "Invalid setting metadata {k}"
            );
            row[k] = json!(v);
        }
        match kind {
            "choice" => {
                let mut options = vec![];
                if values == "languages" {
                    if self.languages == 0 {
                        row["note"] = json!(UNKNOWN)
                    }
                    for (idx, (code, name)) in LANGS.into_iter().zip(LABELS).enumerate() {
                        if self.languages == 0 || self.languages & (1 << idx) != 0 {
                            options.push([code, name]);
                        }
                    }
                } else {
                    for raw in values.split(',') {
                        let (v, when) = raw.split_once('?').unwrap_or((raw, "always"));
                        if self.shown(when)? {
                            let (key, label) = v.split_once('=').context("Missing choice label")?;
                            options.push([key, label]);
                        }
                    }
                }
                if !options.iter().any(|o| o[0] == default) {
                    row["default"] = json!(options.first().context("No choices")?[0]);
                }
                row["options"] = json!(options);
            }
            "toggle" => {
                let (on, off) = if values == "-" {
                    ("1", "0")
                } else {
                    values.split_once('/').context("Missing toggle states")?
                };
                ensure!(
                    !on.is_empty() && !off.is_empty() && on != off && matches!(default, "0" | "1"),
                    "Invalid toggle"
                );
                row["on"] = json!(on);
                row["off"] = json!(off);
                row["default"] = json!(if default == "1" { on } else { off });
            }
            "range" => {
                let parts = values
                    .split(':')
                    .map(str::parse::<f64>)
                    .collect::<Result<Vec<_>, _>>()?;
                ensure!(
                    parts.len() == 3 && parts.iter().all(|x| x.is_finite()) && parts[2] > 0.0,
                    "Invalid range"
                );
                row["min"] = json!(parts[0]);
                row["max"] = json!(parts[1]);
                row["step"] = json!(parts[2]);
                if var == "DM_RENDER_SCALE" {
                    if let Some(size) = &self.base {
                        row["base"] = size.clone();
                    }
                    if let Some(scale) = self.fixups.get("RENDER_SCALE")
                        && scale != "1"
                    {
                        row["max"] =
                            json!(u32::from_str_radix(scale.trim_start_matches("0x"), 16)? as f64);
                    }
                }
            }
            _ => bail!("Invalid setting type {kind}"),
        }
        Ok(Some(row))
    }
    fn build(&self, table: &str) -> Result<Value> {
        let mut rows = vec![];
        for (index, line) in table.lines().enumerate() {
            if line.trim().is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(setting) = self
                .row(line)
                .with_context(|| format!("settings.tsv line {}", index + 1))?
            {
                rows.push(setting);
            }
        }
        Ok(
            json!({"schema":1,"game":self.profile.get("title_id").context("Missing profile title")?,"settings":rows}),
        )
    }
}

pub fn run(paths: &[PathBuf]) -> Result<()> {
    let [table, game, resolved, patched, control, out, others @ ..] = paths else {
        bail!(
            "Expected settings table, game, profile, modules, control, output and optional extra programs"
        )
    };
    let game = text(game)?;
    let base = game
        .lines()
        .filter_map(|s| s.split_once('\t'))
        .find(|(k, _)| k.trim() == "render_base")
        .map(|(_, v)| v.trim())
        .filter(|v| !v.is_empty())
        .map(dimensions)
        .transpose()?;
    let input = text(resolved)?;
    let profile = input
        .lines()
        .skip_while(|s| *s != "[program 0]")
        .skip(1)
        .take_while(|s| !s.starts_with('['))
        .filter_map(|s| s.split_once('\t'))
        .collect();
    let mut fixups = BTreeMap::new();
    let index = patched.join("main.fixups.tsv");
    if index.try_exists()? {
        for line in BufReader::new(regular(&index)?).lines() {
            let line = line?;
            if let Some((k, v)) = line.strip_prefix("# ").and_then(|s| s.split_once('\t'))
                && matches!(k, "RENDER_SCALE" | "DYNAMIC_RESOLUTION" | "FRAME_STEP_120")
            {
                fixups.insert(k.to_string(), v.trim().to_string());
            }
        }
    }
    let folders = std::iter::once(patched.as_path())
        .chain(others.iter().map(PathBuf::as_path))
        .collect::<Vec<_>>();
    let mac = Mac {
        profile,
        fixups,
        base,
        languages: language_mask(control)?,
        capabilities: capabilities::detect(&folders)?,
        gfx: env::var("GFXAPI").unwrap_or_default(),
        language: env::var("DM_LANG").unwrap_or_default(),
    };
    let result = mac.build(&text(table)?)?;
    let mut data = serde_json::to_vec_pretty(&result)?;
    data.push(b'\n');
    if out.try_exists()? && text(out)?.as_bytes() == data {
        return Ok(());
    }
    let mut temp =
        tempfile::NamedTempFile::new_in(out.parent().context("Missing launcher location")?)?;
    temp.write_all(&data)?;
    temp.persist(out)?;
    Ok(())
}
