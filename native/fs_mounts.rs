// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Host media mounts, RomFS cache sizing, and dispatch to SDK-owned mounts.

use super::*;
use std::{
    fs::{self, DirBuilder},
    io::{self, BufRead, BufReader},
    os::unix::fs::DirBuilderExt,
    ptr,
    sync::atomic::AtomicBool,
};

unsafe extern "C" {
    fn guest_sym(name: Text) -> *mut c_void;
    fn getenv(key: Text) -> *mut c_char;
    fn strerror(code: i32) -> *mut c_char;
    fn dm_mii_standin(dir: Text) -> i32;
}

const TARGET_NOT_FOUND: u32 = 0x7d402;
const DEFAULT_CACHE: usize = 0x1000;
const MAX_PATH: u64 = 0x300;
const SDK_HANDLES: usize = 256;
const SDK_NAME_CAP: usize = 0x30;
const SDK_MOUNTED: &CStr = c"_ZN2nn2fs9IsMountedEPKc";

// SDK RAM disks keep their own mount and handle tables. Never enter the SDK
// under a host lock. The usual host-only path skips the handle lock entirely.
static SDK_OPEN: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static HAS_SDK_HANDLES: AtomicBool = AtomicBool::new(false);

pub(super) fn teardown() {
    let mut handles = SDK_OPEN.lock().unwrap();
    *handles = Vec::new();
    HAS_SDK_HANDLES.store(false, Ordering::Release);
}

pub(super) fn sdk_handle_known(h: u64) -> bool {
    h != 0 && HAS_SDK_HANDLES.load(Ordering::Acquire) && SDK_OPEN.lock().unwrap().contains(&h)
}

pub(super) fn sdk_handle_forget(h: u64) {
    let mut handles = SDK_OPEN.lock().unwrap();
    if let Some(i) = handles.iter().position(|&v| v == h) {
        handles.swap_remove(i);
        if handles.is_empty() {
            HAS_SDK_HANDLES.store(false, Ordering::Release);
        }
    }
}

pub(super) fn sdk_handle_sym(h: u64, sym: &CStr) -> *mut c_void {
    let f = unsafe { guest_sym(sym.as_ptr()) };
    if f.is_null() {
        unsafe {
            dm_log(
                c"[dm] [RED] fs handle %#llx is the SDK's, but the SDK defines no %s".as_ptr(),
                h,
                sym.as_ptr(),
            );
        }
    }
    f
}

pub(super) unsafe fn sdk_opened(r: u32, out: *mut u64, close_sym: &CStr) -> u32 {
    if r != 0 {
        return r;
    }
    // SAFETY: on success the SDK wrote its file or directory handle to out.
    let h = unsafe { out.read_unaligned() };
    {
        let mut handles = SDK_OPEN.lock().unwrap();
        if handles.len() < SDK_HANDLES {
            if h != 0 {
                handles.push(h);
                HAS_SDK_HANDLES.store(true, Ordering::Release);
            }
            return 0;
        }
    }
    // The caller supplies CloseFile or CloseDirectory to match the opener.
    unsafe {
        dm_log(
            c"[dm] [RED] fs: more than %d handles open on the SDK's own mounts, the open fails"
                .as_ptr(),
            SDK_HANDLES as i32,
        );
        let f = guest_sym(close_sym.as_ptr());
        if !f.is_null() {
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(u64)>(f)(h);
        }
        out.write_unaligned(0);
    }
    FAIL
}

fn host_mounted(name: &[u8]) -> bool {
    mounted(&MOUNTS.lock().unwrap(), name).is_some()
}

unsafe fn sdk_mounted(name: Text) -> bool {
    // SAFETY: IsMounted takes a NUL-terminated name and returns a bool in w0.
    unsafe {
        let f = guest_sym(SDK_MOUNTED.as_ptr());
        !name.is_null()
            && !f.is_null()
            && std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Text) -> i32>(f)(name) != 0
    }
}

fn path_mount(p: &[u8]) -> Option<&[u8]> {
    let n = p.iter().take(SDK_NAME_CAP).position(|&b| b == b':')?;
    Some(&p[..n])
}

