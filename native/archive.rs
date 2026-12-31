// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// Metal pipeline cache compaction for the host. This implements the narrow
// format recognized by nxnative's nvn_arch_trim.c. Reject unknown layouts so
// that the caller can retain its original archive. The caller also probes a
// real pipeline against the result before promoting the temporary file.

use std::{
    ffi::{CStr, OsStr, c_char, c_void},
    fs::{self, File, OpenOptions},
    io::{BufWriter, Write},
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    },
    path::Path,
    ptr, slice,
};

type Result<T> = std::result::Result<T, &'static CStr>;
const READ: &CStr = c"not readable";
const WRITE: &CStr = c"the copy could not be written";
const MEMORY: &CStr = c"no memory";
const ENTRY: usize = 40;
const STUB: [u8; 16] = [0; 16];
const MAGIC: &[u8] = &0xfeedfacfu32.to_le_bytes();
const NOTES: [&[u8]; 8] = [
    b"AIR_METALLIB",
    b"AIR_MODULE",
    b"AIR_DESCRIPTOR",
    b"AIR_OBJECT",
    b"AIR_OBJECT_INDEX",
    b"AIR_PIPELINE",
    b"AIR_HASHES",
    b"AIR_STRTABLE",
];

// All offsets below are absolute within a previously validated record.
// Read by value because records and tag bodies can be unaligned.
fn le32(b: &[u8], n: usize) -> usize {
    u32::from_le_bytes(b[n..n + 4].try_into().unwrap()) as usize
}
fn be32(b: &[u8], n: usize) -> usize {
    u32::from_be_bytes(b[n..n + 4].try_into().unwrap()) as usize
}
fn word(b: &[u8], n: usize) -> usize {
    usize::from_le_bytes(b[n..n + 8].try_into().unwrap())
}
fn put(b: &mut [u8], n: usize, v: usize) {
    b[n..n + 8].copy_from_slice(&v.to_le_bytes());
}
fn field(s: &[u8]) -> &[u8] {
    s.split(|&v| v == 0).next().unwrap_or_default()
}
fn fits(off: usize, len: usize, limit: usize) -> bool {
    off <= limit && len <= limit - off
}

fn gpu_slice(data: &[u8]) -> Result<&[u8]> {
    if data.len() < 32 {
        return Err(c"too short");
    }
    if data.starts_with(MAGIC) {
        return Ok(data);
    }
    let n = be32(data, 4);
    if be32(data, 0) != 0xcbfebabe || n > (data.len() - 8) / 20 {
        return Err(c"another container");
    }
    let mut image = None;
    for arch in data[8..8 + 20 * n].as_chunks::<20>().0 {
        let off = be32(arch, 8);
        let len = be32(arch, 12);
        if len < 32 || !fits(off, len, data.len()) {
            return Err(c"a slice out of bounds");
        }
        let s = &data[off..off + len];
        if s.starts_with(MAGIC) && image.is_none() {
            image = Some(s)
        } else if !s.starts_with(b"MTLB") {
            return Err(c"another slice");
        }
    }
    image.ok_or(c"no GPU image")
}

#[derive(Default)]
struct Image {
    text: usize,
    section: usize,
    libraries: usize,
    table: usize,
    count: usize,
}

