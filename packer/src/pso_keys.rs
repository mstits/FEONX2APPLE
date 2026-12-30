//! Metal archive indices. The runtime looks up a descriptor by the first
//! little-endian word of its SHA-256 digest and reserves zero for empty slots.
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::{Path, PathBuf},
    thread,
};
use tempfile::NamedTempFile;

#[derive(Deserialize)]
struct Request {
    path: Option<PathBuf>,
    batch: Option<Batch>,
    keys: Option<Vec<u64>>,
}

// Keep the constant type. Metal distinguishes a bool from an integer even
// when both values are 1. Order duplicates as Python sorts (index, value).
#[derive(Clone, Copy, Deserialize)]
#[serde(untagged)]
enum Scalar {
    Bool(bool),
    Int(i64),
    UInt(u64),
}

impl Scalar {
    fn value(self) -> i128 {
        match self {
            Self::Bool(v) => v.into(),
            Self::Int(v) => v.into(),
            Self::UInt(v) => v.into(),
        }
    }
}

type Constant = (i128, Scalar);
type Library = (String, HashMap<String, Vec<String>>);

#[derive(Deserialize)]
struct Batch {
    bases: Vec<[String; 4]>,
    computes: Vec<Vec<String>>,
    libraries: HashMap<String, Library>,
    constants: HashMap<String, Constant>,
    sparse: Vec<(char, Vec<String>)>,
    sparse_id: i128,
    pool_id: i128,
}

// Pre-encode the layout common to all render bases once. The host walks
// 31 attributes and eight attachments even when the descriptor is empty.
const RENDER: [u8; 2168] = {
    let mut words = [0_u64; 271];
    let mut at = 0;
    words[at] = 1;
    at += 1;
    let mut n = 0;
    while n < 31 {
        words[at + 4] = 1;
        words[at + 5] = 1;
        at += 6;
        n += 1;
    }
    words[at] = 1;
    words[at + 3] = 1;
    words[at + 4] = 1;
    at += 10;
    let attachment = [263, 16, 2, 19, 19, 5, 19, 19, 5];
    let mut i = 0;
    while i < 8 * attachment.len() {
        words[at + i] = attachment[i % attachment.len()];
        i += 1;
    }
    // Two trailing zero words finish the descriptor.
    assert!(at + i + 2 == words.len());
    let mut bytes = [0; 2168];
    let mut j = 0;
    while j < bytes.len() {
        bytes[j] = words[j / 8].to_le_bytes()[j % 8];
        j += 1;
    }
    bytes
};

fn word(h: &mut Sha256, n: u64) {
    h.update(n.to_le_bytes());
}

fn string(h: &mut Sha256, text: &str) {
    word(h, text.len() as u64);
    h.update(text.as_bytes());
}

impl Batch {
    fn function(
        &self,
        h: &mut Sha256,
        name: &str,
        entry: &str,
        sparse: bool,
        pool: bool,
        scratch: &mut Vec<Constant>,
    ) -> Result<()> {
        let (tag, declarations) = self.libraries.get(name).context("Unknown Metal library")?;
        scratch.clear();
        if let Some(names) = declarations.get(entry) {
            for constant in names {
                let Some(&(idx, value)) = self.constants.get(constant) else {
                    continue;
                };
                scratch.push(match constant.as_str() {
                    "dm_sparse_off" if sparse && idx == self.sparse_id && value.value() == 1 => {
                        (idx, Scalar::Bool(false))
                    }
                    "dm_pool_mark_off" if pool => (self.pool_id, Scalar::Bool(true)),
                    _ => (idx, value),
                });
            }
        }
        if !scratch.is_empty() {
            scratch.sort_by_key(|(idx, val)| (*idx, val.value()));
            word(h, 3);
            word(h, scratch.len() as u64);
            for &(idx, val) in scratch.iter() {
                word(h, idx as u64);
                word(h, if matches!(val, Scalar::Bool(_)) { 1 } else { 3 });
                word(h, u64::from(val.value() as u32));
            }
            string(h, "");
        }
        word(h, 1);
        string(h, tag);
        string(h, entry);
        Ok(())
    }

    fn fill(
        &self,
        start: usize,
        out: &mut [u64],
        sparse: &HashSet<(char, &[String])>,
    ) -> Result<()> {
        let mut scratch = Vec::new();
        for (n, slot) in out.iter_mut().enumerate() {
            let mut h = Sha256::new();
            let index = start + n;
            if let Some(base) = self.bases.get(index) {
                let [vl, ve, fl, fe] = base;
                let sp = !sparse.is_empty() && sparse.contains(&('b', base.as_slice()));
                word(&mut h, b'R'.into());
                self.function(&mut h, vl, ve, sp, false, &mut scratch)?;
                self.function(&mut h, fl, fe, sp, false, &mut scratch)?;
                h.update(RENDER.as_slice());
            } else {
                let compute = &self.computes[index - self.bases.len()];
                ensure!(compute.len() >= 2, "Missing compute library or entry");
                let sp = !sparse.is_empty() && sparse.contains(&('c', compute.as_slice()));
                let pool = compute.get(2).is_some_and(|s| s == "pool_mark_off");
                word(&mut h, b'C'.into());
                self.function(&mut h, &compute[0], &compute[1], sp, pool, &mut scratch)?;
                h.update([0; 72]);
            }
            let digest = h.finalize();
            *slot = u64::from_le_bytes(digest[..8].try_into().unwrap()).max(1);
        }
        Ok(())
    }