// Only SDK lookups need a separate, NUL-terminated copy. Host paths can
// compare the name in place, without allocating or rescanning the prefix.
fn sdk_path_mount(name: &[u8]) -> Option<[u8; SDK_NAME_CAP]> {
    let mut buf = [0; SDK_NAME_CAP];
    buf.get_mut(..name.len())?.copy_from_slice(name);
    if name.len() < buf.len() && unsafe { sdk_mounted(buf.as_ptr().cast()) } {
        Some(buf)
    } else {
        None
    }
}

pub(super) unsafe fn sdk_path_call(p: Text, sym: &CStr) -> *mut c_void {
    let Some(name) = path_mount(unsafe { bytes(p) }) else {
        return ptr::null_mut();
    };
    if host_mounted(name) {
        return ptr::null_mut();
    }
    let Some(name) = sdk_path_mount(name) else {
        return ptr::null_mut();
    };
    let f = unsafe { guest_sym(sym.as_ptr()) };
    if f.is_null() {
        unsafe {
            dm_log(
                c"[dm] [RED] fs %s is on the SDK's mount %s, but the SDK defines no %s".as_ptr(),
                p,
                name.as_ptr().cast::<c_char>(),
                sym.as_ptr(),
            );
        }
    }
    f
}

pub(super) unsafe extern "C" fn is_mounted(name: Text) -> i32 {
    unsafe { ((!name.is_null() && host_mounted(bytes(name))) || sdk_mounted(name)) as i32 }
}

pub(super) unsafe extern "C" fn is_path_mounted(p: Text) -> i32 {
    if let Some(name) = path_mount(unsafe { bytes(p) })
        && (host_mounted(name) || sdk_path_mount(name).is_some())
    {
        return 1;
    }
    if fs_trace() {
        let path = if p.is_null() { c"(null)".as_ptr() } else { p };
        unsafe { dm_log(c"[dm] fs path not mounted: %s".as_ptr(), path) };
    }
    0
}

pub(super) unsafe extern "C" fn unmount(name: Text) {
    if name.is_null() || host_unmount(unsafe { bytes(name) }) {
        return;
    }
    // The SDK aborts for an unknown name. Resolve both symbols before
    // checking membership and keep the mount lock out of guest callbacks.
    unsafe {
        let check = guest_sym(SDK_MOUNTED.as_ptr());
        let release = guest_sym(c"_ZN2nn2fs7UnmountEPKc".as_ptr());
        if !check.is_null()
            && !release.is_null()
            && std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Text) -> i32>(check)(name)
                != 0
        {
            dm_log(
                c"[dm] fs unmount %s: in the SDK's own mount table, released there".as_ptr(),
                name,
            );
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Text)>(release)(name);
        }
    }
}

pub(super) unsafe extern "C" fn get_path_length_max(out: *mut u64, _path: Text) -> u32 {
    unsafe { out.write_unaligned(MAX_PATH) };
    0
}

pub(super) unsafe extern "C" fn get_entry_name_length_max(out: *mut u64, p: Text) -> u32 {
    unsafe { get_path_length_max(out, p) }
}

pub(super) unsafe extern "C" fn get_utf16_path_length_max(
    limited: *mut u8,
    out: *mut u64,
    p: Text,
) -> u32 {
    unsafe {
        limited.write(0);
        get_path_length_max(out, p)
    }
}

pub(super) unsafe extern "C" fn get_utf16_entry_name_length_max(
    limited: *mut u8,
    out: *mut u64,
    p: Text,
) -> u32 {
    unsafe { get_utf16_path_length_max(limited, out, p) }
}

// Match the file table allocation used by the RomFS builder. Add-on heaps
// can be much smaller than a page, even when the host needs no cache at all.
fn buckets(mut n: usize) -> usize {
    if n < 19 {
        return n.max(3) | 1;
    }
    while [2, 3, 5, 7, 11, 13, 17]
        .iter()
        .any(|&p| n.is_multiple_of(p))
    {
        n += 1;
    }
    n
}