fn image_walk(data: &[u8]) -> Result<Image> {
    let mut g = Image::default();
    let end = 32 + le32(data, 20);
    if le32(data, 12) != 13 || end > data.len() {
        return Err(c"another image header");
    }
    let mut pos = 32;
    let mut before = end;
    for _ in 0..le32(data, 16) {
        let bad = c"a load command out of bounds";
        if end - pos < 8 {
            return Err(bad);
        }
        let len = le32(data, pos + 4);
        if len < 8 || len > end - pos {
            return Err(bad);
        }
        let cmd = &data[pos..pos + len];
        match le32(cmd, 0) {
            0x19 => {
                // LC_SEGMENT_64
                if len < 72 {
                    return Err(bad);
                }
                let n = le32(cmd, 64);
                let off = word(cmd, 40);
                let size = word(cmd, 48);
                if len != 72 + 80 * n
                    || word(cmd, 24) != off
                    || word(cmd, 32) != size
                    || !fits(off, size, data.len())
                {
                    return Err(c"another segment layout");
                }
                match field(&cmd[8..24]) {
                    b"__AIR_DATA" if n == 0 => before = before.max(off + size),
                    b"__TEXT" if n > 0 && g.text == 0 => {
                        let mut at = off;
                        for (i, s) in cmd[72..].as_chunks::<80>().0.iter().enumerate() {
                            let start = le32(s, 48);
                            let len = word(s, 40);
                            if start < at
                                || word(s, 32) != start
                                || !fits(start, len, data.len())
                                || (i + 1 == n) != (field(&s[..16]) == b"__metallib")
                            {
                                return Err(c"another section layout");
                            }
                            g.libraries = start;
                            at = start + len;
                        }
                        if at != off + size || at != data.len() {
                            return Err(c"something after the libraries");
                        }
                        g.text = pos;
                        g.section = pos + len - 80;
                    }
                    _ => return Err(c"another segment"),
                }
            }
            0x31 => {
                // LC_NOTE
                let bad = c"another note";
                if len != 40 {
                    return Err(bad);
                }
                let owner = field(&cmd[8..24]);
                let at = word(cmd, 24);
                if !NOTES.contains(&owner) || word(cmd, 32) != 16 || !fits(at, 16, data.len()) {
                    return Err(bad);
                }
                let table = word(data, at);
                if owner == NOTES[0] {
                    if g.count != 0 {
                        return Err(bad);
                    }
                    g.table = table;
                    g.count = word(data, at + 8);
                }
                before = before.max(at + 16).max(table);
            }
            0x32 | 0x1b => {} // LC_BUILD_VERSION, LC_UUID
            _ => return Err(c"another load command"),
        }
        pos += len;
    }
    // Each table row requires at least an 88-byte library header. Reject
    // impossible counts before allocating a table or its ordering index.
    if pos != end
        || g.text == 0
        || g.count == 0
        || before > g.libraries
        || g.count > g.libraries / ENTRY
        || g.count > (data.len() - g.libraries) / 88
        || g.table < end
        || !fits(g.table, g.count * ENTRY, g.libraries)
    {
        return Err(c"another image layout");
    }
    Ok(g)
}

// The public and private metadata and any reflection lists are retained.
// Each function now points at the same 16 zero bytes. Never preserve an AIR
// prefix here: the compiler could try to parse an incomplete bitcode stream.
fn tags(mut data: &mut [u8], air: usize, mut lists: Option<&mut usize>, limit: usize) -> bool {
    let mut offset = None;
    let mut size = None;
    while data.len() >= 6 {
        let (tag, rest) = data.split_at_mut(6);
        let len = u16::from_le_bytes([tag[4], tag[5]]) as usize;
        if len > rest.len() {
            return false;
        }
        let (body, more) = rest.split_at_mut(len);
        match (lists.as_deref_mut(), &tag[..4], len) {
            (Some(next), b"HSRP" | b"HDYN" | b"RLST" | b"SLST", 16) => {
                let bytes = word(body, 8);
                if word(body, 0) != *next || !fits(*next, bytes, limit) {
                    return false;
                }
                put(body, 0, *next - air + STUB.len());
                *next += bytes;
            }
            (Some(_), b"UUID", _) => {}
            (None, b"OFFT", 24) if offset.is_none() => {
                offset = Some(word(body, 16));
                put(body, 16, 0);
            }
            (None, b"MDSZ", 8) if size.is_none() => {
                size = Some(word(body, 0));
                put(body, 0, STUB.len());
            }
            (
                None,
                b"NAME" | b"ALIS" | b"TYPE" | b"HASH" | b"VERS" | b"RFLT" | b"SPCI" | b"LAYR",
                _,
            ) => {}
            _ => return false,
        }
        data = more;
    }
    data == b"ENDT"
        && (lists.is_some()
            || offset
                .zip(size)
                .is_some_and(|(off, len)| fits(off, len, air)))
}

