//! Plan shader chain checks and table refreshes in acquisition order. The
//! caller owns the profile, packed-library view, tool runs and progress hook.
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader},
    path::{Path, PathBuf},
};

fn whitespace(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

fn words(s: &str) -> impl DoubleEndedIterator<Item = &str> {
    s.split(whitespace).filter(|word| !word.is_empty())
}

// Like the driver's unanchored, greedy expression, take the first matched
// definition and stop at the final quote on that same physical line.
fn version(header: &Path) -> Result<Option<String>> {
    let Ok(bytes) = fs::read(header) else {
        return Ok(None);
    };
    let text = str::from_utf8(&bytes).context("Invalid UTF-8 in shader chain header")?;
    Ok(text.split(['\r', '\n']).find_map(|line| {
        let (_, value) = line.split_once("#define DMSH_CHAIN \"")?;
        Some(value.rsplit_once('"')?.0.to_owned())
    }))
}

#[derive(Deserialize)]
pub(crate) struct Probe {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Probe {
    fn verify(&self, header: &Path) -> Result<()> {
        if self.code != 0 {
            let error = self.stderr.trim_matches(whitespace);
            let tail = error.char_indices().nth_back(499).map_or(0, |(i, _)| i);
            bail!(
                "Cannot check the installed shader version: {}",
                &error[tail..]
            );
        }
        let tag = self.stdout.trim_matches(whitespace);
        // The installed host was compiled against this header. Only setup
        // may replace the pair, even when an option selects a different tag.
        ensure!(
            tag.len() == 12
                && tag
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                && version(header)?.as_deref() == Some(tag),
            "Shader options or sources disagree with the installed Mac host. Restore default translation options or rerun setup."
        );
        Ok(())
    }

    fn inputs(&self) -> Option<&str> {
        if self.code != 0 {
            return None;
        }
        words(&self.stdout).next_back()
    }

    fn profile(&self) -> Value {
        if let Some(digest) = self.inputs() {
            return json!(["shader inputs", digest]);
        }
        let last = self
            .stderr
            .trim_matches(whitespace)
            .rsplit([
                '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}',
                '\u{2029}',
            ])
            .find(|s| !s.is_empty())
            .map_or_else(|| format!("exit code {}", self.code), str::to_owned);
        json!([
            "files",
            format!(
                "[RED] dmsh_chain.py --inputs gave no digest ({last}): the shader step is keyed on every profile file, so any profile edit rebuilds it"
            )
        ])
    }
}

// Both tables may be large. Only their first line participates in reuse.
fn table_line(path: &Path) -> io::Result<String> {
    let mut file = BufReader::new(File::open(path)?);
    let mut line = Vec::new();
    loop {
        let chunk = file.fill_buf()?;
        if chunk.is_empty() {
            break;
        }
        if let Some(n) = chunk.iter().position(|b| matches!(b, b'\r' | b'\n')) {
            line.extend_from_slice(&chunk[..n]);
            break;
        }
        line.extend_from_slice(chunk);
        let len = chunk.len();
        file.consume(len);
    }
    Ok(String::from_utf8(line)
        .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned()))
}

fn table(path: &Path, want: &str, name: &str, tool: &str, step: &str) -> Result<Value> {
    let head = table_line(path).unwrap_or_default();
    if head
        .strip_prefix(want)
        .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with(' '))
    {
        return Ok(Value::Null);
    }
    let old = if head.starts_with("# chain ") {
        format!(
            "named {}",
            words(&head).skip(2).take(3).collect::<Vec<_>>().join(" ")
        )
    } else if head.is_empty() {
        "missing".to_owned()
    } else {
        "names no library".to_owned()
    };
    let target = want
        .strip_prefix("# ")
        .context("Invalid shader table stamp")?;
    let message = format!("{name} {old}: made for {target} ({})", path.display());
    Ok(json!({
        "step":step, "message":message,
        "tool":Path::new("dm/gfx/tools").join(tool),
        "log":Path::new(tool).with_extension("log"),
    }))
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Request {
    Version {
        header: PathBuf,
    },
    Verify {
        header: PathBuf,
        probe: Probe,
    },
    Library {
        sh: PathBuf,
        chain: String,
    },
    Stamp {
        name: String,
        inputs: Option<String>,
    },
    Table {
        path: PathBuf,
        want: String,
        name: String,
        tool: String,
        step: String,
    },
    Profile {
        probe: Probe,
    },
    Stale {
        chain: String,
        old: Vec<String>,
        stamps: Vec<String>,
        probe: Option<Probe>,
    },
    Schedule {
        reason: [String; 3],
        base: usize,
        targets: usize,
    },
}

impl Request {
    pub(crate) fn plan(self) -> Result<Value> {
        Ok(match self {
            Self::Version { header } => json!(version(&header)?),
            Self::Verify { header, probe } => {
                probe.verify(&header)?;
                Value::Null
            }
            Self::Library { sh, chain } => json!({
                "path":sh.join("cache").join(format!("b-{chain}")),
                "interval":0.5, "step":"writing the Mac library image", "unit":"files",
            }),
            Self::Stamp { name, inputs } => json!(
                inputs
                    .filter(|s| !s.is_empty())
                    .map(|digest| format!("# chain {name} inputs {digest}"))
            ),
            Self::Table {
                path,
                want,
                name,
                tool,
                step,
            } => table(&path, &want, &name, &tool, &step)?,
            Self::Profile { probe } => probe.profile(),
            // Old chains take precedence. Do not invoke the input probe for
            // them or for a cold cache, or count map rows unless rebuilding.
            Self::Stale {
                chain,
                old,
                stamps,
                probe,
            } => {
                if !old.is_empty() {
                    json!(["chain", old.join(", "), format!("b-{chain}")])
                } else if stamps.is_empty() {
                    Value::Null
                } else if let Some(probe) = probe {
                    let Some(new) = probe.inputs() else {
                        return Ok(Value::Null);
                    };
                    // The reference compares the last word of the full
                    // "# chain ... inputs <digest>" header, even when a
                    // malformed nonempty digest contains only whitespace.
                    let prior = stamps
                        .iter()
                        .filter(|s| !s.is_empty())
                        .map(|s| words(s).next_back().unwrap_or("inputs"))
                        .find(|&s| s != new);
                    json!(prior.map(|old| ("inputs", old, new)))
                } else {
                    json!("probe")
                }
            }
            Self::Schedule {
                reason: [kind, old, new],
                base,
                targets,
            } => {
                let count = base.checked_mul(targets).context("Shader count overflow")?;
                json!([kind, old, new, count])
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_installed_lowercase_tag_can_pass() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let header = dir.path().join("tag.h");
        for i in 0..256 {
            let tag = format!("abc{i:09x}");
            let source = format!("// version\r#define DMSH_CHAIN \"{tag}\"\r\n");
            fs::write(&header, &source)?;
            let mut probe = Probe {
                code: 0,
                stdout: format!("\x1d{tag}\u{2003}"),
                stderr: String::new(),
            };
            probe.verify(&header)?;
            for bad in [
                tag.to_uppercase(),
                format!("{tag}0"),
                format!("{tag}\nextra"),
                format!("def{i:09x}"),
            ] {
                probe.stdout = bad;
                assert!(probe.verify(&header).is_err());
            }
            assert_eq!(fs::read_to_string(&header)?, source);
        }
        Ok(())
    }

    #[test]
    fn missing_and_mismatched_stamps_preserve_order() -> Result<()> {
        let request = |old: Vec<String>, probe| {
            Request::Stale {
                chain: "current".into(),
                old,
                stamps: vec![
                    String::new(),
                    "match".into(),
                    "prefix first".into(),
                    "second".into(),
                ],
                probe,
            }
            .plan()
        };
        assert_eq!(
            request(vec!["b-a".into(), "b-z".into()], None)?,
            json!(["chain", "b-a, b-z", "b-current"])
        );
        assert_eq!(request(vec![], None)?, "probe");
        let digest = |code| {
            Some(Probe {
                code,
                stdout: "inputs match\n".into(),
                stderr: String::new(),
            })
        };
        assert_eq!(request(vec![], digest(1))?, Value::Null);
        assert_eq!(
            request(vec![], digest(0))?,
            json!(["inputs", "first", "match"])
        );
        Ok(())
    }

    #[test]
    fn diagnostics_keep_characters_at_the_cutoff() {
        let tail = "é🚀".repeat(250);
        let probe = Probe {
            code: 1,
            stdout: String::new(),
            stderr: format!("start\n{tail} \x1e"),
        };
        assert_eq!(
            probe.verify(Path::new("unused")).unwrap_err().to_string(),
            format!("Cannot check the installed shader version: {tail}")
        );
    }
}
