// SPDX-License-Identifier: MIT
//! The offline archive identity includes each distinct original library,
//! ordered by its UTF-8 stem. Stream image ranges from one validated index
//! and keep a single read buffer per worker, including for loose libraries.
use crate::{
    check_formats::MAX_INDEX,
    image_index::{Image, MAGIC},
    pso_compiler::Pipe,
    pso_planner::regular,
    shader_keys::{digest, hex},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize, de::IgnoredAny};
use sha2::{Digest, Sha256};
use std::{
    io::{self, BufWriter},
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    thread,
};

type Hash = [u8; 32];

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Table,
    Read,
    Cached,
}

#[derive(Deserialize)]
struct Request {
    op: Operation,
    root: PathBuf,
    bases: Vec<(String, IgnoredAny, String, IgnoredAny)>,
    computes: Vec<Vec<String>>,
}

impl Request {
    fn names(&self) -> Result<Vec<&str>> {
        let mut names = Vec::with_capacity(self.bases.len() * 2 + self.computes.len());
        for (v, _, f, _) in &self.bases {
            names.extend([v.as_str(), f.as_str()]);
        }
        for row in &self.computes {
            names.push(row.first().context("Missing compute library")?.as_str());
        }
        // Compare stems before appending the extension. Punctuation after
        // a common prefix can change the order of complete filenames.
        names.sort_unstable();
        names.dedup();
        Ok(names)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Failure {
    Missing(String),
    Directory(PathBuf),
    Os(i32, PathBuf),
    Invalid(String),
}

fn os_error(path: &Path, err: io::Error) -> Failure {
    let code = err.raw_os_error().unwrap_or_else(|| {
        if path.is_dir() {
            libc::EISDIR
        } else {
            libc::EIO
        }
    });
    Failure::Os(code, path.to_owned())
}

fn open_image(root: &Path) -> Result<Option<Image>> {
    if !root
        .extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("img"))
        || !root.is_file()
    {
        return Ok(None);
    }
    let file = regular(root)?;
    let mut magic = [0; 8];
    if file.read_at(&mut magic, 0)? != magic.len() || &magic != MAGIC {
        return Ok(None);
    }
    Ok(Some(Image::from_file(file, root, MAX_INDEX)?))
}

fn read_one(
    root: &Path,
    image: Option<&Image>,
    name: &str,
    buf: &mut [u8],
) -> Result<Hash, Failure> {
    if name.contains(['/', '\\', '\0']) {
        return Err(Failure::Invalid("Invalid shader file name".into()));
    }
    let file = format!("{name}.metallib");
    let Some(image) = image else {
        let path = root.join(file);
        return digest(&path, buf)
            .map(Into::into)
            .map_err(|e| os_error(&path, e));
    };
    let dir = image.entry(0);
    let mut lo = dir.start as usize;
    let end = lo + dir.size as usize;
    let mut hi = end;
    while lo < hi {
        let mid = (lo + hi) / 2;
        if image.entry(mid).name < file.as_bytes() {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo == end || image.entry(lo).name != file.as_bytes() {
        return Err(Failure::Missing(file));
    }
    let entry = image.entry(lo);
    if entry.directory {
        return Err(Failure::Directory(root.join(file)));
    }

    let mut hash = Sha256::new();
    let mut offset = 0;
    while offset < entry.size {
        let n = (entry.size - offset).min(buf.len() as u64) as usize;
        image
            .file
            .read_exact_at(&mut buf[..n], entry.start + offset)
            .map_err(|e| os_error(&root.join(&file), e))?;
        hash.update(&buf[..n]);
        offset += n as u64;
    }
    Ok(hash.finalize().into())
}

fn read_all(root: &Path, names: &[&str]) -> Result<Vec<Hash>, Failure> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let image = open_image(root).map_err(|e| Failure::Invalid(e.to_string()))?;
    let read = |group: &[&str]| {
        let mut buf = vec![0; 1 << 20];
        group
            .iter()
            .map(|name| read_one(root, image.as_ref(), name, &mut buf))
            .collect::<Result<Vec<_>, _>>()
    };
    if names.len() == 1 {
        return read(names);
    }
    // Adjacent names tend to share nearby image offsets. Join the ranges
    // in input order, including which missing library the caller sees first.
    thread::scope(|scope| {
        let n = names.len();
        let workers = n.min(8);
        let mut jobs = Vec::with_capacity(workers);
        for i in 0..workers {
            let group = &names[i * n / workers..(i + 1) * n / workers];
            jobs.push(
                thread::Builder::new()
                    .spawn_scoped(scope, move || read(group))
                    .map_err(|e| Failure::Invalid(e.to_string()))?,
            );
        }
        let mut hashes = Vec::with_capacity(n);
        for job in jobs {
            hashes.extend(
                job.join()
                    .map_err(|_| Failure::Invalid("Metal digest worker failed".into()))??,
            );
        }
        Ok(hashes)
    })
}

fn append(archive: &mut Sha256, name: &str, bytes: &[u8]) {
    archive.update(name.as_bytes());
    archive.update([0]);
    archive.update(bytes);
}

fn cached(pipe: &mut Pipe<'_>, names: &[&str]) -> Result<String> {
    let mut archive = Sha256::new();
    let mut bytes = Vec::with_capacity(32);
    // A compile worker receives a view of the full build's digest map.
    // Request only the selected stems and bound the size of each reply.
    for group in names.chunks(8192) {
        let encoded: Vec<String> = pipe.call(("cached", group))?;
        ensure!(
            group.len() == encoded.len(),
            "Incomplete Metal digest table"
        );
        for (name, value) in group.iter().zip(encoded) {
            bytes.clear();
            let (pairs, tail) = value.as_bytes().as_chunks::<2>();
            ensure!(
                tail.is_empty() && value.bytes().all(|byte| byte.is_ascii_hexdigit()),
                "Invalid Metal library digest"
            );
            for pair in pairs {
                bytes.push(u8::from_str_radix(str::from_utf8(pair)?, 16)?);
            }
            append(&mut archive, name, &bytes);
        }
    }
    Ok(hex(&archive.finalize()))
}

fn session(pipe: &mut Pipe<'_>) -> Result<()> {
    let request: Request = pipe.read()?;
    let names = request.names()?;
    if let Operation::Cached = request.op {
        let combined = cached(pipe, &names)?;
        return pipe.send(("done", (), combined));
    }
    let hashes = match read_all(&request.root, &names) {
        Ok(hashes) => hashes,
        Err(error) => return pipe.send(("done", error, ())),
    };
    let rows = names.into_iter().zip(hashes);
    if let Operation::Table = request.op {
        let table: Vec<_> = rows.map(|(name, hash)| (name, hex(&hash))).collect();
        pipe.send(("done", (), table))
    } else {
        let mut archive = Sha256::new();
        for (name, hash) in rows {
            append(&mut archive, name, &hash);
        }
        pipe.send(("done", (), hex(&archive.finalize())))
    }
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(args.is_empty(), "Usage: feo-pack pso-digest");
    let mut out = BufWriter::new(io::stdout().lock());
    session(&mut Pipe::new(&mut io::stdin().lock(), &mut out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_rows_are_ordered_and_require_a_complete_reply() -> Result<()> {
        let request = r#"{"op":"cached","root":"unused","bases":[["v-","x","v","y"]],"computes":[["v","z"]]}"#;
        let run = |reply: &str| {
            let wire = format!("{request}\n{reply}");
            let mut output = Vec::new();
            let result = session(&mut Pipe::new(&mut wire.as_bytes(), &mut output));
            (result, output)
        };
        let lookup = "[\"cached\",[\"v\",\"v-\"]]\n";
        for reply in [
            "",
            "[]\n",
            "[\"ff\"]\n",
            "[\"ab\",\"f\"]\n",
            "[\"+1\",\"02\"]\n",
        ] {
            let (result, output) = run(reply);
            assert!(result.is_err());
            assert_eq!(output, lookup.as_bytes());
        }
        let (result, output) = run("[\"ff\",\"0001\"]\n");
        result?;
        let expected = hex(&Sha256::digest(b"v\0\xffv-\0\x00\x01"));
        assert_eq!(
            String::from_utf8(output)?,
            format!("{lookup}[\"done\",null,\"{expected}\"]\n")
        );
        Ok(())
    }
}