fn library_size(lib: &[u8]) -> Result<usize> {
    if lib.len() < 88 || !lib.starts_with(b"MTLB\x01\x80\x02\0\x09\0") || word(lib, 16) != lib.len()
    {
        return Err(c"another library header");
    }
    if (24..88).step_by(8).any(|at| word(lib, at) > lib.len()) {
        return Err(c"a library section out of bounds");
    }
    let end = 92 + word(lib, 32);
    let public = word(lib, 40);
    let private = word(lib, 56);
    let start = word(lib, 72);
    let air = word(lib, 80);
    if word(lib, 24) != 88
        || public < end
        || private != public + word(lib, 48)
        || start != private + word(lib, 64)
        || air < STUB.len()
        || !fits(start, air, lib.len())
    {
        return Err(c"another library layout");
    }
    Ok(lib.len() - air + STUB.len())
}

// Called only after library_size validated this immutable header.
fn library(lib: &[u8], buf: &mut Vec<u8>, out: &mut impl Write) -> Result<()> {
    let end = 92 + word(lib, 32);
    let public = word(lib, 40);
    let start = word(lib, 72);
    let air = word(lib, 80);
    // Reuse one small scratch buffer across libraries. GPU code, metadata and
    // reflection are streamed from the mapping. The discarded AIR is not read.
    buf.clear();
    buf.try_reserve(public).map_err(|_| MEMORY)?;
    buf.extend_from_slice(&lib[..public]);
    let mut at = 92;
    for _ in 0..le32(buf, 88) {
        if end - at < 4 {
            return Err(c"a function record out of bounds");
        }
        let len = le32(buf, at);
        if len < 8 || len > end - at || !tags(&mut buf[at + 4..at + len], air, None, lib.len()) {
            return Err(c"another function record");
        }
        at += len;
    }
    let mut next = start + air;
    if at != end || !tags(&mut buf[end..], air, Some(&mut next), lib.len()) || next != lib.len() {
        return Err(c"another library extension");
    }
    let size = lib.len() - air + STUB.len();
    put(buf, 16, size);
    put(buf, 80, STUB.len());
    for bytes in [
        buf.as_slice(),
        &lib[public..start],
        &STUB,
        &lib[start + air..],
    ] {
        out.write_all(bytes).map_err(|_| WRITE)?;
    }
    Ok(())
}

fn write_image(b: &[u8], g: Image, file: File) -> Result<()> {
    let mut entries = Vec::new();
    let mut table = Vec::new();
    entries.try_reserve_exact(g.count).map_err(|_| MEMORY)?;
    table
        .try_reserve_exact(g.count * ENTRY)
        .map_err(|_| MEMORY)?;
    table.extend_from_slice(&b[g.table..g.table + g.count * ENTRY]);
    for (i, row) in table.as_chunks::<ENTRY>().0.iter().enumerate() {
        entries.push((word(row, 16), word(row, 24), i * ENTRY + 16));
    }
    entries.sort_unstable_by_key(|e| e.0);
    // Compute the final offsets once so the whole output is sequential.
    // This also catches malformed rows before copying a large GPU image.
    let mut at = g.libraries;
    let mut dest = at;
    for &(off, size, row) in &entries {
        if off != at.next_multiple_of(16)
            || !fits(off, size, b.len())
            || b[at..off].iter().any(|&v| v != 0)
        {
            return Err(c"libraries out of order");
        }
        let aligned = dest.next_multiple_of(16);
        let length = library_size(&b[off..off + size])?;
        put(&mut table, row, aligned);
        put(&mut table, row + 8, length);
        at = off + size;
        dest = aligned + length;
    }
    if at.next_multiple_of(16) != b.len() || b[at..].iter().any(|&v| v != 0) {
        return Err(c"something after the libraries");
    }
    let end = dest.next_multiple_of(16);
    let mut out = BufWriter::with_capacity(64 * 1024, file);
    let mut cursor = 0;
    let text_len = (end - word(b, g.text + 40)).to_le_bytes();
    let section_len = (end - g.libraries).to_le_bytes();
    for (pos, bytes) in [
        (g.text + 32, text_len.as_slice()),
        (g.text + 48, &text_len),
        (g.section + 40, &section_len),
        (g.table, table.as_slice()),
    ] {
        out.write_all(&b[cursor..pos]).map_err(|_| WRITE)?;
        out.write_all(bytes).map_err(|_| WRITE)?;
        cursor = pos + bytes.len();
    }
    out.write_all(&b[cursor..g.libraries]).map_err(|_| WRITE)?;
    cursor = g.libraries;
    let mut buf = Vec::new();
    for (off, size, row) in entries {
        let pos = word(&table, row);
        out.write_all(&STUB[..pos - cursor]).map_err(|_| WRITE)?;
        library(&b[off..off + size], &mut buf, &mut out)?;
        cursor = pos + word(&table, row + 8);
    }
    out.write_all(&STUB[..end - cursor]).map_err(|_| WRITE)?;
    out.flush().map_err(|_| WRITE)
}

