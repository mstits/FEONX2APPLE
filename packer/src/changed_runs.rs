//! Emit the rewriter's changed-word map from the original text stream and
//! the text prefix of the finished module. Never materialize a per-word set.
use crate::metadata::regular;
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::{self, BufReader, BufWriter, Read, Write},
    ops::Range,
    path::{Path, PathBuf},
};

const PAGE: usize = 4096;
const BLOCK: usize = PAGE * 32;

fn field(input: &mut impl Read) -> Result<usize> {
    let mut b = [0; 4];
    input.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b) as usize)
}

// Inputs arrive in ascending start order. Coalesce changed words, copied
// windows and spin spans even when a span straddles a read boundary.
fn append(out: &mut impl Write, pending: &mut Range<usize>, next: Range<usize>) -> Result<()> {
    if pending.start < pending.end && next.start <= pending.end {
        pending.end = pending.end.max(next.end);
    } else {
        if pending.start < pending.end {
            writeln!(out, "{:#x}\t{:#x}", pending.start, pending.len())?;
        }
        *pending = next;
    }
    Ok(())
}

fn scan(input: &mut impl Read, image: &mut impl Read, out: &mut impl Write) -> Result<()> {
    let size = field(input)?;
    let image_len = field(input)?;
    let ordered_count = field(input)?;
    let span_count = field(input)?;
    ensure!(
        (size..=size.next_multiple_of(4)).contains(&image_len) && ordered_count <= size / 4,
        "Invalid text layout"
    );
    let mut ordered = Vec::new();
    for _ in 0..ordered_count {
        let off = field(input)?;
        ensure!(
            off.is_multiple_of(4) && off + 4 <= size,
            "Invalid ordered word"
        );
        ordered.push(off);
    }
    ordered.sort_unstable();
    let mut spans = Vec::new();
    for _ in 0..span_count {
        let start = field(input)?;
        let end = field(input)?;
        ensure!(
            start.is_multiple_of(4)
                && end.is_multiple_of(4)
                && start <= end
                && end <= size.next_multiple_of(4),
            "Invalid copied text span"
        );
        if start != end {
            spans.push(start..end);
        }
    }
    spans.sort_unstable_by_key(|r| r.start);
    let mut spans = spans.into_iter().peekable();
    let mut pending = 0..0;
    let mut original = vec![0; BLOCK];
    let mut current = vec![0; BLOCK];
    for base in (0..size).step_by(BLOCK) {
        let a = &mut original[..BLOCK.min(size - base)];
        let b = &mut current[..BLOCK.min(image_len - base)];
        input.read_exact(a)?;
        image.read_exact(b)?;
        for (page, (before, after)) in a.chunks(PAGE).zip(b.chunks(PAGE)).enumerate() {
            if before == after {
                continue;
            }
            for (word, (old, new)) in before.chunks(4).zip(after.chunks(4)).enumerate() {
                if old == new {
                    continue;
                }
                let offset = base + page * PAGE + word * 4;
                // An ordering-only change is omitted unless a copied span
                // explicitly includes this instruction.
                if let (Ok(old), Ok(new)) = (old.try_into(), new.try_into())
                    && (u32::from_le_bytes(old) | 0x8000) == u32::from_le_bytes(new)
                    && ordered.binary_search(&offset).is_ok()
                {
                    continue;
                }
                while let Some(range) = spans.next_if(|r| r.start <= offset) {
                    append(out, &mut pending, range)?;
                }
                append(out, &mut pending, offset..offset + 4)?;
            }
        }
    }
    ensure!(
        input.read(&mut [0])? == 0,
        "Unexpected trailing changed-map data"
    );
    for range in spans {
        append(out, &mut pending, range)?;
    }
    if pending.start < pending.end {
        writeln!(out, "{:#x}\t{:#x}", pending.start, pending.len())?;
    }
    Ok(())
}

fn publish(path: &Path, build: &str, input: &mut impl Read) -> Result<()> {
    ensure!(
        build.len() == 32 && build.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid module build ID"
    );
    let stem = path
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|s| s.strip_suffix(".patched.bin"))
        .filter(|s| !s.is_empty())
        .context("Expected a patched module")?;
    let dest = path.with_file_name(format!("{stem}.changed.tsv"));
    match fs::symlink_metadata(&dest) {
        Ok(meta) => ensure!(meta.is_file(), "Invalid changed map destination"),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    let mut image = regular(path)?;
    let tmp = tempfile::NamedTempFile::new_in(path.parent().context("Missing module directory")?)?;
    {
        let mut out = BufWriter::new(tmp.as_file());
        writeln!(out, "# BUILD_ID\t{build}")?;
        scan(input, &mut image, &mut out)?;
        out.flush()?;
    }
    tmp.persist(dest)?;
    Ok(())
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let [path, build] = args else {
        anyhow::bail!("Expected changed-runs MODULE.patched.bin BUILD_ID");
    };
    publish(
        path,
        build.to_str().context("Invalid build ID")?,
        &mut BufReader::new(io::stdin().lock()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn merges_copied_ranges_and_excludes_only_ordering() -> Result<()> {
        let fields = [24_u32, 24, 3, 3, 20, 0, 8, 16, 20, 4, 12, 4, 8];
        let mut request: Vec<_> = fields.into_iter().flat_map(u32::to_le_bytes).collect();
        request.extend([0; 24]);
        let words = [0x8000_u32, 1, 0x8000, 0, 0, 0x8001];
        let image: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let mut out = Vec::new();
        scan(&mut request.as_slice(), &mut image.as_slice(), &mut out)?;
        assert_eq!(out, b"0x4\t0x8\n0x10\t0x8\n");
        Ok(())
    }

    #[test]
    fn incomplete_or_redirected_maps_are_never_published() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let image = dir.path().join("one.patched.bin");
        let map = dir.path().join("one.changed.tsv");
        let id = "0".repeat(32);
        fs::write(&image, [0; 4])?;
        fs::write(&map, b"prior")?;
        let mut request: Vec<_> = [4_u32, 4, 0, 0, 1]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        for end in 0..request.len() {
            assert!(publish(&image, &id, &mut &request[..end]).is_err());
        }
        request.push(9);
        assert!(publish(&image, &id, &mut request.as_slice()).is_err());
        assert_eq!(fs::read(&map)?, b"prior");
        fs::remove_file(&map)?;
        symlink(&image, &map)?;
        request.pop();
        assert!(publish(&image, &id, &mut request.as_slice()).is_err());
        assert_eq!(fs::read(&image)?, [0; 4]);
        Ok(())
    }
}
