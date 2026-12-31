// SPDX-License-Identifier: MIT
//! Prewarm cache records. Host keys can change independently of the compiler
//! inputs. Keep the full group for reuse, but only publish keys for pipelines
//! in the archive, including any compiled with dm_sparse_off=false.
use crate::{files::lines, metal_jobs, regular::regular};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fmt::Write as _,
    fs,
    io::{self, BufRead, Read, Write},
    path::{Path, PathBuf},
};

const TAG: &str = "# sparse-fallback-v1";
pub(super) type Omitted = Vec<(usize, String, String)>;
pub(super) type Sparse = BTreeSet<(usize, String)>;
pub(super) type Row = (String, Option<String>, Option<String>);

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(super) enum Request {
    Schedule {
        plan: Box<crate::pso_schedule::Plan>,
    },
    Positions {
        kinds: Vec<String>,
    },
    Omissions {
        path: PathBuf,
    },
    Sparse {
        path: PathBuf,
    },
    Index {
        path: PathBuf,
        size: usize,
    },
    Keys {
        path: PathBuf,
        keys: Vec<Option<String>>,
    },
    Write {
        path: PathBuf,
        data: String,
    },
    Reuse {
        cache: PathBuf,
        key: String,
    },
    Publish {
        cache: PathBuf,
        key: String,
        compiled: bool,
        n: usize,
        rows: Vec<Row>,
        omitted: Omitted,
        sparse: Sparse,
        members: Option<String>,
    },
}

// Count within each descriptor kind, even when a host export interleaves
// kinds differently from the export which produced the cached archive.
pub(super) fn positions<'a>(kinds: impl Iterator<Item = &'a str>) -> impl Iterator<Item = usize> {
    let mut counts = HashMap::new();
    kinds.map(move |kind| {
        let next = counts.entry(kind).or_insert(0);
        let pos = *next;
        *next += 1;
        pos
    })
}

fn number(field: &str) -> Option<usize> {
    if field.bytes().all(|b| b.is_ascii_digit()) {
        field.parse().ok()
    } else {
        None
    }
}

fn omissions(text: &str) -> Option<Omitted> {
    let mut iter = lines(text);
    if iter.next().is_some_and(|first| first != TAG) {
        // Older records didn't locate each omitted descriptor or attempt
        // sparse fallback. Recompile this group once to learn both.
        return None;
    }
    iter.filter(|s| !s.is_empty() && !s.starts_with('#'))
        .map(|line| {
            let mut fields = line.splitn(3, '\t');
            Some((
                number(fields.next()?)?,
                fields.next()?.to_owned(),
                fields.next()?.to_owned(),
            ))
        })
        .collect()
}

fn fallbacks(text: &str) -> Sparse {
    lines(text)
        .filter_map(|line| {
            let (n, kind) = line.split_once('\t')?;
            Some((number(n)?, kind.to_owned()))
        })
        .collect()
}

fn record(path: &Path) -> Result<Option<String>> {
    if !path.is_file() {
        return Ok(None);
    }
    Ok(Some(io::read_to_string(regular(path)?)?))
}

fn read_sparse(path: &Path) -> Result<Sparse> {
    Ok(record(path)?.as_deref().map(fallbacks).unwrap_or_default())
}

pub(super) fn reuse(cache: &Path, key: &str) -> Result<Option<(Omitted, Sparse)>> {
    if !cache.is_file()
        || regular(cache)?.metadata()?.len() == 0
        || record(&cache.with_extension("key"))?.is_none_or(|s| s.trim() != key)
    {
        return Ok(None);
    }
    let Some(omitted) = record(&cache.with_extension("failed"))?
        .as_deref()
        .and_then(omissions)
    else {
        return Ok(None);
    };
    Ok(Some((
        omitted,
        read_sparse(&cache.with_extension("sparse"))?,
    )))
}