unsafe extern "C" {
    fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: i64,
    ) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> i32;
}

struct Mapping(*mut c_void, usize);
impl Mapping {
    fn bytes(&self) -> &[u8] {
        // Lifetime is tied to this mapping. Construction requires a nonnull
        // address and a regular file that remains immutable until drop.
        unsafe { slice::from_raw_parts(self.0.cast(), self.1) }
    }
}
impl Drop for Mapping {
    fn drop(&mut self) {
        // This type owns exactly one successful mapping.
        unsafe {
            munmap(self.0, self.1);
        }
    }
}

// Safety: the caller must keep the input file immutable until return.
unsafe fn trim(src: &Path, dst: &Path) -> Result<()> {
    // A substituted FIFO must not stall the host before metadata validation.
    const O_NONBLOCK: i32 = 0x4;
    const O_NOFOLLOW: i32 = 0x100;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK | O_NOFOLLOW)
        .open(src)
        .map_err(|_| READ)?;
    let info = file.metadata().map_err(|_| READ)?;
    let len = info.len() as usize;
    if !info.is_file() || len == 0 || len > isize::MAX as usize {
        return Err(READ);
    }
    // Darwin PROT_READ / MAP_PRIVATE. The host owns this immutable file for
    // the entire call. A scratch destination may never alias the source.
    let address = unsafe { mmap(ptr::null_mut(), len, 1, 2, file.as_raw_fd(), 0) };
    if address.addr() == usize::MAX {
        return Err(READ);
    }
    let mapping = Mapping(address, len);
    if address.is_null() {
        return Err(READ);
    }
    let gpu = gpu_slice(mapping.bytes())?;
    let image = image_walk(gpu)?;
    let output = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(dst)
        .map_err(|_| WRITE)?;
    let result = write_image(gpu, image, output);
    if result.is_err() {
        let _ = fs::remove_file(dst);
    }
    result
}

// The caller supplies two live NUL-terminated filesystem paths and guarantees
// the cache file will not be modified or truncated until we return.
#[unsafe(no_mangle)]
unsafe extern "C" fn arch_trim(src: *const c_char, dst: *const c_char) -> *const c_char {
    if src.is_null() {
        return READ.as_ptr();
    }
    if dst.is_null() {
        return WRITE.as_ptr();
    }
    let src = unsafe { CStr::from_ptr(src) };
    let dst = unsafe { CStr::from_ptr(dst) };
    unsafe {
        trim(
            Path::new(OsStr::from_bytes(src.to_bytes())),
            Path::new(OsStr::from_bytes(dst.to_bytes())),
        )
    }
    .map_or_else(|why| why.as_ptr(), |()| ptr::null())
}
