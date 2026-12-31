// SPDX-License-Identifier: MIT
//! Structural NUP v1 preflight. Read the header and index only. A split
//! container may consist of updates or add-ons alone, so matching programs
//! and checking the individual payloads remain the packer's responsibility.
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::File,
    io::{Error, ErrorKind, Result},
    ops::Range,
    os::unix::fs::{FileExt, OpenOptionsExt},
    path::Path,
};

const HEADER: usize = 0x80;
const TOC: usize = 0x30;
const PACKAGE: usize = 0x40;
const DIRECTORY: usize = 0x18;
const FILE: usize = 0x50;
const NO_DIR: u32 = u32::MAX;
// Limit index memory independently of the size of the game data.
const MAX_INDEX: u64 = 512 << 20;

fn invalid(reason: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Error {
    Error::new(ErrorKind::InvalidData, reason)
}

// Container names are bytes. Keep diagnostics unambiguous and bounded even
// for a damaged string pool or a component containing control characters.
fn label(bytes: &[u8]) -> String {
    let prefix = &bytes[..bytes.len().min(1024)];
    let quote = if prefix.contains(&b'\'') && !prefix.contains(&b'"') {
        b'"'
    } else {
        b'\''
    };
    let mut out = String::from("b");
    out.push(quote as char);
    for &b in prefix {
        if b != quote && matches!(b, b'\'' | b'"') {
            out.push(b as char);
        } else {
            out.extend(b.escape_ascii().map(char::from));
        }
    }
    if prefix.len() != bytes.len() {
        out.push('…');
    }
    out.push(quote as char);
    out
}

// These offsets always address fixed-width records, established before use.
pub(super) fn word(record: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(record[offset..offset + 4].try_into().unwrap())
}
pub(super) fn wide(record: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(record[offset..offset + 8].try_into().unwrap())
}

pub(super) fn records<'a, const N: usize>(
    data: &mut &'a [u8],
    count: u64,
) -> Result<&'a [[u8; N]]> {
    let (rows, _) = data.as_chunks::<N>();
    if count > rows.len() as u64 {
        return Err(invalid("malformed table of contents"));
    }
    let count = count as usize;
    *data = &data[N * count..];
    Ok(&rows[..count])
}

fn within(region: &Range<u64>, offset: u64, length: u64) -> bool {
    offset >= region.start && offset <= region.end && length <= region.end - offset
}

pub(super) fn name<'a>(row: &[u8], pool: &'a [u8]) -> Result<&'a [u8]> {
    let offset = word(row, 0) as usize;
    let length = word(row, 4) as usize;
    pool.get(offset..)
        .and_then(|s| s.get(..length))
        .ok_or_else(|| invalid("name out of bounds"))
}

fn check_tree(
    dirs: &[[u8; DIRECTORY]],
    files: &[[u8; FILE]],
    slots: &[[u8; 4]],
    pool: &[u8],
    mut budget: usize,
) -> Result<()> {
    // Even unused slots must be valid indices. Padding can reference the
    // unnamed root, so validate component names only on real child edges.
    for slot in slots {
        if u32::from_le_bytes(*slot) as usize >= dirs.len() + files.len() {
            return Err(invalid(format!(
                "child {} out of bounds",
                u32::from_le_bytes(*slot)
            )));
        }
    }
    let mut invalid_name = None;
    for dir in dirs {
        let folder = name(dir, pool)?;
        let first = word(dir, 8) as usize;
        let count = word(dir, 12) as usize;
        let children = slots
            .get(first..first + count)
            .ok_or_else(|| invalid(format!("folder {} out of bounds", label(folder))))?;
        // Within one folder each name must resolve to exactly one child.
        // Reject file/directory collisions too. Different layers may still
        // replace one another. Keep only one folder's labels during validation.
        let mut labels = HashSet::new();
        for slot in children {
            let child = u32::from_le_bytes(*slot) as usize;
            let label = if child < dirs.len() {
                name(&dirs[child], pool)?
            } else {
                name(&files[child - dirs.len()], pool)?
            };
            budget = budget
                .checked_sub(1 + label.len())
                .ok_or_else(|| invalid("Excessive NUP folder references"))?;
            if matches!(label, b"" | b"." | b"..") || label.iter().any(|&b| b == 0 || b == b'/') {
                // A cycle through an unnamed root should be reported as a cycle.
                let reason = if child < dirs.len() {
                    "invalid folder name"
                } else {
                    "invalid file name"
                };
                invalid_name.get_or_insert((reason, label));
            }
            if count > 1 && !labels.insert(label) {
                return Err(invalid("Duplicate NUP child name"));
            }
        }
    }
    // Iterative DFS keeps deeply nested folders off the call stack. Bound
    // repeated scans of overlapping child lists or shared string ranges.
    let mut state = vec![0u8; dirs.len()];
    let mut stack = Vec::new();
    for start in 0..dirs.len() {
        if state[start] != 0 {
            continue;
        }
        state[start] = 1;
        stack.push((start as u32, 0u32));
        while let Some((index, next)) = stack.last_mut() {
            let parent = *index as usize;
            let dir = &dirs[parent];
            if *next == word(dir, 12) {
                state[parent] = 2;
                stack.pop();
                continue;
            }
            let slot = word(dir, 8) as usize + *next as usize;
            *next += 1;
            let child = u32::from_le_bytes(slots[slot]) as usize;
            if child < dirs.len() {
                match state[child] {
                    1 => {
                        return Err(invalid(format!(
                            "folder {} (index {child}) contains itself (damaged file)",
                            label(name(&dirs[child], pool)?)
                        )));
                    }
                    0 => {
                        state[child] = 1;
                        stack.push((child as u32, 0));
                    }
                    _ => {}
                }
            }
        }
    }
    if let Some((reason, bytes)) = invalid_name {
        return Err(invalid(format!("{reason} {}", label(bytes))));
    }
    Ok(())
}