// Atomic replacement matters here because the app packers may already
// have a hard link to this file. Leave identical records untouched.
fn update(path: &Path, data: Option<&[u8]>) -> Result<()> {
    let parent = path.parent().context("Missing prewarm directory")?;
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    ensure!(
        parent.symlink_metadata()?.is_dir(),
        "Invalid prewarm directory"
    );
    match path.symlink_metadata() {
        Ok(meta) => {
            ensure!(meta.is_file(), "Invalid prewarm record {}", path.display());
            let Some(data) = data else {
                fs::remove_file(path)?;
                return Ok(());
            };
            if meta.len() == data.len() as u64 {
                let mut old = regular(path)?;
                let mut buf = [0; 8192];
                let mut same = true;
                for bytes in data.chunks(buf.len()) {
                    let chunk = &mut buf[..bytes.len()];
                    old.read_exact(chunk)?;
                    if bytes != chunk {
                        same = false;
                        break;
                    }
                }
                if same {
                    return Ok(());
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    if let Some(data) = data {
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        tmp.write_all(data)?;
        tmp.persist(path)?;
    }
    Ok(())
}

pub(super) fn save(cache: &Path, key: &str, omitted: &Omitted, sparse: &Sparse) -> Result<()> {
    let mut text = String::new();
    if !omitted.is_empty() {
        writeln!(text, "{TAG}")?;
        for (n, kind, why) in omitted {
            writeln!(text, "{n}\t{kind}\t{why}")?;
        }
    }
    update(&cache.with_extension("failed"), Some(text.as_bytes()))?;
    text.clear();
    for (n, kind) in sparse {
        writeln!(text, "{n}\t{kind}")?;
    }
    update(
        &cache.with_extension("sparse"),
        (!text.is_empty()).then_some(text.as_bytes()),
    )?;
    // Only advertise this archive once both outcome files are in place.
    update(
        &cache.with_extension("key"),
        Some(format!("{key}\n").as_bytes()),
    )
}

pub(crate) fn key(value: Option<&str>) -> Result<Option<u64>> {
    let Some(k) = value.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let k = k.trim();
    let unsigned = k.strip_prefix('+').unwrap_or(k);
    let digits = unsigned
        .strip_prefix("0x")
        .or_else(|| unsigned.strip_prefix("0X"))
        .unwrap_or(unsigned);
    // from_str_radix accepts a leading '+'. Reject signs after the prefix.
    ensure!(
        !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid Metal pipeline key"
    );
    Ok(Some(
        u64::from_str_radix(digits, 16).context("Invalid Metal pipeline key")?,
    ))
}

fn index<'a>(path: &Path, keys: impl Iterator<Item = Option<&'a str>>) -> Result<()> {
    let mut data = b"DMPSOIX2\0\0\0\0\0\0\0\0".to_vec();
    let mut complete = true;
    for value in keys {
        if let Some(n) = key(value)?.filter(|&n| n != 0) {
            data.extend_from_slice(&n.to_le_bytes());
        } else {
            complete = false;
        }
    }
    let count = u32::try_from((data.len() - 16) / 8).context("Too many prewarm keys")?;
    data[8..12].copy_from_slice(&u32::from(complete).to_le_bytes());
    data[12..16].copy_from_slice(&count.to_le_bytes());
    update(path, (count != 0).then_some(data.as_slice()))
}

fn unhex(s: &str) -> Result<Vec<u8>> {
    ensure!(
        s.len().is_multiple_of(2) && s.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid prewarm record"
    );
    (0..s.len())
        .step_by(2)
        .map(|i| Ok(u8::from_str_radix(&s[i..i + 2], 16)?))
        .collect()
}

pub(super) fn publish(
    folder: &Path,
    n: usize,
    rows: &[Row],
    omitted: &Omitted,
    sparse: &Sparse,
    members: Option<&str>,
) -> Result<String> {
    let full = format!("batch-{n:02}.keys");
    let path = folder.join(&full);
    index(&path, rows.iter().map(|row| row.1.as_deref()))?;
    let record = path.with_extension("members");
    if omitted.is_empty() && sparse.is_empty() {
        // The planner uses an empty string for a verified existing record.
        match members {
            None => update(&record, None)?,
            Some(hex) if !hex.is_empty() => update(&record, Some(&unhex(hex)?))?,
            _ => {}
        }
        return Ok(full);
    }
    update(&record, None)?;
    let skipped: HashSet<_> = omitted.iter().map(|(n, k, _)| (*n, k.as_str())).collect();
    let fallback: HashSet<_> = sparse.iter().map(|(n, k)| (*n, k.as_str())).collect();
    let positions = positions(rows.iter().map(|r| r.0.as_str()));
    let kept = rows
        .iter()
        .zip(positions)
        .filter_map(|((kind, key, retry), pos)| {
            let id = (pos, kind.as_str());
            if skipped.contains(&id) {
                return None;
            }
            // A missing fallback key must mark the index incomplete. Using the
            // original key here would advertise a descriptor we never compiled.
            Some(if fallback.contains(&id) { retry } else { key }.as_deref())
        });
    let name = format!("kept-{n:02}.keys");
    index(&folder.join(&name), kept)?;
    Ok(name)
}

pub(super) fn process(
    request: Request,
    pipe: Option<&mut crate::pso_compiler::Pipe<'_>>,
) -> Result<Value> {
    match request {
        Request::Schedule { plan } => Ok(plan.schedule(pipe.context("Nested prewarm schedule")?)),
        Request::Positions { kinds } => Ok(json!(
            positions(kinds.iter().map(String::as_str)).collect::<Vec<_>>()
        )),
        Request::Omissions { path } => Ok(json!(record(&path)?.as_deref().and_then(omissions))),
        Request::Sparse { path } => Ok(json!(read_sparse(&path)?)),
        Request::Index { path, size } => {
            Ok(json!(metal_jobs::index(&path, size).unwrap_or_default()))
        }
        Request::Keys { path, keys } => {
            index(&path, keys.iter().map(Option::as_deref))?;
            Ok(Value::Null)
        }
        Request::Write { path, data } => {
            update(&path, Some(&unhex(&data)?))?;
            Ok(Value::Null)
        }
        Request::Reuse { cache, key } => Ok(json!(reuse(&cache, &key)?)),
        Request::Publish {
            cache,
            key,
            compiled,
            n,
            rows,
            omitted,
            sparse,
            members,
        } => {
            if compiled {
                save(&cache, &key, &omitted, &sparse)?;
            }
            let folder = cache.parent().context("Missing prewarm cache folder")?;
            Ok(json!(publish(
                folder,
                n,
                &rows,
                &omitted,
                &sparse,
                members.as_deref()
            )?))
        }
    }
}

// One worker spans the export, so a cache hit never needs a new process.
// A standalone helper can send one request followed by EOF instead.
pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(args.is_empty(), "pso-records reads JSON requests on stdin");
    let mut output = io::stdout().lock();
    let mut input = io::stdin().lock();
    let mut line = String::new();
    while input.read_line(&mut line)? != 0 {
        let request = serde_json::from_str(&line)?;
        line.clear();
        let mut pipe = crate::pso_compiler::Pipe::new(&mut input, &mut output);
        let result = process(request, Some(&mut pipe))?;
        serde_json::to_writer(&mut output, &result)?;
        output.write_all(b"\n")?;
        output.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, symlink};

    #[test]
    fn replay_uses_kind_positions_and_only_compiled_descriptors() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cache = dir.path().join("fixture.mtl4a");
        fs::write(&cache, b"fixture")?;
        let failures = vec![(1, "render".into(), "message\twith tab".into())];
        let sparse = Sparse::from([(1, "render".into()), (0, "compute".into())]);
        save(&cache, "stamp", &failures, &sparse)?;
        assert!(reuse(&cache, "old")?.is_none());
        let (omitted, fallback) = reuse(&cache, "stamp")?.unwrap();
        assert_eq!(omitted, failures);
        assert_eq!(fallback, sparse);
        let mut rows = vec![
            ("render".into(), Some("10".into()), None),
            ("compute".into(), Some("11".into()), Some("ff".into())),
            ("render".into(), Some("12".into()), Some("13".into())),
        ];
        let publish_rows = |rows: &[Row]| {
            publish(dir.path(), 0, rows, &omitted, &fallback, None)
                .map(|name| dir.path().join(name))
        };
        let kept = publish_rows(&rows)?;
        assert_eq!(
            metal_jobs::index(&dir.path().join("batch-00.keys"), 3),
            Some(vec![16, 17, 18])
        );
        assert_eq!(metal_jobs::index(&kept, 2), Some(vec![16, 255]));
        rows[1].2 = None;
        publish_rows(&rows)?;
        let bytes = fs::read(&kept)?;
        assert_eq!(&bytes[..16], b"DMPSOIX2\0\0\0\0\x01\0\0\0");
        assert_eq!(&bytes[16..], &16u64.to_le_bytes());
        rows[0].1 = Some("0".into());
        publish_rows(&rows)?;
        assert!(!kept.exists());
        Ok(())
    }

    #[test]
    fn invalid_keys_and_links_leave_indexes_alone() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("original.keys");
        let link = dir.path().join("link.keys");
        let write = |key: &str| index(&path, std::iter::once(Some(key)));
        write(" +0Xffffffffffffffff ")?;
        let ino = path.metadata()?.ino();
        write("FFFFFFFFFFFFFFFF")?;
        for bad in ["++a", "0x+1", "0X", "-1", "10000000000000000"] {
            assert!(write(bad).is_err());
        }
        symlink(&path, &link)?;
        assert!(update(&link, Some(b"changed")).is_err());
        assert!(update(&link, None).is_err());
        assert!(link.is_symlink());
        assert_eq!(ino, path.metadata()?.ino());
        assert_eq!(metal_jobs::index(&path, 1), Some(vec![u64::MAX]));
        Ok(())
    }

    #[test]
    fn only_tagged_failures_are_reusable() {
        assert_eq!(omissions(""), Some(vec![]));
        assert_eq!(omissions("legacy\terror"), None);
        assert_eq!(omissions(&format!("{TAG}\r\n+1\trx\terr")), None);
        assert_eq!(omissions(&format!("{TAG}\n0\trx")), None);
        assert_eq!(
            omissions(&format!("{TAG}\r\n# note\n01\trx\terr\t1\r")),
            Some(vec![(1, "rx".into(), "err\t1".into())])
        );
        assert_eq!(
            fallbacks("bad\n2\trx\n2\trx\n-1\try"),
            Sparse::from([(2, "rx".into())])
        );
    }
}
