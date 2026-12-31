// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! macOS module reservations, translated ARM images, and executable mappings.
//! Startup maps and seals images before publication. Teardown runs only after
//! guest threads have stopped. No executable mapping is ever writable.
use super::*;
use crate::profile::Game;
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::Read,
    os::unix::ffi::OsStrExt,
    path::Path,
    sync::{Mutex, OnceLock},
};

const PAGE: usize = 0x4000;
const ARM_START: usize = 0x0040_0000;
const ARM_END: usize = 0x0800_0000;
const SWITCH_ALIAS: usize = 0x10_0000_0000;
const ANON_PRIVATE: i32 = 0x1002;
const FIXED: i32 = 0x10;
const RW: i32 = 3;
const RX: i32 = 5;

unsafe extern "C" {
    fn mmap(addr: Ptr, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> Ptr;
    fn munmap(addr: Ptr, len: usize) -> i32;
    fn mprotect(addr: Ptr, len: usize, prot: i32) -> i32;
    fn getpagesize() -> i32;
    fn sys_icache_invalidate(addr: Ptr, len: usize);
    fn getenv(name: Text) -> *mut c_char;
    fn strtoull(s: Text, end: *mut *mut c_char, base: i32) -> u64;
    fn __error() -> *mut i32;
    fn dm_game_cur() -> *const Game;
    fn dm_guest_file_map_bss(name: Text, base: Ptr, len: usize) -> i32;
    fn arm32_runtime_init();
    fn arm32_register_module(desc: *mut Arm32Desc);
    static mut g_is_arm32: i32;
}

struct JitModule {
    name: [c_char; 16],
    off: usize,
    size: usize,
    pre: usize,
}

#[derive(Default)]
struct Span {
    base: usize,
    len: usize,
}

impl Span {
    fn contains(&self, start: usize) -> bool {
        start.wrapping_sub(self.base) < self.len
    }

    unsafe fn release(&mut self) {
        if self.len != 0 {
            unsafe { munmap(self.base as Ptr, self.len) };
            *self = Self::default();
        }
    }
}

struct Layout {
    jit: Span,
    modules: Vec<JitModule>,
    startup: Span,
    page: usize,
    next32: usize,
}

static LAYOUT: Mutex<Layout> = Mutex::new(Layout {
    jit: Span { base: 0, len: 0 },
    modules: Vec::new(),
    startup: Span { base: 0, len: 0 },
    page: 0,
    next32: ARM_START,
});

#[unsafe(no_mangle)]
extern "C" fn dm_jit_serve_dir() -> Text {
    // The image location is process-wide even when the modules are reloaded.
    static DIR: OnceLock<[c_char; 1024]> = OnceLock::new();
    let dir = DIR.get_or_init(|| unsafe {
        let mut path = [0; 1024];
        let value = getenv(c"DM_JIT_SERVE".as_ptr());
        if !value.is_null() {
            strlcpy(path.as_mut_ptr(), value, path.len());
        }
        path
    });
    if dir[0] == 0 {
        ptr::null()
    } else {
        dir.as_ptr()
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_jit_layout_base() -> Ptr {
    LAYOUT.lock().unwrap().jit.base as Ptr
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_mod_rtld_slot(page_out: *mut usize) -> *mut u8 {
    let layout = LAYOUT.lock().unwrap();
    if layout.startup.base != 0 && !page_out.is_null() {
        unsafe { page_out.write(layout.page) };
    }
    layout.startup.base as *mut u8
}

pub(super) unsafe fn jit_layout_init() {
    let dir = dm_jit_serve_dir();
    if dir.is_null() {
        return;
    }
    unsafe {
        let mut path = [0; 1100];
        snprintf(path.as_mut_ptr(), path.len(), c"%s/jit.tsv".as_ptr(), dir);
        let f = fopen(path.as_ptr(), c"r".as_ptr());
        if f.is_null() {
            die!("DM_JIT_SERVE: no %s", path.as_ptr());
        }
        let mut line = [0; 512];
        let (mut rx, mut ro, mut img) = (0usize, 0usize, 0usize);
        let mut modules = Vec::new();
        let mut span = 0;
        while !fgets(line.as_mut_ptr(), line.len() as i32, f).is_null() {
            let s = line.as_ptr();
            if sscanf(
                s,
                c"layout\t%llx\t%llx\t%llx".as_ptr(),
                &mut rx,
                &mut ro,
                &mut img,
            ) == 3
            {
                continue;
            }
            if CStr::from_ptr(s).to_bytes().starts_with(b"req\t") {
                break;
            }
            let mut nm = [0 as c_char; 32];
            let (mut off, mut size, mut pre) = (0usize, 0usize, 0usize);
            if modules.len() < 256
                && sscanf(
                    s,
                    c"mod\t%31s\t%llx\t%llx\t%llx".as_ptr(),
                    nm.as_mut_ptr(),
                    &mut off,
                    &mut size,
                    &mut pre,
                ) == 4
            {
                // A fixed mapping must lie entirely in this reservation.
                let Some(end) = off.checked_add(size).filter(|_| off >= pre) else {
                    die!("jit layout: invalid module range for %s", nm.as_ptr());
                };
                let mut name = [0; 16];
                strlcpy(name.as_mut_ptr(), nm.as_ptr(), name.len());
                modules.push(JitModule {
                    name,
                    off,
                    size,
                    pre,
                });
                span = span.max(end);
            }
        }
        fclose(f);
        if rx == 0 || modules.is_empty() {
            die!("%s: no layout", path.as_ptr());
        }
        let base = mmap(ptr::null_mut(), span, 0, ANON_PRIVATE, -1, 0);
        if base as usize == usize::MAX {
            die!("jit layout: cannot reserve %#llx bytes", span);
        }
        let count = modules.len() as i32;
        {
            let mut layout = LAYOUT.lock().unwrap();
            layout.jit = Span {
                base: base as usize,
                len: span,
            };
            layout.modules = modules;
        }
        log!(
            "jit layout (%s): code memory and %d modules in %#llx bytes at %p",
            path.as_ptr(),
            count,
            span,
            base
        );
    }
}

fn cstr(bytes: &[c_char]) -> &CStr {
    // Module names and paths come from strlcpy or snprintf.
    let raw = unsafe { std::slice::from_raw_parts(bytes.as_ptr().cast(), bytes.len()) };
    CStr::from_bytes_until_nul(raw).unwrap()
}

fn jit_slot(m: &Module, size: usize, pre: usize) -> Option<usize> {
    let layout = LAYOUT.lock().unwrap();
    if layout.modules.is_empty() {
        return None;
    }
    let name = cstr(&m.name);
    let slot = layout.modules.iter().find(|row| cstr(&row.name) == name)?;
    if slot.size != size || slot.pre != pre {
        unsafe {
            die!(
                "jit layout: %s is %#llx + %#llx bytes here, %#llx + %#llx in the image: rebuild the image (dm/tools/jit_capture.py)",
                m.name.as_ptr(),
                size,
                pre,
                slot.size,
                slot.pre
            );
        }
    }
    Some(layout.jit.base + slot.off)
}

struct ImageFile {
    path: [c_char; 1024],
    file: File,
    size: usize,
}

fn image_path(dir: &CStr, name: &CStr, suffix: &CStr) -> [c_char; 1024] {
    let mut path = [0; 1024];
    unsafe {
        snprintf(
            path.as_mut_ptr(),
            path.len(),
            c"%s/%s%s".as_ptr(),
            dir.as_ptr(),
            name.as_ptr(),
            suffix.as_ptr(),
        );
    }
    path
}

fn as_path(bytes: &[c_char; 1024]) -> &Path {
    let path = cstr(bytes);
    Path::new(OsStr::from_bytes(path.to_bytes()))
}

impl ImageFile {
    fn open(dir: &CStr, name: &CStr, suffix: &CStr) -> Self {
        let path = image_path(dir, name, suffix);
        let Ok(file) = File::open(as_path(&path)) else {
            unsafe { die!("open %s", path.as_ptr()) }
        };
        let Ok(stat) = file.metadata() else {
            unsafe { die!("read %s", path.as_ptr()) }
        };
        Self {
            path,
            file,
            size: stat.len() as usize,
        }
    }

    fn read(&mut self, bytes: &mut [u8]) {
        if self.file.read_exact(bytes).is_err() {
            unsafe { die!("read %s", self.path.as_ptr()) }
        }
    }

    // Destinations are checked subranges of fresh RW pages, or calloc's
    // initialized index. Reading in place avoids a full-size temporary copy.
    unsafe fn read_into(&mut self, dst: *mut u8, len: usize) {
        if len != 0 {
            self.read(unsafe { std::slice::from_raw_parts_mut(dst, len) });
        }
    }
}

// Leave three pages for the rtld stand-in, then a guard before each module
// and one after the last. JIT slots live in their own reservation.
pub(super) unsafe fn mod_span_init(n: i32) {
    if n <= 0 {
        return;
    }
    let pg = unsafe { getpagesize() }.max(PAGE as i32) as usize;
    let mut slots = Vec::new();
    if slots.try_reserve_exact(n as usize).is_err() {
        return;
    }
    let mut total = 4 * pg;
    for i in 0..n as usize {
        let m = unsafe { &*g_mod.add(i) };
        let pre = m.patch_off.min(0).unsigned_abs() as usize;
        let size = if pre != 0 {
            m.image_size
        } else {
            let dir = unsafe { CStr::from_ptr(m.dir) };
            let path = image_path(dir, cstr(&m.name), c".patched.bin");
            let Ok(stat) = fs::metadata(as_path(&path)) else {
                continue;
            };
            if stat.len() == 0 {
                continue;
            }
            (stat.len() as usize).next_multiple_of(PAGE)
        };
        if jit_slot(m, size, pre).is_some() {
            continue;
        }
        let Some(span) = pre
            .checked_add(size)
            .and_then(|n| n.checked_next_multiple_of(pg))
        else {
            return;
        };
        slots.push((i, total, span));
        let Some(next) = total.checked_add(span).and_then(|n| n.checked_add(pg)) else {
            return;
        };
        total = next;
    }
    if slots.is_empty() {
        return;
    }
    unsafe {
        let base = mmap(ptr::null_mut(), total, 0, ANON_PRIVATE, -1, 0).cast::<u8>();
        if base as usize == usize::MAX {
            return;
        }
        for (i, off, span) in slots {
            let m = &mut *g_mod.add(i);
            m.span_slot = base.add(off);
            m.span_len = span;
        }
        let mut layout = LAYOUT.lock().unwrap();
        layout.startup = Span {
            base: base as usize,
            len: total,
        };
        layout.page = pg;
    }
}

// The prepared image may target a much smaller iPhone alias region. Only
// restore the original bytes after validating every listed range and value.
unsafe fn undo_alias_cuts(m: &Module) {
    if m.n_alias_cut == 0 {
        return;
    }
    unsafe {
        let name = m.name.as_ptr();
        let keep = getenv(c"DM_KEEP_ALIAS_CUTS".as_ptr());
        if !keep.is_null() && !matches!(CStr::from_ptr(keep).to_bytes(), b"" | b"0") {
            log!(
                "%s: %d cuts for a small alias region kept (DM_KEEP_ALIAS_CUTS=%s)",
                name,
                m.n_alias_cut,
                keep
            );
            return;
        }
        let game = &*dm_game_cur();
        if game.mem_39bit != 0 {
            log!(
                "%s: %d cuts for a small alias region kept (mem_39bit keeps the guest block below 2^39)",
                name,
                m.n_alias_cut
            );
            return;
        }
        let mut alias = SWITCH_ALIAS.max(game.mem_alias as usize);
        let value = getenv(c"DM_ALIAS_SIZE".as_ptr());
        if !value.is_null() && *value != 0 {
            alias = strtoull(value, ptr::null_mut(), 0) as usize;
            if alias < 0x1000_0000 || !alias.is_multiple_of(getpagesize() as usize) {
                die!(
                    "DM_ALIAS_SIZE %s: at least 256 MB, in whole host pages",
                    value
                );
            }
        }
        if alias < SWITCH_ALIAS {
            log!(
                "%s: %d cuts for a small alias region kept (alias region %#zx, needs %#llx to restore)",
                name,
                m.n_alias_cut,
                alias,
                SWITCH_ALIAS
            );
            return;
        }
        let Some(cuts) = m.alias_cut.get(..m.n_alias_cut as usize) else {
            die!("%s: invalid ALIAS_CUT count", name);
        };
        for cut in cuts {
            let n = cut.len as usize;
            if n > cut.cut.len()
                || cut.off > m.text_end
                || n > m.text_end - cut.off
                || std::slice::from_raw_parts(m.base.add(cut.off), n) != &cut.cut[..n]
            {
                die!(
                    "%s: the cut at %#llx does not hold the bytes its ALIAS_CUT row names",
                    name,
                    cut.off
                );
            }
        }
        for cut in cuts {
            ptr::copy_nonoverlapping(cut.orig.as_ptr(), m.base.add(cut.off), cut.len as usize);
        }
        log!(
            "%s: %d cuts for a small alias region undone (alias region %#zx)",
            name,
            m.n_alias_cut,
            alias
        );
    }
}

// The header describes a dense ARM translation table optionally followed
// by sorted Thumb (odd guest PC, translated byte offset) pairs.
unsafe fn arm32_index(m: &mut Module, dir: &CStr, code: *mut u8, code_size: usize) {
    unsafe {
        let name = m.name.as_ptr();
        let mut idx = ImageFile::open(dir, cstr(&m.name), c".tr.idx");
        let Some(size) = idx.size.checked_sub(16) else {
            die!("%s: short tr.idx", name);
        };
        let mut hdr = [0u32; 4];
        idx.read_into(hdr.as_mut_ptr().cast(), 16);
        let [magic, version, text, translated] = hdr;
        if magic != 0x3233_5241 || version != 1 {
            die!("%s: bad tr.idx magic/version", name);
        }
        let text_size = text as usize;
        if text & 3 != 0
            || text_size > m.size
            || text_size > size
            || translated as usize > code_size
        {
            die!("%s: invalid ARM index", name);
        }
        let extra = size - text_size;
        if !extra.is_multiple_of(8) || extra / 8 > text_size / 2 {
            die!("%s: invalid Thumb index size", name);
        }
        let index = calloc(1, size.max(1));
        if index.is_null() {
            die!("%s: cannot allocate tr.idx", name);
        }
        idx.read_into(index, size);
        let entries =
            std::slice::from_raw_parts(index.add(text_size).cast::<[u32; 2]>(), extra / 8);
        let mut previous = 0;
        for &[pc, offset] in entries {
            if pc & 1 == 0
                || pc >= text
                || pc <= previous
                || offset & 3 != 0
                || offset >= translated
            {
                die!("%s: bad Thumb index entry at %#x", name, pc);
            }
            previous = pc;
        }
        m.tr_off = index.cast();
        m.arm32_desc = Arm32Desc {
            guest_base: m.guest_base32,
            text_size: text,
            tr_base: code,
            tr_off: m.tr_off,
            name,
            image_size: m.size as u32,
            thumb_count: entries.len() as u32,
        };
        arm32_register_module(&raw mut m.arm32_desc);
    }
}

unsafe fn map_image32(m: &mut Module, dir: &CStr) {
    unsafe {
        if g_is_arm32 == 0 {
            g_is_arm32 = 1;
            arm32_runtime_init();
        }
        let name = m.name.as_ptr();
        let mut layout = LAYOUT.lock().unwrap();
        let guest = layout.next32;
        let Some(size) = m
            .image_size
            .checked_next_multiple_of(0x10000)
            .filter(|&size| size <= ARM_END - guest)
        else {
            die!("arm32: modules exceed %#x", ARM_END as u32);
        };
        layout.next32 += size;
        drop(layout);
        m.guest_base32 = guest as u32;
        m.size = size;
        m.base = g_guest32_base.add(guest);
        if mprotect(m.base.cast(), size, RW) != 0 {
            die!("%s arm32 mprotect image (errno %d)", name, *__error());
        }
        let mut raw = ImageFile::open(dir, cstr(&m.name), c".bin");
        if raw.size > size {
            die!(
                "%s: .bin %#zx > image_size %#zx",
                raw.path.as_ptr(),
                raw.size,
                size
            );
        }
        raw.read_into(m.base, raw.size);
        drop(raw);

        // Translated code expects its guest base one page before entry.
        let mut tr = ImageFile::open(dir, cstr(&m.name), c".tr.bin");
        let pad = tr.size.next_multiple_of(PAGE);
        let map = mmap(ptr::null_mut(), PAGE + pad, RW, ANON_PRIVATE, -1, 0).cast::<u8>();
        if map as usize == usize::MAX {
            die!("%s arm32 mmap tr (%#zx)", name, pad);
        }
        map.cast::<u32>().write(m.guest_base32);
        let code = map.add(PAGE);
        tr.read_into(code, tr.size);
        if mprotect(map.cast(), PAGE, 1) != 0 {
            die!("%s arm32 mprotect meta_page", name);
        }
        if mprotect(code.cast(), pad, RX) != 0 {
            die!("%s arm32 mprotect tr_code", name);
        }
        sys_icache_invalidate(code.cast(), pad);
        m.tr_map = map;
        m.tr_map_size = PAGE + pad;
        arm32_index(m, dir, code, tr.size);
        log!(
            "%s (arm32): guest %#x +%#zx  tr %p +%#zx",
            name,
            m.guest_base32,
            size,
            code,
            pad
        );
    }
}

pub(super) unsafe fn map_image(module: *mut Module, dir: Text) {
    unsafe {
        let m = &mut *module;
        let dir = CStr::from_ptr(dir);
        if m.is_arm32 != 0 {
            map_image32(m, dir);
            return;
        }
        let name = m.name.as_ptr();
        let mut raw = ImageFile::open(dir, cstr(&m.name), c".patched.bin");
        let pre = m.patch_off.min(0).unsigned_abs() as usize;
        let (fl, bl) = (m.file_image_len, m.back_len);
        let mut front_bytes = 0;
        if pre != 0 {
            // File order for a front patch is initialized image, front patch,
            // optional back patch. Leave the BSS anonymous unless requested.
            let Some(len) = raw.size.checked_sub(fl).and_then(|n| n.checked_sub(bl)) else {
                die!(
                    "%s is shorter than FILE_IMAGE_LEN %#llx + BACK_LEN %#llx",
                    raw.path.as_ptr(),
                    fl,
                    bl
                );
            };
            front_bytes = len;
            m.size = m.image_size;
            m.patch_len = len.next_multiple_of(PAGE);
            if m.patch_len > pre {
                die!(
                    "%s patch area of %#llx bytes does not fit in the %#llx before the base",
                    raw.path.as_ptr(),
                    m.patch_len,
                    pre
                );
            }
            if fl > m.size
                || m.key_page_off > m.size
                || (bl != 0 && (m.back_off > m.size || bl > m.size - m.back_off))
            {
                die!("%s: invalid front patch image layout", name);
            }
        } else {
            m.size = raw.size.next_multiple_of(PAGE);
        }
        let Some(total) = pre
            .checked_add(m.size)
            .filter(|&n| n <= isize::MAX as usize)
        else {
            die!("%s: invalid image size", name);
        };
        let rx = m.text_end.checked_next_multiple_of(PAGE);
        let Some(rx) = rx.filter(|&rx| rx <= m.size) else {
            die!("%s mprotect text", name);
        };
        let start = if let Some(base) = jit_slot(m, m.size, pre) {
            (base - pre) as Ptr
        } else if m.span_len >= total && !m.span_slot.is_null() {
            m.span_slot.cast()
        } else {
            ptr::null_mut()
        };
        let flags = ANON_PRIVATE | if start.is_null() { 0 } else { FIXED };
        let area = mmap(start, total, RW, flags, -1, 0).cast::<u8>();
        if area as usize == usize::MAX {
            if pre != 0 {
                die!("%s mmap %#llx", name, total);
            }
            die!("%s mmap", name);
        }
        m.base = area.add(pre);
        if pre != 0 {
            raw.read_into(m.base, fl);
            raw.read_into(area, front_bytes);
            if bl != 0 {
                raw.read_into(m.base.add(m.back_off), bl);
            }
            if m.nro == 0 && m.key_page_off > fl {
                dm_guest_file_map_bss(name, m.base.add(fl).cast(), m.key_page_off - fl);
            }
        } else {
            raw.read_into(m.base, raw.size);
        }
        drop(raw);
        install_key_page(m);
        undo_alias_cuts(m);
        if pre != 0 && bl != 0 && mprotect(m.base.add(m.back_off).cast(), bl, RX) != 0 {
            die!("%s mprotect back patch", name);
        }
        if mprotect(m.base.cast(), rx, RX) != 0 {
            die!("%s mprotect text", name);
        }
        if pre != 0 {
            if mprotect(area.cast(), m.patch_len, RX) != 0 {
                die!("%s mprotect patch", name);
            }
            if pre > m.patch_len
                && mprotect(area.add(m.patch_len).cast(), pre - m.patch_len, 0) != 0
            {
                die!("%s mprotect gap", name);
            }
        } else {
            let off = m.patch_off as usize & !(PAGE - 1);
            if off > m.size || mprotect(m.base.add(off).cast(), m.size - off, RX) != 0 {
                die!("%s mprotect patch", name);
            }
        }
    }
}

pub(super) unsafe fn unmap_image(module: *mut Module) {
    unsafe {
        let m = &mut *module;
        if m.is_arm32 != 0 {
            // The ARM runtime owns the guest window. The loader owns the
            // separate code mapping and the translation index it published.
            if !m.tr_map.is_null() && m.tr_map_size != 0 {
                munmap(m.tr_map.cast(), m.tr_map_size);
                m.tr_map = ptr::null_mut();
                m.tr_map_size = 0;
            }
            free(m.tr_off.cast());
            m.tr_off = ptr::null_mut();
        } else if !m.base.is_null() && m.size != 0 {
            let pre = m.patch_off.min(0).unsigned_abs() as usize;
            let start = m.base.sub(pre);
            let layout = LAYOUT.lock().unwrap();
            // Keep whole spans reserved until teardown_spans. Unmapping
            // individual slots first would also unmap any reuse of the holes.
            if !layout.jit.contains(start.addr()) && !layout.startup.contains(start.addr()) {
                munmap(start.cast(), m.size + pre);
            }
        }
        m.base = ptr::null_mut();
        m.size = 0;
        m.loaded.store(0, SeqCst);
    }
}

pub(super) unsafe fn teardown_spans() {
    let mut layout = LAYOUT.lock().unwrap();
    unsafe {
        layout.jit.release();
        layout.startup.release();
    }
    layout.modules.clear();
    layout.page = 0;
    layout.next32 = ARM_START;
}
