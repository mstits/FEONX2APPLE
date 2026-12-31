//! Interpret observations from the Python process doing the build. Running
//! another Python would check a different interpreter, environment or ABI.
use anyhow::{Context, Result, bail, ensure};
use std::path::{Path, PathBuf};

// Match shlex.quote for the Python command in the diagnostic. It is displayed,
// never passed to a shell.
fn quoted(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&c))
    {
        return s.into();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

fn modules(mode: &str, python: &str, found: &[String]) -> Result<()> {
    let required: &[&str] = match mode {
        "capstone" => &["capstone"],
        "survey" => &["lz4.block", "capstone"],
        "build" => &[
            "lz4.block",
            "capstone",
            "fontTools",
            "zbic",
            "backports.zstd",
        ],
        _ => bail!("Unknown Python probe"),
    };
    let missing: Vec<_> = required
        .iter()
        .copied()
        .filter(|&name| {
            !found
                .iter()
                .any(|s| s == name || (name == "backports.zstd" && s == "compression.zstd"))
        })
        .collect();
    if !missing.is_empty() {
        let help = if mode == "build" {
            " (pip install lz4 \"capstone>=5,<6\" fonttools zbic backports.zstd; backports.zstd only before Python 3.14)"
        } else {
            ""
        };
        bail!(
            "the current Python ({python}) is missing modules: {}{help}",
            missing.join(", ")
        );
    }
    Ok(())
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let [mode, exe, data, rest @ ..] = args else {
        bail!("Expected Python probe, executable and interpreter observations")
    };
    let mode = mode.to_str().context("Invalid Python probe")?;
    let python = exe.to_str().context("Invalid Python executable")?;
    if mode == "architecture" {
        ensure!(rest.is_empty(), "Unexpected architecture arguments");
        // The Mac driver has already checked that the machine supports arm64.
        // Inspect the interpreter's architecture, never the native helper's.
        ensure!(
            data == Path::new("arm64"),
            "this Python ({python}) is an Intel one running under Rosetta, and the tools it starts would run as Intel code too: run the script with an arm64 Python (/usr/bin/python3, or Homebrew's in /opt/homebrew)"
        );
        return Ok(());
    }
    let (found, major, version, wheel): (Vec<String>, u32, String, PathBuf) = serde_json::from_str(
        data.to_str()
            .context("Invalid Python module observations")?,
    )?;
    modules(mode, python, &found)?;
    ensure!(
        major == 5,
        "Capstone {version} is unsupported; the rewriter requires Capstone 5.x. Run: {} -m pip install 'capstone>=5,<6'",
        quoted(python)
    );
    // Exercise the exact native decoder used for register scans, before any
    // extraction. Its loader only accepts the installer's pinned wheel.
    crate::guest_registers::probe(&wheel)?;
    match (mode, rest) {
        ("build", [op, _, _, _, _, _]) if op == Path::new("check") => {
            crate::build_scheduler::run(rest)
        }
        ("capstone" | "survey", []) => Ok(()),
        _ => bail!("Unexpected build prerequisite arguments"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_quote_the_interpreter() {
        assert_eq!(quoted(""), "''");
        assert_eq!(quoted("a/b@3.14"), "a/b@3.14");
        assert_eq!(quoted("üser's env"), "'üser'\"'\"'s env'");
    }

    #[test]
    fn no_nested_scheduler_dispatch() {
        let args = ["architecture", "python", "arm64", "python"].map(PathBuf::from);
        assert!(run(&args).is_err());
        assert!(run(&args[..3]).is_ok());
    }
}
