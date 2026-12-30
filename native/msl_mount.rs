// SPDX-License-Identifier: MIT
//! Mount the optional DMMSLTR1 shader library shared by all Metal backends.
//! A read lock spans each pread or mmap. Readers can overlap while a teardown
//! waits for the last descriptor user. Successful mappings survive teardown.
use crate::romfs::{valid_trailer, validate};
use core::ffi::{CStr, c_char, c_void};
use core::ptr::null_mut;
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::File,
    io,
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{FileExt, OpenOptionsExt},
        },
    },
    sync::RwLock,
};

// Keep the C API internal to dmhost, as declared by gfx/msl_mount.h.
core::arch::global_asm!(
    ".private_extern _dm_msl_trailer_info",
    ".private_extern _dm_msl_trailer_has",
    ".private_extern _dm_msl_trailer_read",
    ".private_extern _dm_msl_trailer_map",
    ".private_extern _dm_msl_trailer_teardown",
);

const ENTRY: usize = 24;
const HEADER: usize = 32;
type Footer = [u8; 64];
type Result<T> = core::result::Result<T, i32>;
const ENOENT: i32 = 2;
const EINVAL: i32 = 22;
const ENOMEM: i32 = 12;
const EOVERFLOW: i32 = 84;
unsafe extern "C" {
    fn __error() -> *mut i32;
    fn calloc(count: usize, size: usize) -> *mut u8;
    fn free(p: *mut c_void);
    fn getpagesize() -> i32;
    fn mmap(
        base: *mut c_void,
        bytes: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: i64,
    ) -> *mut c_void;
}

fn errno(e: io::Error) -> i32 {
    e.raw_os_error().unwrap_or(EINVAL)
}
fn fail(code: i32) -> i32 {
    // Darwin's errno is thread-local and always points to an initialized int.
    unsafe {
        __error().write(code);
    }
    0
}
fn word(bytes: &[u8], i: usize) -> usize {
    usize::from_le_bytes(bytes[i..i + 8].try_into().unwrap())
}
struct Mount {
    file: File,
    footer: Footer,
    index: Vec<u8>,
    pool: usize,
}
impl Mount {
    fn open(path: &OsStr) -> Result<Self> {
        // Do not wait on a pipe masquerading as a shader image. The runner
        // may reference an ordinary read-only image through an alias.
        const NONBLOCK: i32 = 4;
        let file = File::options()
            .read(true)
            .custom_flags(NONBLOCK)
            .open(path)
            .map_err(errno)?;
        let stat = file.metadata().map_err(errno)?;
        let size = stat.len() as usize;
        if !stat.is_file() || size < HEADER {
            return Err(EINVAL);
        }
        let mut header = [0; HEADER];
        file.read_exact_at(&mut header, 0).map_err(errno)?;
        let base = word(&header, 8);
        let end = base.checked_add(word(&header, 16)).ok_or(EINVAL)?;
        if &header[..8] != b"DMROMFS1" || base < HEADER || end > size {
            return Err(EINVAL);
        }
        if end == size {
            return Err(ENOENT);
        }
        if size - end < size_of::<Footer>() {
            return Err(EINVAL);
        }
        let at = (size - size_of::<Footer>()) as u64;
        let mut footer = [0; 64];
        file.read_exact_at(&mut footer, at).map_err(errno)?;
        if !valid_trailer(&footer, end as u64, at) {
            return Err(EINVAL);
        }
        let start = word(&footer, 24);
        let span = word(&footer, 32);
        file.read_exact_at(&mut header, start as u64)
            .map_err(errno)?;
        let (off, len, count) = (word(&header, 8), word(&header, 16), word(&header, 24));
        if &header[..8] != b"DMROMFS1"
            || off < HEADER
            || off > span
            || len != span - off
            || !(1..=u32::MAX as usize).contains(&count)
            || count > len / ENTRY
        {
            return Err(EINVAL);
        }
        // The validated footer proves start+span ends before the footer.
        // Read in bounded increments so a truncated input cannot preallocate
        // its entire declared index before the first failing read.
        let mut index = Vec::new();
        while index.len() < len {
            let n = (len - index.len()).min(1 << 20);
            let pos = index.len();
            index.try_reserve(n).map_err(|_| ENOMEM)?;
            index.resize(pos + n, 0);
            file.read_exact_at(&mut index[pos..], (start + off + pos) as u64)
                .map_err(errno)?;
        }
        validate(&index, count, off as u64).ok_or(EINVAL)?;
        Ok(Self {
            file,
            footer,
            index,
            pool: count * ENTRY,
        })
    }