fn inventory(toc: &[u8], package_count: u32, metadata: Range<u64>, data: Range<u64>) -> Result<()> {
    let Some((head, mut body)) = toc.split_at_checked(TOC) else {
        return Err(invalid("Short NUP table of contents"));
    };
    if &head[..4] != b"TOC\x01" || package_count == 0 || word(head, 4) != package_count {
        return Err(invalid("malformed table of contents"));
    }
    let packages = records::<PACKAGE>(&mut body, package_count.into())?;
    let dirs = records::<DIRECTORY>(&mut body, wide(head, 8))?;
    let files = records::<FILE>(&mut body, wide(head, 16))?;
    let offset = wide(head, 24);
    let length = wide(head, 32);
    let end = toc.len() as u64;
    let start = end - body.len() as u64;
    if !within(&(start..end), offset, length) || !(offset - start).is_multiple_of(4) {
        return Err(invalid("malformed table of contents"));
    }
    let slots = records::<4>(&mut body, (offset - start) / 4)?;
    let pool = &body[..length as usize];

    for (i, package) in packages.iter().enumerate() {
        let valid_dir = |id: u32| id == NO_DIR || (id as usize) < dirs.len();
        if package[24] > 4 {
            return Err(invalid(format!(
                "package {i} of unknown kind {}",
                package[24]
            )));
        }
        if package[25] & !1 != 0 || package[26..32] != [0; 6] {
            return Err(invalid(format!(
                "package {i} has reserved fields or flags set"
            )));
        }
        let size = word(package, 40);
        if word(package, 8) as usize >= dirs.len()
            || !valid_dir(word(package, 12))
            || !valid_dir(word(package, 16))
            || (size != 0 && !within(&metadata, wide(package, 32), size.into()))
        {
            return Err(invalid(format!("package {i} out of bounds")));
        }
    }
    for file in files {
        let filename = name(file, pool)?;
        let size = wide(file, 8);
        let offset = wide(file, 16);
        let stored = wide(file, 24);
        let codec = file[64];
        if codec > 2 || file[65] != 0 {
            return Err(invalid(format!(
                "file {} uses unsupported codec {codec} or codec flags {:#x}",
                label(filename),
                file[65]
            )));
        }
        if size == 0 {
            if offset != 0 || stored != 0 || codec != 0 {
                return Err(invalid(format!("empty file {} with data", label(filename))));
            }
        } else if !offset.is_multiple_of(16)
            || stored == 0
            || !within(&data, offset, stored)
            || (codec == 0 && stored != size)
        {
            return Err(invalid(format!("file {} out of bounds", label(filename))));
        }
    }
    check_tree(dirs, files, slots, pool, toc.len() * 4)
}

fn grouped(n: u128) -> String {
    let mut text = n.to_string();
    for i in (1..text.len()).rev().skip(2).step_by(3) {
        text.insert(i, ',');
    }
    text
}