    fn build(&self) -> Result<Vec<u64>> {
        let count = self.bases.len() + self.computes.len();
        let mut out = vec![0; count];
        // Keep the kind in the fallback table. Some variant names occur in
        // both render and compute pipelines, and only one can have failed.
        let sparse: HashSet<_> = self
            .sparse
            .iter()
            .map(|(kind, row)| (*kind, row.as_slice()))
            .collect();
        // Each worker writes a disjoint range. Preserve all duplicate
        // pipelines and their original order without a sorting pass.
        let workers = count.div_ceil(512).min(8);
        if workers < 2 {
            self.fill(0, &mut out, &sparse)?;
        } else {
            thread::scope(|scope| -> Result<()> {
                let chunk = count.div_ceil(workers);
                let mut jobs = Vec::with_capacity(workers);
                let sparse = &sparse;
                for (n, portion) in out.chunks_mut(chunk).enumerate() {
                    jobs.push(
                        thread::Builder::new()
                            .spawn_scoped(scope, move || self.fill(n * chunk, portion, sparse))?,
                    );
                }
                for job in jobs {
                    job.join()
                        .map_err(|_| anyhow::anyhow!("Metal index worker panicked"))??;
                }
                Ok(())
            })?;
        }
        Ok(out)
    }
}

fn publish(path: &Path, keys: &[u64]) -> Result<()> {
    let count = u32::try_from(keys.len()).context("Too many Metal pipelines")?;
    let mut data = Vec::with_capacity(16 + keys.len() * 8);
    data.extend_from_slice(b"DMPSOIX3");
    data.extend_from_slice(&1u32.to_le_bytes());
    data.extend_from_slice(&count.to_le_bytes());
    for key in keys {
        data.extend_from_slice(&key.to_le_bytes());
    }
    match path.symlink_metadata() {
        Ok(meta) => {
            ensure!(meta.is_file(), "Expected a regular pipeline index");
            if meta.len() == data.len() as u64 {
                let mut original = File::options()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                    .open(path)?;
                let mut buf = [0u8; 8192];
                let mut equal = true;
                for chunk in data.chunks(buf.len()) {
                    original.read_exact(&mut buf[..chunk.len()])?;
                    if chunk != &buf[..chunk.len()] {
                        equal = false;
                        break;
                    }
                }
                if equal {
                    return Ok(());
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let mut file = NamedTempFile::new_in(path.parent().context("Missing index directory")?)?;
    file.write_all(&data)?;
    // This is a regenerable cache index. On Darwin, flush the new file
    // before publication without forcing the entire device cache to disk.
    // SAFETY: the temporary file owns the valid descriptor for this call.
    if unsafe { libc::fsync(file.as_file().as_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    file.persist(path)?;
    Ok(())
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(args.is_empty(), "Expected pipeline index data on stdin");
    let data = io::read_to_string(io::stdin().lock())?;
    let input: Request = serde_json::from_str(&data)?;
    drop(data);
    let keys = match (input.batch, input.keys) {
        (Some(batch), None) => batch.build()?,
        (None, Some(keys)) if input.path.is_some() => keys,
        _ => bail!("Expected Metal pipeline data or a complete output index"),
    };
    if let Some(path) = input.path {
        publish(&path, &keys)?;
        println!("null");
    } else {
        serde_json::to_writer(io::stdout().lock(), &keys)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn constant_types_and_pipeline_order() -> Result<()> {
        // Tiny synthetic descriptors checked against the pinned PSO writer.
        let mut batch: Batch = serde_json::from_value(json!({
            "bases":[["foo","abc","bar","xyz"]],
            "computes":[["foo","abc"]],
            "libraries":{"foo":["abc",{"abc":["y","x"]}],"bar":["",{}]},
            "constants":{"x":[16,true],"y":[22,true]},
            "sparse":[],"sparse_id":12,"pool_id":11,
        }))?;
        assert_eq!(batch.build()?, [8862783963364168716, 374363653179619600]);
        batch.constants.insert("x".into(), (16, Scalar::Int(1)));
        assert_eq!(batch.build()?, [14617314913322073009, 3498987519558665319]);
        // An integer specialization is a 32-bit word, sign ignored.
        batch.constants.insert("x".into(), (16, Scalar::Int(-1)));
        let expected = [8567121645729218488, 1581573792888105299];
        assert_eq!(batch.build()?, expected);
        batch.bases.resize(2049, batch.bases[0].clone());
        batch.computes.resize(2048, batch.computes[0].clone());
        let all = batch.build()?;
        assert_eq!(&all[..2049], &[expected[0]; 2049]);
        assert_eq!(&all[2049..], &[expected[1]; 2048]);
        Ok(())
    }
}
