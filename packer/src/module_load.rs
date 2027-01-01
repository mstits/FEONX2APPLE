//! Decode the three segments of an unencrypted NSO or NRO for the Mac
//! rewriter. File and memory offsets have different alignment rules. Check
//! the entire layout before allocating a segment or forwarding any metadata.
pub mod build_plan;
mod capture_plan;
pub mod check_formats;
mod driver_addons;
mod driver_app;
mod driver_build;
mod driver_capture;
mod driver_captureplan;
mod driver_chain;
mod driver_cli;
mod driver_compileplan;
mod driver_external;
mod driver_fingerprint;
mod driver_formats;
mod driver_hostplan;
mod driver_layers;
mod driver_lib;
mod driver_local;
mod driver_main;
mod driver_mods;
mod driver_nvn;
mod driver_process;
mod driver_profileplan;
mod driver_progress;
mod driver_regions;
mod driver_reports;
mod driver_romfs;
mod driver_selection;
mod driver_siblings;
mod driver_splitops;
mod driver_stages;
mod driver_survey;
mod driver_ue;
pub mod files;
pub mod fingerprints;
mod frame_plan;
mod image_index;
#[expect(dead_code, reason = "Only the CLI reads language arguments from argv")]
mod languages;
#[expect(dead_code, reason = "Only the CLI reads manifest requests from stdin")]
mod mac_manifest;
mod module_info;
mod msl_trailer;
mod profile_lookup;
pub mod profile_programs;
pub mod profile_writer;
mod regular;
pub mod shader_keys;
#[expect(dead_code, reason = "Only the CLI calls shader_rows::run directly")]
mod shader_rows;
pub mod versions;
use anyhow::{Context, Result, bail, ensure};
use regular::regular;
use sha2::{Digest, Sha256};
use std::{
    ffi::{CStr, OsStr, c_char},
    fs::{File, Metadata},
    os::unix::ffi::OsStrExt,
    os::unix::fs::FileExt,
    panic::catch_unwind,
    path::Path,
    ptr, slice,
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

// Hold the same descriptor across inspection and loading. Python needs
// the checked layout first to allocate its resizable output exactly once.
pub struct Module {
    file: File,
    before: Metadata,
    info: Layout,
}

impl Module {
    fn open(path: &Path, reply: &mut [u8]) -> Result<Self> {
        let file = regular(path)?;
        let before = file.metadata()?;
        let len = before.len() as usize;
        let mut header = [0; 256];
        file.read_exact_at(&mut header[..len.min(256)], 0)?;
        let info = layout(&header, len)?;

        // The optional ZBIC codec runs in a native Python extension. Its
        // stored data fits inside its own segment until decoded in place.
        let rows = info.segments.map(|s| {
            let external = (s.encoding == Encoding::Zbic).then_some((s.stored, s.digest));
            (s.memory, s.size, external)
        });
        let desc = serde_json::to_vec(&(info.bss, info.build_id, rows))?;
        ensure!(desc.len() < reply.len(), "short descriptor buffer");
        reply[..desc.len()].copy_from_slice(&desc);
        reply[desc.len()] = 0;
        Ok(Self { file, before, info })
    }

    fn load(&self, image: &mut [u8]) -> Result<()> {
        let last = self.info.segments[2];
        ensure!(image.len() == last.memory + last.size, "wrong image length");
        let mut input = Vec::new();
        for (name, s) in NAMES.into_iter().zip(self.info.segments) {
            let dst = &mut image[s.memory..s.memory + s.size];
            if s.encoding == Encoding::Lz4 && s.size != 0 {
                input.resize(s.stored, 0);
                self.file.read_exact_at(&mut input, s.file as u64)?;
                ensure!(
                    valid_lz4_end(&input, s.size),
                    "{name} segment does not decompress (invalid LZ4 block)"
                );
                let got = lz4_flex::block::decompress_into(&input, dst).with_context(|| {
                    format!("{name} segment does not decompress (invalid LZ4 block)")
                })?;
                ensure!(
                    got == s.size,
                    "{name} segment decompresses to {got:#x} bytes, not the {:#x} of the header: the file is damaged",
                    s.size
                );
            } else {
                self.file
                    .read_exact_at(&mut dst[..s.stored], s.file as u64)?;
            }
            if s.encoding != Encoding::Zbic
                && let Some(expected) = s.digest
            {
                ensure!(
                    Sha256::digest(dst)[..] == expected,
                    "{name} segment does not match its SHA-256 in the header: the file is damaged"
                );
            }
        }
        let after = self.file.metadata()?;
        ensure!(
            after.len() == self.before.len() && after.modified()? == self.before.modified()?,
            "module changed while loading"
        );
        Ok(())
    }
}

// Never let a panic unwind through ctypes. Only the short descriptor or
// diagnostic crosses as a C string. The caller owns both output buffers.
fn guarded<T>(reply: &mut [u8], op: impl FnOnce(&mut [u8]) -> Result<T>) -> Option<T> {
    let error = match catch_unwind(std::panic::AssertUnwindSafe(|| op(reply))) {
        Ok(Ok(value)) => return Some(value),
        Ok(Err(err)) => err.to_string(),
        Err(_) => "internal module loader error".to_owned(),
    };
    let n = error.len().min(reply.len() - 1);
    reply[..n].copy_from_slice(&error.as_bytes()[..n]);
    reply[n] = 0;
    None
}

/// Inspect the module before allocating an image. Returns null on failure.
///
/// # Safety
/// Path is a readable C string. Reply is an exclusive writable buffer of
/// capacity bytes. Each successful call must be paired with feo_module_close.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_module_open(
    path: *const c_char,
    reply: *mut u8,
    capacity: usize,
) -> *mut Module {
    if path.is_null() || reply.is_null() || capacity == 0 || capacity > isize::MAX as usize {
        return ptr::null_mut();
    }
    // SAFETY: both caller allocations are valid and disjoint for this call.
    let path = unsafe { CStr::from_ptr(path) };
    let reply = unsafe { slice::from_raw_parts_mut(reply, capacity) };
    guarded(reply, |out| {
        Module::open(Path::new(OsStr::from_bytes(path.to_bytes())), out)
    })
    .map_or(ptr::null_mut(), |module| Box::into_raw(Box::new(module)))
}

