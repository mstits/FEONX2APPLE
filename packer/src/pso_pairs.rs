//! Read the Mac pipeline inputs once. A pair list's original bytes are part
//! of the host stamp, including padding sections and missing line endings.
use crate::{metadata::regular, prewarm, shader_keys::hex};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    io::{self, Read, Write},
    path::PathBuf,
};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request {
    Inputs {
        pairs: Vec<PathBuf>,
        maps: Vec<PathBuf>,
        manifests: Vec<PathBuf>,
        compute: bool,
        prewarm: bool,
        digest_only: bool,
    },
    Pairs {
        text: String,
    },
    Manifest {
        path: PathBuf,
    },
}

// The cover state belongs to one file. Do not normalize CRLF here: the
// second field of a two-column CRLF pair really does include its CR.
fn row<'a>(line: &'a str, cover: &mut bool) -> Option<(&'a str, &'a str)> {
    if line.starts_with('#') {
        if let Some(rest) = line.strip_prefix("# cover")
            && (rest.is_empty() || rest.starts_with([':', ' ', '\t']))
        {
            *cover = true;
        } else if line.starts_with("# kind:") {
            *cover = false;
        }
        return None;
    }
    if *cover {
        return None;
    }
    let mut cols = line.split('\t');
    Some((cols.next()?, cols.next()?))
}

// The single-buffer helper deduplicates complete lines. The file-set API
// instead deduplicates by pair, ignoring extra fields in either file.
fn read_pairs(text: &str) -> Vec<(&str, &str)> {
    let mut seen = HashSet::new();
    let mut cover = false;
    text.split('\n')
        .filter_map(|line| {
            let pair = row(line, &mut cover)?;
            seen.insert(line).then_some(pair)
        })
        .collect()
}

pub(super) fn pair_inputs(
    files: &[PathBuf],
    digest_only: bool,
) -> Result<(u64, String, Vec<usize>, String)> {
    // Keep the original bytes for hashing. Remember each boundary so a
    // trailing cover section never masks the next file's first pair.
    let mut text = String::new();
    let mut lengths = Vec::new();
    for file in files.iter().filter(|p| p.is_file()) {
        let start = text.len();
        regular(file)?
            .read_to_string(&mut text)
            .with_context(|| format!("Cannot read PSO pairs in {}", file.display()))?;
        lengths.push(text.len() - start);
    }
    let signature = hex(&Sha256::digest(&text));
    let size = text.len() as u64;
    if digest_only {
        return Ok((size, signature, lengths, String::new()));
    }
    let mut seen = HashSet::new();
    let mut rows = String::new();
    let mut remaining = text.as_str();
    for &length in &lengths {
        let (file, tail) = remaining.split_at(length);
        remaining = tail;
        let mut cover = false;
        for line in file.split('\n') {
            if let Some((a, b)) = row(line, &mut cover) {
                let pair = &line[..a.len() + 1 + b.len()];
                if seen.insert(pair) {
                    rows.push_str(pair);
                    rows.push('\n');
                }
            }
        }
    }
    Ok((size, signature, lengths, rows))
}

#[derive(Default)]
pub(super) struct Shaders {
    pub(super) keys: Vec<String>,
    seen: HashSet<String>,
    pub(super) recorded: usize,
    pub(super) rows: String,
}

impl Shaders {
    fn add(&mut self, key: &str) {
        if !self.seen.contains(key) {
            self.seen.insert(key.to_owned());
            self.keys.push(key.to_owned());
        }
    }

    fn read(manifests: &[PathBuf], maps: &[PathBuf], compute: bool, warm: bool) -> Result<Self> {
        let mut inputs = Self::default();
        if compute || warm {
            let mut seen = HashSet::new();
            for file in manifests.iter().filter(|p| p.is_file()) {
                let text = prewarm::read_text(file)
                    .with_context(|| format!("Cannot read PSO manifest {}", file.display()))?;
                for line in text.split('\n').map(|s| s.trim_end_matches('\r')) {
                    if compute && let Some(fields) = line.strip_prefix("C\t") {
                        if let Some(key) = fields.split('\t').next().filter(|s| !s.is_empty()) {
                            inputs.add(key);
                        }
                    } else if warm
                        && (line.starts_with("R\t") || line.starts_with("M\t"))
                        && !seen.contains(line)
                    {
                        seen.insert(line.to_owned());
                        inputs.rows.push_str(line);
                        inputs.rows.push('\n');
                    }
                }
            }
            inputs.recorded = inputs.keys.len();
        }
        if compute {
            // The map uses universal newlines, including a lone carriage
            // return. Unlike a recorded library name, its key lacks "_b".
            let mut text = String::new();
            let mut key = String::new();
            for file in maps.iter().filter(|p| p.is_file()) {
                text.clear();
                regular(file)?
                    .read_to_string(&mut text)
                    .with_context(|| format!("Cannot read PSO map {}", file.display()))?;
                for record in text.split(['\n', '\r']) {
                    let mut cols = record.split('\t');
                    if cols.nth(2) == Some("compute")
                        && let Some(name) = cols.next().filter(|s| !s.is_empty())
                    {
                        key.clear();
                        key.push_str(name);
                        key.push_str("_b");
                        inputs.add(&key);
                    }
                }
            }
        }
        Ok(inputs)
    }
}