    // validate() established directory ranges, sibling ordering, and string
    // bounds once at mount time. Keep lookups byte-exact and case-sensitive.
    fn child(&self, parent: &[u8], key: &[u8]) -> Option<&[u8]> {
        if parent[22] != 0 || matches!(key, b"." | b"..") {
            return None;
        }
        let mut lo = word(parent, 0);
        let mut hi = lo + word(parent, 8);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let row = &self.index[mid * ENTRY..][..ENTRY];
            let start = self.pool + u32::from_le_bytes(row[16..20].try_into().unwrap()) as usize;
            let len = u16::from_le_bytes([row[20], row[21]]) as usize;
            match self.index[start..start + len].cmp(key) {
                core::cmp::Ordering::Equal => return Some(row),
                core::cmp::Ordering::Less => lo = mid + 1,
                core::cmp::Ordering::Greater => hi = mid,
            }
        }
        None
    }

    fn find<'a>(&'a self, mut row: &'a [u8], path: &[u8]) -> Option<(usize, usize)> {
        for key in path.split(|&x| x == b'/').filter(|k| !k.is_empty()) {
            row = self.child(row, key)?;
        }
        (row[22] == 1).then(|| (word(&self.footer, 24) + word(row, 0), word(row, 8)))
    }

    fn resolve(&self, path: &CStr) -> Result<(usize, usize)> {
        let path = path.to_bytes();
        let path = &path[path.iter().position(|&c| c != b'/').ok_or(ENOENT)?..];
        let root = &self.index[..ENTRY];
        if self.footer[13] & 1 != 0 {
            let program = env::var_os("DM_PROGRAM");
            let tag = program
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(OsStr::new("0"))
                .as_bytes();
            // Original prefix buffer fits "p" + program + "/" + path + NUL.
            if tag.len() + path.len() + 2 < 1024 && !tag.contains(&b'/') {
                let mut key = [b'p'; 1024];
                key[1..=tag.len()].copy_from_slice(tag);
                if let Some(dir) = self.child(root, &key[..=tag.len()])
                    && dir[22] == 0
                    && let Some(hit) = self.find(dir, path)
                {
                    return Ok(hit);
                }
            }
        }
        self.find(root, path).ok_or(ENOENT)
    }

    fn read(&self, path: &CStr) -> Result<(*mut c_void, usize)> {
        let (offset, len) = self.resolve(path)?;
        if len >= isize::MAX as usize {
            return Err(EOVERFLOW);
        }
        // SAFETY: the read must return a malloc-family allocation because
        // host callers use free(). calloc initializes the final NUL as well.
        unsafe {
            let buffer = calloc(len + 1, 1);
            if buffer.is_null() {
                return Err(ENOMEM);
            }
            let target = core::slice::from_raw_parts_mut(buffer, len);
            if let Err(error) = self.file.read_exact_at(target, offset as u64) {
                free(buffer.cast());
                return Err(errno(error));
            }
            Ok((buffer.cast(), len))
        }
    }

    fn map(&self, path: &CStr) -> Result<Mapping> {
        let (offset, len) = self.resolve(path)?;
        if len == 0 {
            return Err(EINVAL);
        }
        let page = unsafe { getpagesize() } as usize;
        let delta = offset % page;
        let span = len.checked_add(delta).ok_or(EOVERFLOW)?;
        // SAFETY: the read lock keeps the FD open and the immutable index
        // proved the entire file range lies inside this shader image.
        let base = unsafe {
            mmap(
                null_mut(),
                span,
                1,
                1,
                self.file.as_raw_fd(),
                (offset - delta) as i64,
            )
        };
        if base.addr() == usize::MAX {
            return Err(errno(io::Error::last_os_error()));
        }
        Ok(Mapping {
            data: base.wrapping_byte_add(delta),
            size: len,
            base,
            span,
        })
    }
}

struct Cache {
    path: Option<OsString>,
    mounted: Result<Mount>,
}
impl Cache {
    const EMPTY: Self = Self {
        path: None,
        mounted: Err(ENOENT),
    };
}
static CACHE: RwLock<Cache> = RwLock::new(Cache::EMPTY);

fn mounted<T>(f: impl FnOnce(&Mount) -> Result<T>) -> Result<T> {
    let path = env::var_os("DM_ROMFS").filter(|x| !x.is_empty());
    {
        let saved = CACHE.read().unwrap_or_else(|e| e.into_inner());
        if path == saved.path {
            return f(saved.mounted.as_ref().map_err(|e| *e)?);
        }
    }
    let mut saved = CACHE.write().unwrap_or_else(|e| e.into_inner());
    if path != saved.path {
        let mounted = path.as_deref().ok_or(ENOENT).and_then(Mount::open);
        *saved = Cache { path, mounted };
    }
    f(saved.mounted.as_ref().map_err(|e| *e)?)
}

#[repr(C)]
#[derive(Default)]
struct Mapping {
    data: *const c_void,
    size: usize,
    base: *mut c_void,
    span: usize,
}
const _: () = assert!(size_of::<Mapping>() == 32);

// The host supplies NUL-terminated paths and distinct writable output slots.
// A failed lookup clears every output slot, as specified by msl_mount.h.
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_msl_trailer_info(out: *mut Footer) -> i32 {
    let result = mounted(|m| Ok(m.footer));
    if !out.is_null() {
        unsafe {
            out.write(result.unwrap_or([0; 64]));
        }
    }
    result.map_or_else(fail, |_| 1)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_msl_trailer_has(path: *const c_char) -> i32 {
    if path.is_null() {
        return 0;
    }
    let path = unsafe { CStr::from_ptr(path) };
    i32::from(mounted(|m| m.resolve(path)).is_ok())
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_msl_trailer_read(
    path: *const c_char,
    out: *mut *mut c_void,
    len: *mut usize,
) -> i32 {
    if path.is_null() || out.is_null() || len.is_null() {
        return fail(EINVAL);
    }
    let path = unsafe { CStr::from_ptr(path) };
    let result = mounted(|m| m.read(path));
    let (buffer, size) = result.unwrap_or((null_mut(), 0));
    unsafe {
        out.write(buffer);
        len.write(size);
    }
    result.map_or_else(fail, |_| 1)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_msl_trailer_map(path: *const c_char, out: *mut Mapping) -> i32 {
    if path.is_null() || out.is_null() {
        return fail(EINVAL);
    }
    let path = unsafe { CStr::from_ptr(path) };
    match mounted(|m| m.map(path)) {
        Ok(mapping) => {
            unsafe {
                out.write(mapping);
            }
            1
        }
        Err(code) => {
            unsafe {
                out.write(Mapping::default());
            }
            fail(code)
        }
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_msl_trailer_teardown() {
    *CACHE.write().unwrap_or_else(|e| e.into_inner()) = Cache::EMPTY;
}
