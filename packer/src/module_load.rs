//! Decode the three segments of an unencrypted NSO or NRO for the Mac
//! rewriter. File and memory offsets have different alignment rules. Check
//! the entire layout before allocating a segment or forwarding any metadata.
use crate::metadata::regular;
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Write},
    os::unix::fs::FileExt,
    path::PathBuf,
};

const NAMES: [&str; 3] = ["text", "ro", "data"];
const PAGE: usize = 4096;
const RATIO: usize = 255;
const NSO_ZBIC: usize = 1 << 7;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Encoding {
    #[default]
    Raw,
    Lz4,
    Zbic,
}

#[derive(Clone, Copy, Default)]
struct Segment {
    file: usize,
    memory: usize,
    size: usize,
    stored: usize,
    encoding: Encoding,
    digest: Option<[u8; 32]>,
}
struct Layout {
    segments: [Segment; 3],
    build_id: [u8; 32],
    bss: usize,
}

// The target is arm64. Sums of two unsigned 32-bit fields fit in usize.
fn layout(header: &[u8; 256], len: usize) -> Result<Layout> {
    let word = |offset: usize| -> usize {
        u32::from_le_bytes(header[offset..offset + 4].try_into().unwrap()) as usize
    };
    let mut segments = [Segment::default(); 3];
    let bss;
    if header.starts_with(b"NSO0") {
        ensure!(len >= 256, "the NSO header is cut short ({len} bytes)");
        bss = word(0x3c);
        let flags = word(0xc);
        for (i, segment) in segments.iter_mut().enumerate() {
            let base = 0x10 + 16 * i;
            let file = word(base);
            let memory = word(base + 4);
            let size = word(base + 8);
            let encoding = match (flags & (1 << i) != 0, flags & NSO_ZBIC != 0) {
                (false, _) => Encoding::Raw,
                (true, false) => Encoding::Lz4,
                (true, true) => Encoding::Zbic,
            };
            let stored = if encoding == Encoding::Raw {
                size
            } else {
                word(0x60 + 4 * i)
            };
            let name = NAMES[i];
            ensure!(
                memory.is_multiple_of(PAGE),
                "{name} segment is at {memory:#x}, not on a page"
            );
            ensure!(
                size <= i32::MAX as usize,
                "{name} segment claims {size:#x} bytes, more than Horizon loads"
            );
            ensure!(
                file + stored <= len,
                "{name} segment is stored at {file:#x}..{:#x}, past the end of the file ({len:#x} bytes): the file is cut short or damaged",
                file + stored
            );
            ensure!(
                stored <= size,
                "{name} segment is stored compressed in {stored:#x} bytes, more than its {size:#x}"
            );
            ensure!(
                encoding != Encoding::Lz4 || size <= stored * RATIO,
                "{name} segment claims {size:#x} bytes from {stored:#x} stored, more than LZ4 can produce"
            );
            let offset = 0xa0 + 32 * i;
            let digest = (flags & (1 << (3 + i)) != 0)
                .then(|| header[offset..offset + 32].try_into().unwrap());
            *segment = Segment {
                file,
                memory,
                size,
                stored,
                encoding,
                digest,
            };
        }
        ensure!(
            segments[0].memory == 0,
            "text segment is at {:#x}, not at 0",
            segments[0].memory
        );
        for i in 1..3 {
            let last = segments[i - 1];
            ensure!(
                segments[i].memory >= last.memory + last.size,
                "{} segment at {:#x} overlaps the {} segment before it",
                NAMES[i],
                segments[i].memory,
                NAMES[i - 1]
            );
        }
    } else if &header[0x10..0x14] == b"NRO0" {
        ensure!(len >= 128, "the NRO header is cut short ({len} bytes)");
        ensure!(
            word(0x1c) & 2 == 0,
            "a compressed NRO (system 23.0.0+), which this loader does not decode yet"
        );
        bss = word(0x38);
        let total = word(0x18);
        let mut end = 0;
        for (i, segment) in segments.iter_mut().enumerate() {
            let file = word(0x20 + 8 * i);
            let size = word(0x24 + 8 * i);
            ensure!(
                size.is_multiple_of(PAGE) && file == end,
                "{} segment {file:#x}..{:#x} is not whole pages right after the one before it (at {end:#x})",
                NAMES[i],
                file + size
            );
            *segment = Segment {
                file,
                memory: file,
                size,
                stored: size,
                ..Segment::default()
            };
            end += size;
        }
        ensure!(
            end == total,
            "the segments end at {end:#x}, not at the module's size {total:#x}"
        );
        ensure!(
            total <= len,
            "the module is {total:#x} bytes, the file {len:#x}: the file is cut short or damaged"
        );
    } else {
        bail!("not an NSO or NRO");
    }
    let end = segments[2].memory + segments[2].size;
    ensure!(
        end <= len.saturating_mul(RATIO),
        "the segments span {end:#x} bytes, more than a file of {len:#x} bytes can fill (a gap of zeros between them)"
    );
    Ok(Layout {
        segments,
        build_id: header[0x40..0x60].try_into()?,
        bss,
    })
}

