//! Resolve the Mac app's language and its source control file in one pass.
use crate::regular::regular;
use anyhow::{Context, Result, bail};
use serde_json::json;
use std::{
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
};

// The control-data ordering is independent of the SDK language enum.
pub(crate) const LANGS: [&str; 18] = [
    "en-US", "en-GB", "ja", "fr", "de", "es-419", "es", "it", "nl", "fr-CA", "pt", "ru", "ko",
    "zh-Hant", "zh-Hans", "pt-BR", "pl", "th",
];

pub(crate) const LABELS: [&str; 18] = [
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

pub(crate) fn language_mask(path: &Path) -> Result<u32> {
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

pub(crate) fn normalize(input: &str) -> Option<&'static str> {
    // Python str.strip() also treats the four ASCII separators as whitespace.
    let key = input
        .trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
        .to_lowercase()
        .replace('_', "-");
    match key.as_str() {
        "en" | "english" => Some("en-US"),
        "zh-cn" => Some("zh-Hans"),
        "zh-tw" => Some("zh-Hant"),
        _ => LANGS.into_iter().zip(LABELS).find_map(|(code, label)| {
            (code.eq_ignore_ascii_case(&key) || label.eq_ignore_ascii_case(&key)).then_some(code)
        }),
    }
}

fn index(code: &str) -> Result<usize> {
    LANGS
        .iter()
        .position(|&c| c == code)
        .context("Unknown game language code")
}

pub(crate) fn describe(codes: &[&str]) -> Result<String> {
    let mut items = Vec::with_capacity(codes.len());
    for code in codes {
        items.push(format!("{code} ({})", LABELS[index(code)?]));
    }
    Ok(items.join(", "))
}

pub(crate) fn choose<'a>(want: &'a str, asked: bool, have: &[&'a str]) -> Result<&'a str> {
    let label = LABELS[index(want)?];
    if have.is_empty() || have.contains(&want) {
        return Ok(want);
    }
    for (a, b) in [
        ("en-US", "en-GB"),
        ("fr", "fr-CA"),
        ("es", "es-419"),
        ("pt", "pt-BR"),
    ] {
        if want == a && have.contains(&b) {
            return Ok(b);
        }
        if want == b && have.contains(&a) {
            return Ok(a);
        }
    }
    if asked {
        bail!(
            "the game has no {want} ({label}); its languages: {} (--language / LANGUAGE)",
            describe(have)?
        );
    }
    Ok(have[0])
}

// Keep the order of the NACP bits, or the original seed order when neither
// version lists languages. Only return a directory index so the driver keeps
// the exact OS path, even for names that can't round-trip through JSON.
pub(crate) fn available(
    dirs: &[PathBuf],
    seed: &str,
) -> Result<(Option<usize>, Vec<&'static str>)> {
    for (i, dir) in dirs.iter().enumerate() {
        let flags = language_mask(&dir.join("control.nacp"))?;
        if flags != 0 {
            let codes = LANGS
                .into_iter()
                .enumerate()
                .filter_map(|(bit, code)| (flags & (1 << bit) != 0).then_some(code))
                .collect();
            return Ok((Some(i), codes));
        }
    }
    let seed: Vec<String> = serde_json::from_str(seed).context("Invalid language list")?;
    let codes = seed
        .iter()
        .map(|code| Ok(LANGS[index(code)?]))
        .collect::<Result<_>>()?;
    Ok(((!dirs.is_empty()).then_some(0), codes))
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let text = |i: usize| args[i].to_str().context("Expected UTF-8 language option");
    match args.first().and_then(|arg| arg.to_str()) {
        Some("code") if args.len() == 2 => println!("{}", normalize(text(1)?).unwrap_or("")),
        Some("list") => {
            let codes = (1..args.len()).map(text).collect::<Result<Vec<_>>>()?;
            println!("{}", describe(&codes)?);
        }
        Some("select") if args.len() >= 4 => {
            let asked = match text(2)? {
                "0" => false,
                "1" => true,
                _ => bail!("Expected an explicit language flag of 0 or 1"),
            };
            let (source, have) = available(&args[4..], text(3)?)?;
            let lang = choose(text(1)?, asked, &have)?;
            println!("{}", json!([source, have, lang]));
        }
        _ => bail!("Expected languages code, list or select"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_names_and_regional_preferences() -> Result<()> {
        for (code, label) in LANGS.into_iter().zip(LABELS) {
            assert_eq!(
                normalize(&code.to_uppercase().replace('-', "_")),
                Some(code)
            );
            assert_eq!(
                normalize(&format!(" \t{}\n", label.to_lowercase())),
                Some(code)
            );
            assert_eq!(choose(code, true, &[])?, code);
            for other in LANGS {
                assert_eq!(choose(code, false, &[other, code])?, code);
            }
        }
        for (typed, expected) in [
            ("en", "en-US"),
            ("English", "en-US"),
            ("zh_CN", "zh-Hans"),
            ("\u{1f}ZH-tw", "zh-Hant"),
            ("Korean", "ko"),
        ] {
            assert_eq!(normalize(typed), Some(expected));
        }
        assert_eq!(normalize("pl-PL"), None);
        assert_eq!(choose("en-US", false, &["ja", "en-GB"])?, "en-GB");
        assert_eq!(choose("pt-BR", true, &["de", "pt"])?, "pt");
        assert_eq!(choose("fr", true, &["fr-CA"])?, "fr-CA");
        assert_eq!(choose("es-419", true, &["es"])?, "es");
        assert_eq!(choose("en-US", false, &["th", "pl"])?, "th");
        assert_eq!(
            choose("zh-Hans", true, &["zh-Hant", "ja"])
                .unwrap_err()
                .to_string(),
            "the game has no zh-Hans (Simplified Chinese); its languages: zh-Hant (Traditional Chinese), ja (Japanese) (--language / LANGUAGE)"
        );
        Ok(())
    }

    #[test]
    fn control_precedence_and_missing_metadata() -> Result<()> {
        use std::{fs, os::unix::fs::symlink};
        let work = tempfile::tempdir()?;
        let dirs = [work.path().join("packed"), work.path().join("base")];
        let [packed, base] = dirs.each_ref().map(|dir| dir.join("control.nacp"));
        let seed = r#"["pl","ja"]"#;
        assert_eq!(available(&dirs, seed)?, (Some(0), vec!["pl", "ja"]));
        for dir in &dirs {
            fs::create_dir(dir)?;
        }
        let bytes = |flags: u32| [vec![0; 0x302c], flags.to_le_bytes().to_vec()].concat();
        fs::write(&base, bytes((1 << 17) | (1 << 16) | 1))?;
        for data in [vec![0xff; 0x302f], bytes(0), bytes(1 << 18)] {
            fs::write(&packed, data)?;
            assert_eq!(
                available(&dirs, seed)?,
                (Some(1), vec!["en-US", "pl", "th"])
            );
        }
        fs::write(&packed, bytes(4))?;
        assert_eq!(available(&dirs, seed)?, (Some(0), vec!["ja"]));
        fs::remove_file(&packed)?;
        symlink(&base, &packed)?;
        assert!(available(&dirs, seed).is_err());
        assert_eq!(available(&[], seed)?, (None, vec!["pl", "ja"]));
        assert!(available(&[], r#"["unknown"]"#).is_err());
        Ok(())
    }
}
