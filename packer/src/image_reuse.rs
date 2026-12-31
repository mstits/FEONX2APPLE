//! Build seeds identify a clear DMROMFS1 image by its header and index.
//! The guest payload and optional Metal trailer can span many gigabytes.
//! Neither contributes to DMROMFSID1, so only read the index and fixed headers.
use crate::{dump, dump_tree::open, extraction::identity, shaders::romfs};
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use std::{
    borrow::Cow,
    os::unix::fs::{FileExt, MetadataExt},
    path::{Path, PathBuf},
    sync::LazyLock,
};

// Python str.isalnum accepts Unicode letters and numbers. Preserve the
// seed format's four punctuation characters, with '-' for absent fields.
fn token(value: &str) -> Cow<'_, str> {
    static OTHER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}._+\-]").unwrap());
    if value.is_empty() {
        Cow::Borrowed("-")
    } else if value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
    {
        Cow::Borrowed(value)
    } else {
        OTHER.replace_all(value, "_")
    }
}

// This format applies FNV-1a to little-endian *words*. Only the final
// partial word of the index is zero-padded.
fn mix(mut value: u64, bytes: &[u8]) -> u64 {
    let (words, tail) = bytes.as_chunks::<8>();
    for word in words {
        value = (value ^ u64::from_le_bytes(*word)).wrapping_mul(0x100000001b3);
    }
    if !tail.is_empty() {
        let mut end = [0; 8];
        end[..tail.len()].copy_from_slice(tail);
        value = (value ^ u64::from_le_bytes(end)).wrapping_mul(0x100000001b3);
    }
    value
}

fn index(path: &Path) -> Result<(u64, u64)> {
    let absolute = std::path::absolute(path)?;
    let path = dump::folder(absolute.parent().context("Missing image folder")?)?
        .join(absolute.file_name().context("Missing image name")?);
    let stamp = identity(&path)?;
    let (file, meta) = open(&path, false)?;
    ensure!(
        meta.ino() == stamp[0] && meta.len() == stamp[1],
        "Image changed"
    );
    let mut head = [0; 32];
    file.read_exact_at(&mut head, 0)
        .context("Incomplete image header")?;
    let mut offset = u64::from_le_bytes(head[8..16].try_into()?);
    let size = u64::from_le_bytes(head[16..24].try_into()?);
    let end = offset.checked_add(size).context("Image index overflow")?;
    ensure!(
        &head[..8] == b"DMROMFS1" && offset >= 32 && end <= meta.len(),
        "Invalid image header"
    );
    if end < meta.len() {
        ensure!(meta.len() - end >= 64, "Truncated Metal trailer");
        let at = meta.len() - 64;
        let mut footer = [0; 64];
        file.read_exact_at(&mut footer, at)?;
        ensure!(
            romfs::valid_trailer(&footer, end, at) && footer[40..].is_ascii(),
            "Invalid Metal trailer"
        );
    }
    let mut hash = mix(0xcbf29ce484222325, &head);
    let mut buf = vec![0; size.min(1 << 20) as usize];
    while offset < end {
        let n = (end - offset).min(buf.len() as u64) as usize;
        file.read_exact_at(&mut buf[..n], offset)?;
        hash = mix(hash, &buf[..n]);
        offset += n as u64;
    }
    ensure!(
        identity(&path)? == stamp,
        "Image changed while reading its index"
    );
    Ok((end, hash))
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let [path, fields] = args else {
        bail!("Expected an image and seed labels")
    };
    let [title, version, build]: [String; 3] =
        serde_json::from_str(fields.to_str().context("Invalid seed labels")?)?;
    let (size, hash) = index(path)?;
    println!(
        "DMROMFSID1 title={} version={} build={} size={size} index={hash:016x}",
        token(&title),
        token(&version),
        token(&build)
    );
    Ok(())
}