// lz4_flex accepts matches ending inside the reserved tail. The loader
// requires a final literal sequence of at least five bytes after a match,
// and the last match must start at least twelve bytes before the end.
// Walk sequence lengths without materializing the decoded image.
fn valid_lz4_end(mut src: &[u8], size: usize) -> bool {
    fn length(src: &mut &[u8], base: usize) -> Option<usize> {
        let mut n = base;
        if n == 15 {
            loop {
                let (&byte, rest) = src.split_first()?;
                *src = rest;
                n += usize::from(byte);
                if byte != 255 {
                    break;
                }
            }
        }
        Some(n)
    }
    let mut produced = 0;
    loop {
        let Some((&token, rest)) = src.split_first() else {
            return false;
        };
        src = rest;
        let Some(literals) = length(&mut src, usize::from(token >> 4)) else {
            return false;
        };
        if literals >= src.len() {
            return literals == src.len() && (produced == 0 || literals >= 5);
        }
        produced += literals;
        src = &src[literals..];
        if src.len() < 8 || produced + 12 > size {
            return false;
        }
        src = &src[2..];
        let Some(extra) = length(&mut src, usize::from(token & 15)) else {
            return false;
        };
        produced += extra + 4;
        if produced + 5 > size {
            return false;
        }
    }
}

// Reuse the same input buffer across the three segments. Ordinary NROs
// stream with bounded storage. A raw LZ4 block needs its full history.
fn stream(file: &File, out: &mut impl Write) -> Result<()> {
    let before = file.metadata()?;
    let len = before.len() as usize;
    let mut header = [0; 256];
    file.read_exact_at(&mut header[..len.min(256)], 0)?;
    let info = layout(&header, len)?;

    // The optional ZBIC codec is a native Python extension. Only those
    // segments cross encoded and need their digest checked by the adapter.
    let rows = info.segments.map(|s| {
        let external = (s.encoding == Encoding::Zbic).then_some((s.stored, s.digest));
        (s.memory, s.size, external)
    });
    serde_json::to_writer(&mut *out, &(info.bss, info.build_id, rows))?;
    out.write_all(b"\n")?;
    let mut input = Vec::new();
    for (name, s) in NAMES.into_iter().zip(info.segments) {
        let mut hash = s
            .digest
            .filter(|_| s.encoding != Encoding::Zbic)
            .map(|_| Sha256::new());
        let mut send = |block: &[u8]| -> Result<()> {
            if let Some(hasher) = &mut hash {
                hasher.update(block);
            }
            out.write_all(block)?;
            Ok(())
        };
        if s.encoding == Encoding::Lz4 && s.size != 0 {
            input.resize(s.stored, 0);
            file.read_exact_at(&mut input, s.file as u64)?;
            ensure!(
                valid_lz4_end(&input, s.size),
                "{name} segment does not decompress (invalid LZ4 block)"
            );
            let mut plain = vec![0; s.size];
            let got = lz4_flex::block::decompress_into(&input, &mut plain).with_context(|| {
                format!("{name} segment does not decompress (invalid LZ4 block)")
            })?;
            ensure!(
                got == s.size,
                "{name} segment decompresses to {got:#x} bytes, not the {:#x} of the header: the file is damaged",
                s.size
            );
            send(&plain)?;
        } else if s.stored != 0 {
            input.resize(s.stored.min(256 << 10), 0);
            for at in (0..s.stored).step_by(input.len()) {
                let n = input.len().min(s.stored - at);
                file.read_exact_at(&mut input[..n], (s.file + at) as u64)?;
                send(&input[..n])?;
            }
        }
        if let (Some(hash), Some(expected)) = (hash, s.digest) {
            ensure!(
                hash.finalize()[..] == expected,
                "{name} segment does not match its SHA-256 in the header: the file is damaged"
            );
        }
    }
    let after = file.metadata()?;
    ensure!(
        after.len() == before.len() && after.modified()? == before.modified()?,
        "module changed while loading"
    );
    out.flush()?;
    Ok(())
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let [path] = args else {
        bail!("Expected module-load PATH")
    };
    let file = regular(path)?;
    stream(&file, &mut io::stdout().lock()).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_bad_layouts_before_writing_the_descriptor() -> Result<()> {
        let mut header = [0u8; 256];
        header[..4].copy_from_slice(b"NSO0");
        for (at, value) in [(0x18, u32::MAX), (0x24, 5), (0x34, 1 << 30), (0x30, 0x101)] {
            let mut bad = header;
            bad[at..at + 4].copy_from_slice(&value.to_le_bytes());
            let mut file = tempfile::tempfile()?;
            file.write_all(&bad)?;
            let mut out = Vec::new();
            assert!(stream(&file, &mut out).is_err() && out.is_empty());
        }
        Ok(())
    }
}
