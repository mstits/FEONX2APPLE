//! Local driver operations that also have a standalone feo-pack command.
//! Reuse the CLI implementation without starting a process for each lookup.
use crate::{driver_build::append_ascii, languages, mac_manifest};
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{ffi::OsString, os::unix::ffi::OsStringExt, path::PathBuf};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Language {
    Code {
        input: String,
    },
    List {
        codes: Vec<String>,
    },
    Select {
        want: String,
        asked: bool,
        // Keep fallback parsing lazy when a control file already has a list.
        seed: String,
        dirs: Vec<Vec<u8>>,
    },
}

impl Language {
    pub(crate) fn plan(self) -> Result<Value> {
        Ok(match self {
            Self::Code { input } => json!(languages::normalize(&input)),
            Self::List { codes } => {
                let names: Vec<_> = codes.iter().map(String::as_str).collect();
                Value::from(languages::describe(&names)?)
            }
            Self::Select {
                want,
                asked,
                seed,
                dirs,
            } => {
                // A filesystem name may contain non-Unicode bytes. Return
                // only the source index and keep the original Python path.
                let dirs: Vec<PathBuf> = dirs
                    .into_iter()
                    .map(|raw| OsString::from_vec(raw).into())
                    .collect();
                let (source, have) = languages::available(&dirs, &seed)?;
                let lang = languages::choose(&want, asked, &have)?;
                json!([source, have, lang])
            }
        })
    }
}

pub(crate) fn manifest(action: &str, request: &Value, envelope_bytes: usize) -> Result<Value> {
    // The original command limited the compact, ASCII-escaped request
    // body. The surrounding JSON also has action, stage and whitespace.
    // Only an envelope over the threshold can require a second pass.
    if envelope_bytes as u64 > mac_manifest::REQUEST_LIMIT {
        let mut compact = String::new();
        append_ascii(&mut compact, request)?;
        ensure!(
            compact.len() as u64 <= mac_manifest::REQUEST_LIMIT,
            "Oversized manifest request"
        );
    }
    mac_manifest::evaluate(Some(action), request)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn control_source_preserves_native_names_and_lazy_fallback() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dirs = [root.path().join("update λ"), root.path().join("版本 🗂️")];
        for path in &dirs {
            std::fs::create_dir(path)?;
        }
        for trial in 0..256 {
            let source = trial % 2;
            let index = trial % languages::LANGS.len();
            let language = languages::LANGS[index];
            for (i, dir) in dirs.iter().enumerate() {
                let mut control = vec![0u8; 0x3030];
                if i == source {
                    control[0x302c..].copy_from_slice(&(1u32 << index).to_le_bytes());
                }
                std::fs::write(dir.join("control.nacp"), control)?;
            }
            let fields = Language::Select {
                want: language.into(),
                asked: true,
                seed: "unused".into(),
                dirs: dirs
                    .iter()
                    .enumerate()
                    // APFS rejects invalid UTF-8. An unreadable second
                    // path must not be resolved once the first file wins.
                    .map(|(i, d)| {
                        if i > source {
                            vec![b'v', 0xfe]
                        } else {
                            d.as_os_str().as_bytes().to_vec()
                        }
                    })
                    .collect(),
            };
            assert_eq!(fields.plan()?, json!([source, [language], language]));
        }
        Ok(())
    }

    #[test]
    fn manifest_limit_applies_before_dispatch() {
        let data = json!({"source":"λ".repeat((mac_manifest::REQUEST_LIMIT / 6) as usize)});
        let failure =
            manifest("unknown", &data, mac_manifest::REQUEST_LIMIT as usize + 64).unwrap_err();
        assert_eq!(failure.to_string(), "Oversized manifest request");
    }
}
