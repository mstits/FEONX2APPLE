// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Metal archive discovery, load-command validation and range planning.
//! The renderer owns the archives and dictionaries. Foundation objects
//! passed to this module are borrowed for the call, and results are +0.

use crate::metal_helpers::{Map, nvn_hm_get, nvn_hm_put};
use crate::metal_library::{
    Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string,
};
use core::{
    ffi::{CStr, c_char},
    ptr::null_mut,
};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::Read,
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, fs::FileExt},
    },
    path::PathBuf,
};

const GPU_EXECUTE: u32 = 13;
const MH_64: u32 = 0xfeed_facf;
const FAT: u32 = 0xcafe_babe;
const FAT64: u32 = 0xcafe_babf;
const METAL: u32 = 0xcbfe_babe;
const SEGMENT: u32 = 0x19;
const NOTE: u32 = 0x31;
const BUILD_VERSION: u32 = 0x32;
const RENDER: u8 = 1;
const COMPUTE: u8 = 2;
const CHUNK: u64 = 8 << 20;
const MACOS: u32 = 1;

#[repr(C)]
#[derive(Clone, Copy)]
struct OS {
    major: isize,
    minor: isize,
    patch: isize,
}

impl OS {
    fn current() -> Self {
        unsafe {
            let info = send!(objc_getClass(c"NSProcessInfo".as_ptr()), c"processInfo"; Id);
            send!(info, c"operatingSystemVersion"; OS)
        }
    }

    fn compatible(self, platform: u32, minos: u32) -> bool {
        if self.major <= 0 {
            return true;
        }
        if platform != 0 && platform != MACOS {
            return false;
        }
        if minos == 0 {
            return true;
        }
        let major = self.major as u32;
        let running = (major << 16)
            | ((self.minor.clamp(0, 255) as u32) << 8)
            | self.patch.clamp(0, 255) as u32;
        minos >> 16 == major && minos <= running
    }
}

#[repr(C)]
struct Reads {
    offsets: [u64; 64],
    sizes: [u64; 64],
    count: i32,
    kinds: u8,
    os_bad: u8,
    platform: u32,
    minos: u32,
}

impl Reads {
    fn add(&mut self, offset: u64, size: u64) {
        let i = self.count as usize;
        if size != 0 && i < self.sizes.len() {
            self.offsets[i] = offset;
            self.sizes[i] = size;
            self.count += 1;
        }
    }
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}
fn le64(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}
fn fits(size: u64, start: u64, len: u64) -> bool {
    start <= size && len <= size - start
}

// A small read window covers most load commands in one syscall. Keep
// offsets relative to their own image and avoid mapping the entire file.
// A large archive may exceed the mapping budget being computed here.
struct Reader {
    file: File,
    size: u64,
    start: u64,
    bytes: [u8; 4096],
    valid: usize,
    os: OS,
}

impl Reader {
    fn read<const N: usize>(&mut self, offset: u64) -> Option<[u8; N]> {
        let mut at = offset.wrapping_sub(self.start);
        if !fits(self.valid as u64, at, N as u64) {
            self.start = offset;
            self.valid = self.file.read_at(&mut self.bytes, offset).ok()?;
            if self.valid < N {
                return None;
            }
            at = 0;
        }
        self.bytes[at as usize..at as usize + N].try_into().ok()
    }

    fn segment(
        &mut self,
        base: u64,
        size: u64,
        at: u64,
        len: u64,
        rd: Option<&mut Reads>,
    ) -> Option<()> {
        if len < 72 {
            return None;
        }
        let s = self.read::<72>(at)?;
        let off = le64(&s, 40);
        let bytes = le64(&s, 48);
        let sections = u64::from(le32(&s, 64));
        if !fits(size, off, bytes) || sections > (len - 72) / 80 {
            return None;
        }
        let Some(rd) = rd else { return Some(()) };
        if !s[8..24].starts_with(b"__TEXT\0") {
            rd.add(base + off, bytes);
            return Some(());
        }
        for i in 0..sections {
            let sc = self.read::<80>(at + 72 + 80 * i)?;
            let off = u64::from(le32(&sc, 48));
            let bytes = le64(&sc, 40);
            if bytes == 0 {
                continue;
            }
            let name = sc[..16].split(|&b| b == 0).next()?;
            match name {
                b"__metallib" if fits(size, off, bytes) => rd.add(base + off, bytes),
                b"__compute" => rd.kinds |= COMPUTE,
                b"__vertex" | b"__fragment" | b"__mesh" | b"__object" => rd.kinds |= RENDER,
                _ => {}
            }
        }
        Some(())
    }