struct Tables {
    dirs: usize,
    files: usize,
    bytes: usize,
}
impl Tables {
    fn add(&mut self, file: bool, len: usize) {
        self.bytes += len.next_multiple_of(4);
        if file {
            self.files += 1;
            self.bytes += 0x20;
        } else {
            self.dirs += 1;
            self.bytes += 0x18;
        }
    }

    fn walk(&mut self, dir: &[u8], depth: usize) {
        let Ok(entries) = fs::read_dir(path(dir)) else {
            return;
        };
        for e in entries.map_while(Result::ok) {
            let physical = e.file_name();
            let physical = physical.as_bytes();
            let len = if physical.starts_with(b".dm-case-") {
                let Ok(name) = guest_name(dir, physical) else {
                    continue;
                };
                if name.len() >= 256 {
                    continue;
                }
                name.len()
            } else {
                physical.len().min(255)
            };
            let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
            self.add(!is_dir, len);
            if is_dir && depth < 64 && dir.len() + 1 + physical.len() < 1280 {
                self.walk(&[dir, b"/", physical].concat(), depth + 1);
            }
        }
    }
}

fn romfs_work_size(dir: &[u8]) -> usize {
    // The first record is the root directory with an empty name.
    let mut tables = Tables {
        dirs: 1,
        files: 0,
        bytes: 0x18,
    };
    if path(dir).is_file() {
        let Some(image) = Image::open(dir) else {
            return DEFAULT_CACHE;
        };
        for k in 1..image.len() {
            if let Some(entry) = image.entry(k) {
                tables.add(entry.file, image.name(k).len());
            }
        }
    } else {
        tables.walk(dir, 0);
    }
    tables.bytes + 4 * (buckets(tables.dirs) + buckets(tables.files))
}

fn aoc_dir(index: i32) -> Option<Vec<u8>> {
    let base = env("DM_AOC_DIR").filter(|b| !b.is_empty())?;
    let mut dir = [base.as_slice(), format!("/{index}.img").as_bytes()].concat();
    if dir.len() < 1024 && path(&dir).is_file() {
        return Some(dir);
    }
    dir.truncate(dir.len() - 4);
    (dir.len() < 1024 && path(&dir).is_dir()).then_some(dir)
}

pub(super) unsafe extern "C" fn query_aoc_cache(out: *mut usize, index: i32) -> u32 {
    let size = aoc_dir(index).map_or(DEFAULT_CACHE, |dir| romfs_work_size(&dir));
    unsafe { out.write_unaligned(size) };
    0
}

pub(super) unsafe extern "C" fn mount_aoc(
    name: Text,
    index: i32,
    _cache: *mut c_void,
    _sz: usize,
) -> u32 {
    let Some(dir) = aoc_dir(index) else {
        unsafe {
            let base = getenv(c"DM_AOC_DIR".as_ptr());
            let base = if base.is_null() {
                c"unset".as_ptr()
            } else {
                base
            };
            dm_log(
                c"[dm] fs mount add-on content %s: index %d does not exist (DM_AOC_DIR=%s)"
                    .as_ptr(),
                name,
                index,
                base,
            );
        }
        return TARGET_NOT_FOUND;
    };
    let overlay = if index < 0 {
        Vec::new()
    } else {
        env(&format!("DM_AOC_OVERLAY_{index}")).unwrap_or_default()
    };
    mount(unsafe { bytes(name) }, &dir, MountKind::Aoc, &overlay)
}

// Callers use the returned pointer. An explicit override can exceed the
// scratch buffer and is borrowed from the environment, as in hle.h.
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_system_dir(buf: *mut c_char, n: usize) -> Text {
    let configured = unsafe { getenv(c"DM_SYSTEM_DIR".as_ptr()) };
    if !configured.is_null() {
        return configured;
    }
    if n > 0 && !buf.is_null() {
        // Unlike internal mount paths, this public ABI takes the caller's
        // capacity, which can exceed the host's 1024-byte path buffer.
        let mut dir = env("DM_ROOT").unwrap_or_else(|| {
            let mut home = env("HOME").unwrap_or_else(|| b"(null)".to_vec());
            home.extend_from_slice(b"/dm-work");
            home
        });
        dir.extend_from_slice(b"/run/platform/system");
        let len = (n - 1).min(dir.len());
        // SAFETY: caller supplies n bytes of writable scratch storage.
        unsafe {
            ptr::copy_nonoverlapping(dir.as_ptr(), buf.cast(), len);
            buf.add(len).write(0);
        }
    }
    buf
}