type PairInputs = (u64, String, Vec<usize>, String);

pub(super) fn inputs(
    pairs: &[PathBuf],
    maps: &[PathBuf],
    manifests: &[PathBuf],
    compute: bool,
    prewarm: bool,
    digest_only: bool,
) -> Result<(PairInputs, Shaders)> {
    // Lists and shader maps are independent. Keep one side on the
    // caller and use at most one extra reader for the other.
    let result = if pairs.is_empty() || (maps.is_empty() && manifests.is_empty()) {
        (
            pair_inputs(pairs, digest_only)?,
            Shaders::read(manifests, maps, compute, prewarm)?,
        )
    } else {
        std::thread::scope(|scope| -> Result<_> {
            let worker = std::thread::Builder::new()
                .spawn_scoped(scope, || pair_inputs(pairs, digest_only))?;
            let shaders = Shaders::read(manifests, maps, compute, prewarm)?;
            let pairs = worker
                .join()
                .map_err(|_| anyhow::anyhow!("PSO reader panicked"))??;
            Ok((pairs, shaders))
        })?
    };
    Ok(result)
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(
        args.is_empty(),
        "pso-pairs reads a single JSON request on stdin"
    );
    let mut out = io::BufWriter::new(io::stdout().lock());
    match serde_json::from_reader(io::stdin().lock())? {
        Request::Inputs {
            pairs,
            maps,
            manifests,
            compute,
            prewarm,
            digest_only,
        } => {
            let ((bytes, hash, lengths, rows), shaders) =
                inputs(&pairs, &maps, &manifests, compute, prewarm, digest_only)?;
            // Recorded shaders form the prefix of the ordered compute list.
            // Return its length rather than sending every recorded name twice.
            serde_json::to_writer(
                &mut out,
                &(
                    bytes,
                    hash,
                    lengths,
                    rows,
                    shaders.keys,
                    shaders.recorded,
                    shaders.rows,
                ),
            )?;
        }
        Request::Manifest { path } => serde_json::to_writer(&mut out, &prewarm::read_text(&path)?)?,
        Request::Pairs { text } => serde_json::to_writer(&mut out, &read_pairs(&text))?,
    }
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn pair_identity_preserves_file_boundaries_and_raw_digest() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let files = [temp.path().join("a"), temp.path().join("b")];
        let a = "a\tb\na\tb\n# cover:\nignored\tpair";
        let b = "a\tb\tetc\nx\ty\r\n# coverage\nz\tw";
        fs::write(&files[0], a)?;
        fs::write(&files[1], b)?;
        let raw = format!("{a}{b}");
        let (size, hash, lengths, rows) = pair_inputs(&files, false)?;
        assert_eq!(lengths, [a.len(), b.len()]);
        assert_eq!(
            pair_inputs(&files, true)?,
            (size, hash.clone(), lengths, String::new())
        );
        assert_eq!(size, raw.len() as u64);
        assert_eq!(hash, hex(&Sha256::digest(raw)));
        assert_eq!(rows, "a\tb\nx\ty\r\nz\tw\n");
        assert_eq!(
            read_pairs("a\tb\na\tb\tetc\na\tb\n"),
            [("a", "b"), ("a", "b")]
        );
        Ok(())
    }

    #[test]
    fn compute_prefix_and_prewarm_rows_have_independent_filters() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let manifest = temp.path().join("manifest");
        let map = temp.path().join("map");
        fs::write(&manifest, "C\tf_b\nR\tf\r\nR\tf\nM\tx\nC\tg_b\nC\tf_b\n")?;
        fs::write(&map, "a\tb\tcompute\th\ra\tb\tcompute\tf\ra\tb\tcompute\tx")?;
        for compute in [true, false] {
            for warm in [true, false] {
                let result = Shaders::read(
                    std::slice::from_ref(&manifest),
                    std::slice::from_ref(&map),
                    compute,
                    warm,
                )?;
                assert_eq!(result.recorded, if compute { 2 } else { 0 });
                if compute {
                    assert_eq!(result.keys, ["f_b", "g_b", "h_b", "x_b"]);
                } else {
                    assert!(result.keys.is_empty());
                }
                assert_eq!(result.rows, if warm { "R\tf\nM\tx\n" } else { "" });
            }
        }
        Ok(())
    }
}