    // None rejects a malformed image. A well-formed but incompatible
    // slice is valid if the same container has another usable GPU image.
    fn image(&mut self, base: u64, size: u64, mut rd: Option<&mut Reads>) -> Option<bool> {
        if size < 32 {
            return None;
        }
        let h = self.read::<32>(base)?;
        let count = le32(&h, 16);
        let bytes = u64::from(le32(&h, 20));
        if le32(&h, 0) != MH_64
            || le32(&h, 12) != GPU_EXECUTE
            || count == 0
            || bytes > size - 32
            || u64::from(count) > bytes / 8
        {
            return None;
        }
        let mut pos = base + 32;
        let end = pos + bytes;
        let mut pipeline = false;
        let mut compatible = true;
        for _ in 0..count {
            if end - pos < 8 {
                return None;
            }
            let cmd = self.read::<8>(pos)?;
            let len = u64::from(le32(&cmd, 4));
            if len < 8 || len > end - pos {
                return None;
            }
            match le32(&cmd, 0) {
                SEGMENT => self.segment(base, size, pos, len, rd.as_deref_mut())?,
                NOTE => {
                    if len < 40 {
                        return None;
                    }
                    let note = self.read::<40>(pos)?;
                    let bytes = le64(&note, 32);
                    if !fits(size, le64(&note, 24), bytes) {
                        return None;
                    }
                    pipeline |= bytes != 0 && note[8..24].starts_with(b"AIR_PIPELINE\0");
                }
                BUILD_VERSION => {
                    if len < 24 {
                        return None;
                    }
                    let version = self.read::<24>(pos)?;
                    let platform = le32(&version, 8);
                    let minos = le32(&version, 12);
                    if !self.os.compatible(platform, minos) {
                        compatible = false;
                        if let Some(r) = rd.as_deref_mut()
                            && r.platform == 0
                            && r.minos == 0
                        {
                            r.platform = platform;
                            r.minos = minos;
                        }
                    }
                }
                _ => {}
            }
            pos += len;
        }
        (pos == end && pipeline).then_some(compatible)
    }

    fn container(&mut self, mut rd: Option<&mut Reads>) -> Option<()> {
        let h = self.read::<8>(0)?;
        let magic = le32(&h, 0);
        let compatible = if magic == MH_64 {
            self.image(0, self.size, rd.as_deref_mut())?
        } else {
            let kind = magic.swap_bytes();
            let stride = match kind {
                FAT | METAL => 20,
                FAT64 => 32,
                _ => return None,
            };
            let count = u64::from(le32(&h, 4).swap_bytes());
            let table = 8 + count * stride;
            if count == 0 || table > self.size {
                return None;
            }
            let mut gpu = false;
            let mut compatible = false;
            for i in 0..count {
                let field = 8 + i * stride + 8;
                let (offset, len) = if kind == FAT64 {
                    let span = self.read::<16>(field)?;
                    (le64(&span, 0).swap_bytes(), le64(&span, 8).swap_bytes())
                } else {
                    let span = self.read::<8>(field)?;
                    (
                        u64::from(le32(&span, 0).swap_bytes()),
                        u64::from(le32(&span, 4).swap_bytes()),
                    )
                };
                if offset < table || len < 4 || !fits(self.size, offset, len) {
                    return None;
                }
                if kind == METAL && self.read::<4>(offset)? == *b"MTLB" {
                    if len < 88 {
                        return None;
                    }
                    let lib = self.read::<88>(offset)?;
                    if le64(&lib, 16) != len {
                        return None;
                    }
                    for j in [24, 40, 56, 72] {
                        if !fits(len, le64(&lib, j), le64(&lib, j + 8)) {
                            return None;
                        }
                    }
                } else {
                    compatible |= self.image(offset, len, rd.as_deref_mut())?;
                    gpu = true;
                }
            }
            if !gpu {
                return None;
            }
            compatible
        };
        if !compatible && let Some(r) = rd {
            r.os_bad = 1;
        }
        Some(())
    }
}