fn system_dir(id: u64) -> Option<(Vec<u8>, bool)> {
    let base = envdir("DM_SYSTEM_DIR", "run/platform/system");
    let own = [base.as_slice(), format!("/sysdata/{id:016x}").as_bytes()].concat();
    if !base.is_empty() && own.len() < 1024 && path(&own).is_dir() {
        return Some((own, true));
    }
    // Only the three Mii model archives have a host-generated substitute.
    if !matches!(
        id,
        0x0100_0000_0000_0802 | 0x0400_0000_0000_0849 | 0x0400_0000_0000_0802
    ) {
        return None;
    }
    let mut dir = envdir("DM_TEMP", "run/platform/temp");
    dir.extend_from_slice(b"_sysdata/mii");
    if dir.len() >= 1024 {
        return None;
    }
    let dir = CString::new(dir).ok()?;
    (unsafe { dm_mii_standin(dir.as_ptr()) } != 0).then(|| (dir.into_bytes(), false))
}

pub(super) unsafe extern "C" fn query_sys_data_cache(out: *mut usize, id: u64) -> u32 {
    let size = system_dir(id).map_or(DEFAULT_CACHE, |(dir, _)| romfs_work_size(&dir));
    unsafe { out.write_unaligned(size) };
    0
}

pub(super) unsafe extern "C" fn mount_sys_data(
    name: Text,
    id: u64,
    _cache: *mut c_void,
    _sz: usize,
) -> u32 {
    let Some((dir, own)) = system_dir(id) else {
        unsafe {
            dm_log(c"[dm] [RED] fs mount system data %s: the host has no %016llx (a console's own goes in <DM_SYSTEM_DIR>/sysdata/%016llx)".as_ptr(), name, id, id);
        }
        return TARGET_NOT_FOUND;
    };
    if own {
        unsafe {
            dm_log(
                c"[dm] fs mount system data %s: %016llx from %.*s".as_ptr(),
                name,
                id,
                dir.len() as i32,
                dir.as_ptr().cast::<c_char>(),
            );
        }
    }
    mount(unsafe { bytes(name) }, &dir, MountKind::Rom, &[])
}

pub(super) unsafe extern "C" fn mount_temp(name: Text) -> u32 {
    mount(
        unsafe { bytes(name) },
        &envdir("DM_TEMP", "run/platform/temp"),
        MountKind::Temp,
        &[],
    )
}

// Create each prefix in order. In particular, an existing non-directory
// at the final component must fail even though mkdir returns EEXIST.
fn mkdir_p(mut dir: &[u8]) -> io::Result<()> {
    if dir.is_empty() || dir.len() >= 1024 {
        return Err(io::Error::from_raw_os_error(ENAMETOOLONG));
    }
    while dir.len() > 1 && dir.ends_with(b"/") {
        dir = &dir[..dir.len() - 1];
    }
    let mut builder = DirBuilder::new();
    builder.mode(0o755);
    for i in 1..=dir.len() {
        if (i == dir.len() || dir[i] == b'/')
            && let Err(e) = builder.create(path(&dir[..i]))
            && e.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(e);
        }
    }
    if !fs::metadata(path(dir))?.is_dir() {
        return Err(io::Error::from_raw_os_error(ENOTDIR));
    }
    Ok(())
}

pub(super) unsafe extern "C" fn mount_sd_card(name: Text) -> u32 {
    if unsafe { bytes(name) }.is_empty() {
        return FAIL;
    }
    let dir = envdir("DM_SDCARD", "sdmc");
    if let Err(e) = mkdir_p(&dir) {
        let err = code(e);
        set_errno(err);
        unsafe {
            dm_log(
                c"[dm] [RED] fs mount SD card %s: cannot create %.*s (%s)".as_ptr(),
                name,
                dir.len() as i32,
                dir.as_ptr().cast::<c_char>(),
                strerror(err),
            );
        }
        return FAIL;
    }
    mount(unsafe { bytes(name) }, &dir, MountKind::Media, &[])
}