pub(super) fn open(path: &Path) -> Result<(File, Vec<u8>, [u8; HEADER])> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let stat = file.metadata()?;
    let length = stat.len();
    if !stat.is_file() {
        return Err(invalid("Expected a regular NUP file"));
    }
    if length == 0 {
        return Err(invalid("empty file"));
    }
    if length < HEADER as u64 {
        return Err(invalid("not a NUP (too short)"));
    }
    let mut h = [0; HEADER];
    file.read_exact_at(&mut h, 0)?;
    if &h[..3] != b"NUP" {
        return Err(invalid("not a NUP"));
    }
    if h[3] != 1 {
        return Err(Error::new(
            ErrorKind::InvalidData,
            format!("NUP format version {}; this reads version 1", h[3]),
        ));
    }
    let header = u64::from(u16::from_le_bytes([h[4], h[5]]));
    let off = wide(&h, 8);
    let size = wide(&h, 16);
    if header < HEADER as u64 || off < header || word(&h, 76) != 0 {
        return Err(invalid("unsupported NUP header"));
    }
    if off == header && wide(&h, 64) != length {
        return Err(Error::new(
            ErrorKind::InvalidData,
            format!(
                "{} bytes, its header says {} (copied or downloaded partly?)",
                grouped(length.into()),
                grouped(wide(&h, 64).into())
            ),
        ));
    }
    let end = u128::from(off) + u128::from(size);
    if off != header && end != u128::from(length) {
        return Err(Error::new(
            ErrorKind::InvalidData,
            format!(
                "{} bytes, but its table of contents ends at {} (copied or downloaded partly?)",
                grouped(length.into()),
                grouped(end)
            ),
        ));
    }
    if !within(&(header..length), off, size) || size < TOC as u64 {
        return Err(invalid("Invalid or truncated NUP table of contents"));
    }
    if size > MAX_INDEX {
        return Err(invalid("NUP table of contents exceeds 512 MiB"));
    }
    let (metadata, data) = if off == header {
        let blob = wide(&h, 56);
        if !blob.is_multiple_of(16) || blob < off + size || blob > length {
            return Err(invalid("TOC and data regions overlap"));
        }
        (off + size..length, blob..length)
    } else {
        // Trailing-table producers repurpose both size and blob fields.
        (header..off, header..off)
    };
    let mut toc = Vec::new();
    toc.try_reserve_exact(size as usize).map_err(Error::other)?;
    toc.resize(size as usize, 0);
    file.read_exact_at(&mut toc, off)?;
    if Sha256::digest(&toc)[..] != h[24..56] {
        return Err(invalid(
            "table of contents does not match its SHA-256 (damaged file)",
        ));
    }
    inventory(&toc, word(&h, 72), metadata, data)?;
    Ok((file, toc, h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{DirBuilderExt, symlink},
    };

    fn put32(b: &mut [u8], at: usize, n: u32) {
        b[at..at + 4].copy_from_slice(&n.to_le_bytes());
    }
    fn put64(b: &mut [u8], at: usize, n: u64) {
        b[at..at + 8].copy_from_slice(&n.to_le_bytes());
    }

    const TABLE_LEN: usize = 320;
    const DIRS: usize = TOC + PACKAGE;
    const FILES: usize = DIRS + 2 * DIRECTORY;
    const SLOTS: usize = FILES + FILE;
    const POOL: usize = SLOTS + 12;

    fn seal(b: &mut [u8]) {
        let at = wide(b, 8) as usize;
        let hash = Sha256::digest(&b[at..at + TABLE_LEN]);
        b[24..56].copy_from_slice(&hash);
    }

    // An unnamed root, exefs directory and one synthetic file. Exercise
    // the unused slot padding found in some v1 writers.
    fn fixture(trailing: bool, i: u32) -> Vec<u8> {
        let length = HEADER + TABLE_LEN + 32;
        let at = if trailing { HEADER + 32 } else { HEADER };
        let meta = if trailing { HEADER } else { HEADER + TABLE_LEN };
        let blob = meta + 16;
        let mut b = vec![0; length];
        b[..4].copy_from_slice(b"NUP\x01");
        b[4] = HEADER as u8;
        b[6] = 1;
        put64(&mut b, 8, at as u64);
        put64(&mut b, 16, TABLE_LEN as u64);
        put64(
            &mut b,
            56,
            if trailing { length as u64 } else { blob as u64 },
        );
        put64(&mut b, 64, if trailing { 3 } else { length as u64 });
        put32(&mut b, 72, 1);
        b[meta] = 5;
        put32(&mut b, meta + 4, 8);
        let content = [i as u8; 16];
        b[blob..blob + 16].copy_from_slice(&content);

        let t = &mut b[at..at + TABLE_LEN];
        t[..4].copy_from_slice(b"TOC\x01");
        put32(t, 4, 1);
        put64(t, 8, 2);
        put64(t, 16, 1);
        put64(t, 24, POOL as u64);
        let names = format!("exefsitem{i}");
        put64(t, 32, names.len() as u64);
        t[POOL..POOL + names.len()].copy_from_slice(names.as_bytes());

        put64(t, TOC, 0x0100000000000000 + i as u64);
        put32(t, TOC + 12, 1);
        put32(t, TOC + 16, NO_DIR);
        put32(t, TOC + 20, i);
        t[TOC + 24] = (i % 5) as u8;
        t[TOC + 25] = u8::from(i % 5 == 1);
        put64(t, TOC + 32, meta as u64);
        put32(t, TOC + 40, 16);
        put32(t, DIRS + 12, 1);
        put32(t, DIRS + DIRECTORY + 4, 5);
        put32(t, DIRS + DIRECTORY + 8, 1);
        put32(t, DIRS + DIRECTORY + 12, 1);
        put32(t, FILES, 5);
        put32(t, FILES + 4, names.len() as u32 - 5);
        if !i.is_multiple_of(11) {
            put64(t, FILES + 8, 16);
            put64(t, FILES + 16, blob as u64);
            put64(t, FILES + 24, 16);
            t[FILES + 32..FILES + 64].copy_from_slice(&Sha256::digest(content));
            // Only the extent and codec metadata are tested here.
            t[FILES + 64] = (i % 3) as u8;
        }
        put32(t, SLOTS, 1);
        put32(t, SLOTS + 4, 2);
        seal(&mut b);
        b
    }

    #[test]
    fn front_and_trailing_inventory() -> Result<()> {
        let root = std::env::temp_dir().join(format!("feo-nup-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        struct Cleanup<'a>(&'a Path);
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(self.0);
            }
        }
        let _cleanup = Cleanup(&root);
        let path = root.join("sample.nup");
        let rejects = |data: &[u8]| {
            fs::write(&path, data).unwrap();
            assert!(open(&path).is_err());
        };
        rejects(&[]);
        rejects(&[0; HEADER - 1]);
        assert!(open(&root).is_err());
        let link = root.join("link.nup");
        symlink(&path, &link)?;
        for trailing in [false, true] {
            for i in 0..256 {
                let mut data = fixture(trailing, i);
                fs::write(&path, &data)?;
                open(&path)?;
                assert!(open(&link).is_err());
                let at = wide(&data, 8) as usize;
                data[at + i as usize] ^= 1;
                rejects(&data);
                data[at + i as usize] ^= 1;
                let t = &mut data[at..at + TABLE_LEN];
                match i % 24 {
                    0 => t[3] = 2,
                    1 => put32(t, 4, 2),
                    2 => put64(t, 8, u64::MAX),
                    3 => put64(t, 16, u64::MAX),
                    4 => put64(t, 24, 1),
                    5 => put64(t, 32, u64::MAX),
                    6 => put32(t, TOC + 8, 2),
                    7 => put32(t, TOC + 12, 2),
                    8 => put32(t, TOC + 16, 2),
                    9 => t[TOC + 24] = 5,
                    10 => t[TOC + 25] = 2,
                    11 => t[TOC + 26] = 1,
                    12 => put64(t, TOC + 32, u64::MAX),
                    13 => put32(t, DIRS + 8, u32::MAX),
                    14 => put32(t, FILES, u32::MAX),
                    15 => put64(t, FILES + 16, at as u64),
                    16 => put64(t, FILES + 24, u64::MAX),
                    17 => t[FILES + 64] = 3,
                    18 => t[FILES + 65] = 1,
                    19 => put32(t, SLOTS + 4, 1),
                    20 => put32(t, SLOTS + 4, 3),
                    21 => t[POOL + 2] = b'/',
                    22 => t[POOL + 6] = 0,
                    _ => put64(t, 24, (POOL - 1) as u64),
                }
                seal(&mut data);
                rejects(&data);
            }
            let data = fixture(trailing, 1);
            rejects(&data[..data.len() - 1]);
            for field in [0, 3, 4, 8, 16, 72, 76] {
                let mut corrupt = data.clone();
                corrupt[field] ^= 0x80;
                rejects(&corrupt);
            }
            let mut extended = data;
            extended.push(0);
            rejects(&extended);
        }
        Ok(())
    }
    #[test]
    fn folder_chain_is_iterative() {
        let mut dirs = vec![[0; DIRECTORY]; 50000];
        let mut slots = Vec::new();
        for (i, dir) in dirs.iter_mut().enumerate() {
            put32(dir, 4, 1);
            put32(dir, 8, i as u32);
            put32(dir, 12, 1);
            slots.push((i as u32 + 1).to_le_bytes());
        }
        slots.pop();
        put32(dirs.last_mut().unwrap(), 12, 0);
        check_tree(&dirs, &[], &slots, b"d", 100000).unwrap();
        slots.push(1u32.to_le_bytes());
        put32(dirs.last_mut().unwrap(), 12, 1);
        assert!(check_tree(&dirs, &[], &slots, b"d", 100000).is_err());
    }
}