// The incoming object is an NSString from the renderer's autorelease pool.
unsafe fn path(name: Id) -> Option<PathBuf> {
    let bytes = unsafe { send!(name, c"fileSystemRepresentation"; *const c_char) };
    if bytes.is_null() {
        return None;
    }
    Some(PathBuf::from(OsStr::from_bytes(
        unsafe { CStr::from_ptr(bytes) }.to_bytes(),
    )))
}

unsafe fn inspect(name: Id, rd: Option<&mut Reads>, os: OS) -> Option<u64> {
    let file = File::open(unsafe { path(name) }?).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() < 8 {
        return None;
    }
    let size = meta.len();
    let mut reader = Reader {
        file,
        size,
        start: 0,
        bytes: [0; 4096],
        valid: 0,
        os,
    };
    reader.container(rd)?;
    Some(size)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_file_size(name: Id, rd: Option<&mut Reads>) -> u64 {
    unsafe { inspect(name, rd, OS::current()) }.unwrap_or(0)
}

unsafe extern "C" {
    fn dispatch_get_global_queue(qos: isize, flags: usize) -> Id;
    fn dispatch_apply_f(
        count: usize,
        queue: Id,
        context: Id,
        work: unsafe extern "C" fn(Id, usize),
    );
    fn getpagesize() -> i32;
    fn mmap(base: Id, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> Id;
    fn madvise(base: Id, len: usize, advice: i32) -> i32;
    fn munmap(base: Id, len: usize) -> i32;
    fn calloc(count: usize, size: usize) -> *mut u8;
}

struct Prefetch<'a> {
    reads: &'a Reads,
    first: [usize; 65],
    page: u64,
    fd: i32,
}

impl Prefetch<'_> {
    fn mapping(&self, k: usize) -> (u64, usize) {
        let i = self.first[..self.reads.count as usize].partition_point(|&x| x <= k) - 1;
        let delta = (k - self.first[i]) as u64 * CHUNK;
        let off = self.reads.offsets[i] + delta;
        let start = off / self.page * self.page;
        (
            start,
            ((self.reads.sizes[i] - delta).min(CHUNK) + (off - start)) as usize,
        )
    }
}