pub(super) unsafe extern "C" fn mount_sd_card_debug(name: Text) -> u32 {
    unsafe { mount_sd_card(name) }
}

pub(super) unsafe extern "C" fn is_sd_card_inserted() -> i32 {
    1
}

pub(super) unsafe extern "C" fn query_rom_cache(out: *mut usize) -> u32 {
    unsafe { out.write_unaligned(DEFAULT_CACHE) };
    0
}

pub(super) unsafe extern "C" fn query_rom_cache_idx(out: *mut usize, _idx: i32) -> u32 {
    unsafe { query_rom_cache(out) }
}

pub(super) unsafe extern "C" fn mount_rom(name: Text, _cache: *mut c_void, _sz: usize) -> u32 {
    unsafe { dm_thread_service_request() };
    let dir = envdir("DM_ROMFS", "romfs");
    let overlay = env("DM_ROMFS_OVERLAY").unwrap_or_default();
    mount(unsafe { bytes(name) }, &dir, MountKind::Rom, &overlay)
}

pub(super) unsafe extern "C" fn mount_rom1(name: Text) -> u32 {
    unsafe { mount_rom(name, ptr::null_mut(), 0) }
}

// Match programs_tsv.h: only the first matching decimal index and its
// first DM_ROMFS field count. Paths are arbitrary Unix bytes.
fn program_row(idx: i32) -> Option<Vec<u8>> {
    let table = File::open(path(&env("DM_PROGRAMS")?)).ok()?;
    let mut reader = BufReader::new(table);
    let mut row = Vec::new();
    loop {
        row.clear();
        if reader.read_until(b'\n', &mut row).ok()? == 0 {
            return None;
        }
        while matches!(row.last(), Some(b'\r' | b'\n')) {
            row.pop();
        }
        let line = row.split(|&b| b == 0).next()?;
        let Some(tab) = line.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let number = &line[..tab];
        if !number.first().is_some_and(u8::is_ascii_digit)
            || std::str::from_utf8(number)
                .ok()
                .and_then(|s| s.parse::<i32>().ok())
                != Some(idx)
        {
            continue;
        }
        let value = line[tab + 1..]
            .split(|&b| b == b'\t')
            .find_map(|field| field.strip_prefix(b"DM_ROMFS="))?;
        return (!value.is_empty() && value.len() < 1200).then(|| value.to_vec());
    }
}

fn program_romfs(idx: i32) -> Option<Vec<u8>> {
    if idx < 0 {
        return None;
    }
    let mut dir = env("DM_ROMFS_PROGRAMS")
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| {
            let mut rom = envdir("DM_ROMFS", "romfs");
            while rom.len() > 1 && rom.ends_with(b"/") {
                rom.pop();
            }
            rom.truncate(rom.iter().rposition(|&b| b == b'/').map_or(0, |i| i + 1));
            rom.extend_from_slice(b"romfs_programs");
            rom
        });
    dir.truncate(1099);
    dir.extend_from_slice(format!("/{idx}.img").as_bytes());
    if dir.len() < 1200 && path(&dir).is_file() {
        return Some(dir);
    }
    let dir = program_row(idx)?;
    let info = fs::metadata(path(&dir)).ok()?;
    (info.is_file() || info.is_dir()).then_some(dir)
}

pub(super) unsafe extern "C" fn mount_rom_idx(
    name: Text,
    idx: i32,
    cache: *mut c_void,
    sz: usize,
) -> u32 {
    if idx != (program_id() & 0xfff) as i32 {
        if let Some(dir) = program_romfs(idx) {
            unsafe { dm_thread_service_request() };
            return mount(unsafe { bytes(name) }, &dir, MountKind::Rom, &[]);
        }
        unsafe {
            dm_log(c"[dm] [RED] fs::MountRom(%s, program index %d): no RomFS of program %d (romfs_programs/%d.img or DM_PROGRAMS): this program's own".as_ptr(), name, idx, idx, idx);
        }
    }
    unsafe { mount_rom(name, cache, sz) }
}