/// Decode into the exact bytearray that the rewriter will modify.
///
/// # Safety
/// Handle comes from feo_module_open and remains live. Reply and image
/// are exclusive, disjoint buffers of capacity and len bytes respectively.
/// Image starts zeroed so that any gaps between segments stay zeroed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_module_read(
    handle: *const Module,
    image: *mut u8,
    len: usize,
    reply: *mut u8,
    capacity: usize,
) -> bool {
    if handle.is_null() || reply.is_null() || capacity == 0 || capacity > isize::MAX as usize {
        return false;
    }
    // SAFETY: handle and reply are live and disjoint for this call.
    let module = unsafe { &*handle };
    let reply = unsafe { slice::from_raw_parts_mut(reply, capacity) };
    guarded(reply, |_| {
        if len == 0 {
            return module.load(&mut []);
        }
        ensure!(
            !image.is_null() && len <= isize::MAX as usize,
            "invalid image buffer"
        );
        // SAFETY: ctypes pins the caller's bytearray for the duration of the call.
        module.load(unsafe { slice::from_raw_parts_mut(image, len) })
    })
    .is_some()
}

/// Release the input descriptor after use or a failed read.
///
/// # Safety
/// Handle is null or an unclosed result from feo_module_open with no active reads.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_module_close(handle: *mut Module) {
    if !handle.is_null() {
        // SAFETY: the caller relinquishes this unique allocation exactly once.
        drop(unsafe { Box::from_raw(handle) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn rejects_bad_layouts_before_writing_the_descriptor() -> Result<()> {
        let mut header = [0u8; 256];
        header[..4].copy_from_slice(b"NSO0");
        for (at, value) in [(0x18, u32::MAX), (0x24, 5), (0x34, 1 << 30), (0x30, 0x101)] {
            let mut bad = header;
            bad[at..at + 4].copy_from_slice(&value.to_le_bytes());
            let mut file = tempfile::NamedTempFile::new()?;
            file.write_all(&bad)?;
            let mut reply = [0; 4096];
            assert!(Module::open(file.path(), &mut reply).is_err() && reply[0] == 0);
        }
        Ok(())
    }

    #[test]
    fn checks_destination_and_file_across_calls() -> Result<()> {
        let mut header = [0u8; 256];
        header[..4].copy_from_slice(b"NSO0");
        let mut file = tempfile::NamedTempFile::new()?;
        file.write_all(&header)?;
        assert!(Module::open(file.path(), &mut [0; 8]).is_err());
        let module = Module::open(file.path(), &mut [0; 4096])?;
        module.load(&mut [])?;
        assert!(module.load(&mut [0; 1]).is_err());
        file.write_all(b"changed")?;
        assert!(module.load(&mut []).is_err());
        Ok(())
    }
}