unsafe extern "C" fn advise(context: Id, k: usize) {
    let job = unsafe { &*context.cast::<Prefetch<'_>>() };
    let (off, len) = job.mapping(k);
    // Darwin PROT_READ, MAP_SHARED, MADV_WILLNEED. Mapping failure only
    // disables this hint. No mapping remains live when Metal opens the file.
    unsafe {
        let p = mmap(null_mut(), len, 1, 1, job.fd, off as i64);
        if p as usize != usize::MAX {
            madvise(p, len, 3);
            munmap(p, len);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_arch_prefetch(name: Id, reads: &Reads) {
    let Some(path) = (unsafe { path(name) }) else {
        return;
    };
    let Ok(file) = File::open(path) else { return };
    let mut job = Prefetch {
        reads,
        first: [0; 65],
        page: unsafe { getpagesize() } as u64,
        fd: file.as_raw_fd(),
    };
    let n = reads.count as usize;
    for i in 0..n {
        job.first[i + 1] = job.first[i] + reads.sizes[i].div_ceil(CHUNK) as usize;
    }
    // dispatch_apply_f is synchronous. Workers borrow the immutable job
    // and the descriptor only for the duration of this call.
    unsafe {
        dispatch_apply_f(
            job.first[n],
            dispatch_get_global_queue(0x19, 0),
            (&raw const job).cast_mut().cast(),
            advise,
        );
    }
}

#[repr(C)]
struct Range {
    location: usize,
    length: usize,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_keys_path(archive: Id) -> Id {
    unsafe {
        let base = send!(archive, c"stringByDeletingPathExtension"; Id);
        send!(base, c"stringByAppendingString:", Id => string(c".keys"); Id)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_keys_write(path: Id, keys: Id, complete: i32) -> i32 {
    unsafe {
        let mut header = [0u8; 16];
        header[..8].copy_from_slice(b"DMPSOIX2");
        header[8] = u8::from(complete != 0);
        let n = send!(keys, c"length"; usize) / 8;
        header[12..].copy_from_slice(&(n as u32).to_le_bytes());
        let data = send!(objc_getClass(c"NSMutableData".as_ptr()), c"dataWithBytes:length:", *const u8 => header.as_ptr(), usize => 16; Id);
        if !keys.is_null() {
            send!(data, c"appendData:", Id => keys; ());
        }
        i32::from(send!(data, c"writeToFile:atomically:", Id => path, bool => true; bool))
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_keys_read_ver(
    path: Id,
    complete: Option<&mut i32>,
    version: Option<&mut i32>,
) -> Id {
    unsafe {
        let data =
            send!(objc_getClass(c"NSData".as_ptr()), c"dataWithContentsOfFile:", Id => path; Id);
        let n = send!(data, c"length"; usize);
        if n < 16 {
            return null_mut();
        }
        let header = &*send!(data, c"bytes"; *const [u8; 16]);
        let v = match &header[..8] {
            b"DMPSOIX2" => 2,
            b"DMPSOIX3" => 3,
            _ => return null_mut(),
        };
        let flag = le32(header, 8);
        if flag > 1 || n != 16 + le32(header, 12) as usize * 8 {
            return null_mut();
        }
        if let Some(out) = complete {
            *out = flag as i32;
        }
        if let Some(out) = version {
            *out = v;
        }
        send!(data, c"subdataWithRange:", Range => Range{location:16, length:n-16}; Id)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_keys_old(name: Id) -> i32 {
    let Some(p) = (unsafe { path(name) }) else {
        return 0;
    };
    let mut header = [0u8; 8];
    i32::from(
        File::open(p)
            .and_then(|mut f| f.read_exact(&mut header))
            .is_ok()
            && header == *b"DMPSOIX1",
    )
}

// The renderer retains each archive. Open in descending order and keep
// the first occurrence. Newly adopted files arrive in ascending order
// and replace older entries. Count only first insertions in either case.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_arch_index(map: *mut Map, keys: Id, archive: Id, replace: i32) -> usize {
    unsafe {
        let ptr = send!(keys, c"bytes"; *const u8);
        let count = send!(keys, c"length"; usize) / 8;
        let mut added = 0;
        for i in 0..count {
            let key = ptr.add(i * 8);
            if replace == 0 && !nvn_hm_get(map, key).is_null() {
                continue;
            }
            let old = nvn_hm_put(map, key, archive);
            added += usize::from(replace == 0 || old.is_null());
        }
        added
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Plan {
    bundle: Id,
    parts: Id,
    prewarm: Id,
    run: Id,
}

unsafe fn objects(array: Id) -> impl ExactSizeIterator<Item = Id> {
    let n = unsafe { send!(array, c"count"; usize) };
    (0..n).map(move |i| unsafe { send!(array, c"objectAtIndex:", usize => i; Id) })
}

unsafe fn array(names: &[Id]) -> Id {
    unsafe {
        let result = send!(objc_getClass(c"NSMutableArray".as_ptr()), c"arrayWithCapacity:", usize => names.len(); Id);
        for &name in names {
            send!(result, c"addObject:", Id => name; ());
        }
        result
    }
}

unsafe fn child(dir: Id, name: Id) -> Id {
    unsafe { send!(dir, c"stringByAppendingPathComponent:", Id => name; Id) }
}

unsafe fn list(dir: Id) -> Id {
    if dir.is_null() {
        return null_mut();
    }
    unsafe {
        let manager = send!(objc_getClass(c"NSFileManager".as_ptr()), c"defaultManager"; Id);
        send!(manager, c"contentsOfDirectoryAtPath:error:", Id => dir, *mut Id => null_mut(); Id)
    }
}

unsafe fn runs(dir: Id, opened: Id, prebuilt: bool, adopt: bool) -> Id {
    unsafe {
        let files = list(dir);
        if files.is_null() {
            return null_mut();
        }
        let prefix = string(c"p");
        let ext = string(c".mtl4a");
        let mut names = Vec::new();
        for name in objects(files) {
            if !send!(name, c"hasSuffix:", Id => ext; bool) {
                continue;
            }
            let p = send!(name, c"hasPrefix:", Id => prefix; bool);
            if (prebuilt && !p)
                || (!opened.is_null()
                    && send!(opened, c"containsObject:", Id => child(dir, name); bool))
            {
                continue;
            }
            let seq = send!(name, c"substringFromIndex:", usize => usize::from(p); Id);
            let order = send!(seq, c"intValue"; i32);
            names.push((if adopt { order } else { !order }, name));
        }
        names.sort_by_key(|x| x.0);
        array(&names.iter().map(|x| x.1).collect::<Vec<_>>())
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_arch_adopt_names(dir: Id, opened: Id, prebuilt: i32) -> Id {
    unsafe { runs(dir, opened, prebuilt != 0, true) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_arch_plan(dir: Id, gpu: Id, device: Id, tool: i32) -> Plan {
    unsafe {
        let mut result = Plan {
            bundle: null_mut(),
            parts: null_mut(),
            prewarm: null_mut(),
            run: runs(device, null_mut(), false, false),
        };
        if gpu.is_null() {
            return result;
        }
        result.bundle = child(
            dir,
            send!(gpu, c"stringByAppendingPathExtension:", Id => string(c"mtl4a"); Id),
        );
        let files = list(dir);
        if files.is_null() {
            return result;
        }
        let pp = send!(gpu, c"stringByAppendingString:", Id => string(c"-part-"); Id);
        let pw = send!(gpu, c"stringByAppendingString:", Id => string(c"-prewarm-"); Id);
        let ext = string(c".mtl4a");
        let mut parts = Vec::new();
        let mut warm = Vec::new();
        for name in objects(files) {
            if !send!(name, c"hasSuffix:", Id => ext; bool) {
                continue;
            }
            if send!(name, c"hasPrefix:", Id => pp; bool) {
                parts.push(name);
            } else if tool == 0 && send!(name, c"hasPrefix:", Id => pw; bool) {
                warm.push(name);
            }
        }
        // Use Foundation's NSNumericSearch only for split bundles.
        parts.sort_by(|&a, &b| send!(a, c"compare:options:", Id => b, usize => 64; isize).cmp(&0));
        result.parts = array(&parts);
        if tool == 0 {
            warm.sort_by(|&a, &b| send!(a, c"compare:", Id => b; isize).cmp(&0));
            result.prewarm = array(&warm);
        }
        result
    }
}

#[repr(C)]
struct Budget {
    bytes: u64,
    skipped_bytes: u64,
    files: u32,
    skipped: u32,
}

impl Budget {
    unsafe fn add(&mut self, path: Id, os: OS, page: u64) -> Option<()> {
        let mut rd = unsafe { core::mem::zeroed::<Reads>() };
        let Some(size) = (unsafe { inspect(path, Some(&mut rd), os) }) else {
            return Some(());
        };
        if rd.os_bad != 0 {
            self.skipped += 1;
            if let Some(total) = self.skipped_bytes.checked_add(size) {
                self.skipped_bytes = total;
            }
        } else {
            let rounded = size.checked_next_multiple_of(page)?;
            self.bytes = self.bytes.checked_add(rounded)?;
            self.files += 1;
        }
        Some(())
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_arch_budget(
    dir: Id,
    device: Id,
    plan: Plan,
    adopt: i32,
    out: &mut Budget,
) -> i32 {
    let os = OS::current();
    unsafe {
        let page = getpagesize() as u64;
        if !plan.bundle.is_null() && out.add(plan.bundle, os, page).is_none() {
            return 0;
        }
        for n in objects(plan.parts).chain(objects(plan.prewarm)) {
            if out.add(child(dir, n), os, page).is_none() {
                return 0;
            }
        }
        for n in objects(plan.run) {
            let p = child(device, n);
            if adopt == 0 && arch_keys_old(arch_keys_path(p)) != 0 {
                continue;
            }
            if out.add(p, os, page).is_none() {
                return 0;
            }
        }
    }
    1
}

fn digits(bytes: &[u8]) -> Option<i64> {
    if bytes.is_empty() {
        return None;
    }
    let mut value = 0i64;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        value = value.saturating_mul(10).saturating_add(i64::from(b - b'0'));
    }
    Some(value)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_part_number(name: Id, prefix: Id, n: &mut i64, m: &mut i64) -> i32 {
    unsafe {
        let start = send!(prefix, c"length"; usize);
        let len = send!(name, c"length"; usize);
        if len <= start + 6 {
            return 0;
        }
        let mid = send!(name, c"substringWithRange:", Range => Range{location:start, length:len-start-6}; Id);
        let s = send!(mid, c"UTF8String"; *const c_char);
        if s.is_null() {
            return 0;
        }
        let Ok(t) = CStr::from_ptr(s).to_str() else {
            return 0;
        };
        let Some((a, b)) = t.split_once("-of-") else {
            return 0;
        };
        let (Some(i), Some(j)) = (digits(a.as_bytes()), digits(b.as_bytes())) else {
            return 0;
        };
        if i < 1 || j < 2 || i > j {
            return 0;
        }
        *n = i;
        *m = j;
        1
    }
}

// Both manifests are UTF-8, one entry per line. Only the compatibility
// manifest has a GPU and OS header, and it always returns a mutable set.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_arch_lines(name: Id, head: Id) -> Id {
    unsafe {
        let set = send!(objc_getClass(c"NSMutableSet".as_ptr()), c"set"; Id);
        let mut text = if name.is_null() {
            null_mut()
        } else {
            send!(objc_getClass(c"NSString".as_ptr()), c"stringWithContentsOfFile:encoding:error:", Id => name, usize => 4, *mut Id => null_mut(); Id)
        };
        if !head.is_null() {
            if !send!(text, c"hasPrefix:", Id => head; bool) {
                return set;
            }
            text = send!(text, c"substringFromIndex:", usize => send!(head, c"length"; usize); Id);
        }
        let lines = send!(text, c"componentsSeparatedByString:", Id => string(c"\n"); Id);
        for line in objects(lines) {
            if send!(line, c"length"; usize) > 0 {
                send!(set, c"addObject:", Id => line; ());
            }
        }
        if head.is_null() && send!(set, c"count"; usize) == 0 {
            null_mut()
        } else {
            set
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_arch_save(name: Id, head: Id, names: Id) {
    if name.is_null() {
        return;
    }
    unsafe {
        let body = if send!(names, c"count"; usize) != 0 {
            let newline = string(c"\n");
            let joined = send!(names, c"componentsJoinedByString:", Id => newline; Id);
            send!(joined, c"stringByAppendingString:", Id => newline; Id)
        } else if head.is_null() {
            if let Some(file) = path(name) {
                let _ = fs::remove_file(file);
            }
            return;
        } else {
            string(c"")
        };
        if head.is_null() {
            send!(body, c"writeToFile:atomically:encoding:error:", Id => name, bool => true, usize => 4, *mut Id => null_mut(); bool);
        } else {
            let dst = child(name, string(c"arch_compat.tsv"));
            let tmp = send!(dst, c"stringByAppendingString:", Id => string(c".tmp"); Id);
            let text = send!(head, c"stringByAppendingString:", Id => body; Id);
            if send!(text, c"writeToFile:atomically:encoding:error:", Id => tmp, bool => false, usize => 4, *mut Id => null_mut(); bool)
                && let (Some(src), Some(dst)) = (path(tmp), path(dst))
            {
                let _ = fs::rename(src, dst);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_arch_low_drop(name: Id, drop: Id) {
    unsafe {
        if send!(drop, c"count"; usize) == 0 {
            return;
        }
        let set = feo_arch_lines(name, null_mut());
        let count = send!(set, c"count"; usize);
        send!(set, c"minusSet:", Id => drop; ());
        if send!(set, c"count"; usize) == count {
            return;
        }
        let all = send!(set, c"allObjects"; Id);
        let sorted = send!(all, c"sortedArrayUsingSelector:", Id => sel_registerName(c"compare:".as_ptr()); Id);
        feo_arch_save(name, null_mut(), sorted);
    }
}

const COMPACT: i32 = 8;

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_arch_tier(path: Id, period: i32) -> i32 {
    let mut count = period - 1;
    unsafe {
        let name = send!(path, c"lastPathComponent"; Id);
        let stem = send!(name, c"stringByDeletingPathExtension"; Id);
        let s = send!(stem, c"UTF8String"; *const c_char);
        if !s.is_null()
            && let Some(tail) = CStr::from_ptr(s)
                .to_bytes()
                .splitn(2, |&b| b == b'-')
                .nth(1)
            && tail.len() < 10
            && let Some(n) = digits(tail)
            && n != 0
        {
            count = n as i32;
        }
    }
    if count >= period {
        return 8;
    }
    let mut tier = 0;
    while count >= COMPACT && tier < 7 {
        count /= COMPACT;
        tier += 1;
    }
    tier
}

#[repr(C)]
struct Pick {
    top: i32,
    low: i32,
    state: *mut u8,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_arch_pick(
    paths: Id,
    manifest: Id,
    period: i32,
    tool: i32,
    allowed: unsafe extern "C" fn() -> i32,
) -> Pick {
    let mut result = Pick {
        top: -1,
        low: 0,
        state: null_mut(),
    };
    if tool != 0 {
        return result;
    }
    unsafe {
        let low = feo_arch_lines(manifest, null_mut());
        let mut per = [0i32; 9];
        let picks = objects(paths)
            .map(|p| {
                let tier = feo_arch_tier(p, period);
                let listed = !low.is_null()
                    && send!(low, c"containsObject:", Id => send!(p, c"lastPathComponent"; Id); bool);
                result.low += i32::from(listed);
                per[tier as usize] += 1;
                (tier, listed)
            })
            .collect::<Vec<_>>();
        if !low.is_null() && result.low == 0 {
            feo_arch_save(manifest, null_mut(), null_mut());
        }
        if let Some(top) = per[..8].iter().rposition(|&n| n > COMPACT) {
            result.top = top as i32;
        }
        if (result.top < 0 && result.low == 0) || allowed() == 0 {
            return result;
        }
        // The renderer owns the returned state and frees it with free().
        result.state = calloc(picks.len() + 1, 1);
        if !result.state.is_null() {
            for (i, (tier, listed)) in picks.into_iter().enumerate() {
                result
                    .state
                    .add(i)
                    .write(u8::from(tier <= result.top || listed));
            }
        }
    }
    result
}

// The device and canonical indexes share the same non-owning lifetime as their
// archives. Compute the second descriptor ID only after missing the first
// index or finding an incompatible archive there.
type DescriptorId = unsafe extern "C" fn(Id) -> u64;
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_arch_find(
    descriptor: Id,
    current: &Map,
    canonical: &Map,
    k2: *mut u64,
    k3: *mut u64,
    id2: DescriptorId,
    id3: DescriptorId,
    usable: unsafe extern "C" fn(Id) -> i32,
) -> Id {
    unsafe {
        if !k3.is_null() {
            k3.write(0);
        }
        for (index, out, compute) in [(current, k2, id2), (canonical, k3, id3)] {
            let key = if index.n > 0 { compute(descriptor) } else { 0 };
            if !out.is_null() {
                out.write(key);
            }
            if key == 0 {
                continue;
            }
            let archive = nvn_hm_get(index, (&raw const key).cast());
            if !archive.is_null() && usable(archive) != 0 {
                return archive;
            }
        }
    }
    null_mut()
}

unsafe extern "C" {
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    fn objc_retain(object: Id) -> Id;
}

#[repr(C)]
struct Batch {
    archives: Id,
    indexes: Id,
    errors: Id,
}
type Open = unsafe extern "C" fn(Id, *mut Id) -> Id;

struct Load {
    directory: Id,
    files: Id,
    mode: i32,
    open: Open,
    results: *mut [Owned; 3],
}
const PARTS: i32 = 1;
const PREWARM: i32 = 2;

unsafe extern "C" fn open_one(context: Id, i: usize) {
    let job = unsafe { &*context.cast::<Load>() };
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let file = send!(job.files, c"objectAtIndex:", usize => i; Id);
        let path = if job.directory.is_null() {
            file
        } else {
            child(job.directory, file)
        };
        let mut error = null_mut();
        let archive = (job.open)(path, &raw mut error);
        let mut complete = 0;
        let mut version = 0;
        let mut index = null_mut();
        if !archive.is_null() {
            let keys = arch_keys_read_ver(
                arch_keys_path(path),
                Some(&mut complete),
                Some(&mut version),
            );
            if !keys.is_null() {
                index = match job.mode {
                    PARTS | PREWARM if complete == 0 => null_mut(),
                    PREWARM => keys,
                    _ => {
                        let value = if job.mode == PARTS { version } else { complete };
                        let number = send!(objc_getClass(c"NSNumber".as_ptr()), c"numberWithInt:", i32 => value; Id);
                        array(&[keys, number])
                    }
                };
            }
        }
        if !error.is_null() && job.mode != PARTS {
            error = send!(error, c"localizedDescription"; Id);
            if error.is_null() {
                error = string(c"");
            }
        }
        // dispatch_apply_f gives each invocation a unique slot. Retain
        // across the worker pool until the caller's arrays own the results.
        job.results
            .add(i)
            .write([archive, index, error].map(|obj| Owned(objc_retain(obj))));
        objc_autoreleasePoolPop(pool);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_arch_batch(directory: Id, files: Id, mode: i32, open: Open) -> Batch {
    unsafe {
        let n = send!(files, c"count"; usize);
        let mut slots = Vec::<[Owned; 3]>::with_capacity(n);
        let job = Load {
            directory,
            files,
            mode,
            open,
            results: slots.as_mut_ptr(),
        };
        dispatch_apply_f(
            n,
            dispatch_get_global_queue(0x19, 0),
            (&raw const job).cast_mut().cast(),
            open_one,
        );
        // Synchronous apply has initialized every slot exactly once. Assemble
        // results serially in source order, without concurrent array mutation.
        slots.set_len(n);
        let empty = send!(objc_getClass(c"NSNull".as_ptr()), c"null"; Id);
        let [archives, indexes, errors] = [0usize, 1, 2].map(|column| {
            let out =
                send!(objc_getClass(c"NSMutableArray".as_ptr()), c"arrayWithCapacity:", usize => n; Id);
            for slot in &slots {
                let item = slot[column].0;
                send!(out, c"addObject:", Id => if item.is_null() { empty } else { item }; ());
            }
            out
        });
        Batch {
            archives,
            indexes,
            errors,
        }
    }
}

// Match the staged Objective-C declarations. The object pointers in
// aggregate returns are borrowed separately, with no implicit ARC drops.
const _: () = {
    assert!(size_of::<Reads>() == 1040);
    assert!(core::mem::offset_of!(Reads, kinds) == 1028);
    assert!(core::mem::offset_of!(Reads, platform) == 1032);
    assert!(size_of::<Plan>() == 32);
    assert!(size_of::<Budget>() == 24);
    assert!(size_of::<Pick>() == 16);
    assert!(size_of::<Batch>() == 24);
};
