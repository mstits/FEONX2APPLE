// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Mac guest plugin support. The loader runs discovery and publishes the
//! reserved rtld region before starting any guest code. The table of active
//! views is separate from the lock-free memory queries on the SVC path.
use std::{
    ffi::{CStr, CString, OsStr, c_char, c_void},
    fs,
    mem::{MaybeUninit, offset_of},
    os::unix::ffi::OsStrExt,
    path::Path,
    ptr,
    sync::{
        Mutex, MutexGuard,
        atomic::{
            AtomicBool, AtomicI32, AtomicUsize,
            Ordering::{Acquire, Relaxed, Release},
        },
    },
};

#[unsafe(no_mangle)]
pub static dm_exl_process_handle: u32 = 0xffff8001;

#[repr(C)]
struct Module {
    name: [u8; 16],
    _dir: MaybeUninit<usize>,
    base: usize,
    size: usize,
    _span: MaybeUninit<[u8; 24]>,
    text_end: usize,
    ro_off: usize,
    data_off: usize,
    key_page_off: usize,
    _tables: MaybeUninit<[u8; 2176]>,
    patch_off: isize,
    _dynamic: MaybeUninit<[u8; 176]>,
    nro: i32,
    loaded: AtomicI32,
    _runtime: MaybeUninit<[u8; 152]>,
}

#[repr(C)]
struct Changes {
    runs: *mut [u32; 2],
    count: i32,
    state: i32,
}
const _: () = {
    assert!(size_of::<Module>() == 2616 && align_of::<Module>() == 8);
    assert!(offset_of!(Module, base) == 24 && offset_of!(Module, size) == 32);
    assert!(offset_of!(Module, text_end) == 64 && offset_of!(Module, ro_off) == 72);
    assert!(offset_of!(Module, data_off) == 80 && offset_of!(Module, key_page_off) == 88);
    assert!(offset_of!(Module, patch_off) == 2272 && offset_of!(Module, nro) == 2456);
    assert!(offset_of!(Module, loaded) == 2460);
    assert!(size_of::<Changes>() == 16 && align_of::<Changes>() == 8);
};

unsafe extern "C" {
    static mut g_mod: *const Module;
    static mut g_nmod: i32;
    fn module_of(p: *const c_void) -> *mut c_void;
    fn dm_log(format: *const c_char, ...);
    fn dm_mod_rtld_slot(page: *mut usize) -> *mut u8;
    fn dm_guest_write_prepare(address: *mut c_void, len: usize);
    fn feo_exl_open(m: *const Module, changes: *mut Changes) -> *mut u8;
    fn feo_exl_changed(changes: *const Changes, offset: usize) -> i32;
    fn feo_exl_close(alias: *mut u8, bytes: usize, changes: *mut Changes);
    fn sys_icache_invalidate(address: *mut c_void, len: usize);
    fn getpagesize() -> i32;
    fn mprotect(address: *mut c_void, n: usize, protection: i32) -> i32;
    fn mmap(
        address: *mut c_void,
        n: usize,
        protection: i32,
        flags: i32,
        fd: i32,
        offset: i64,
    ) -> *mut c_void;
    fn munmap(address: *mut c_void, n: usize) -> i32;
    fn getenv(name: *const c_char) -> *mut c_char;
    fn strdup(s: *const c_char) -> *mut c_char;
    fn access(path: *const c_char, mode: i32) -> i32;
}

static PLUGINS: AtomicBool = AtomicBool::new(false);
static BASE: AtomicUsize = AtomicUsize::new(0);
static PAGE: AtomicUsize = AtomicUsize::new(0);
static OWNED: AtomicBool = AtomicBool::new(false);

fn modules() -> impl Iterator<Item = *const Module> {
    // SAFETY: called synchronously by the loader with a stable module table.
    let (start, len) = unsafe { (g_mod, g_nmod) };
    (0..if start.is_null() { 0 } else { len }).map(move |i| unsafe { start.add(i as usize) })
}
fn low(m: *const Module) -> usize {
    // SAFETY: only immutable loader fields are inspected.
    unsafe { (*m).base.wrapping_add_signed((*m).patch_off.min(0)) }
}
// Screen sixteen possible starts at a time using the two ends of the
// signature. A zero byte means both ends matched. Subtracting one per
// lane can flag neighbouring bytes too, so verify every candidate block
// against the entire signature. Never read beyond the read-only section.
fn has_signature(mut data: &[u8]) -> bool {
    const SIGNATURE: &[u8] = b"void exl::util::FindModules()";
    const LEN: usize = SIGNATURE.len();
    const FIRST: u128 = u128::from_ne_bytes([SIGNATURE[0]; 16]);
    const LAST: u128 = u128::from_ne_bytes([SIGNATURE[LEN - 1]; 16]);
    const ONES: u128 = u128::from_ne_bytes([1; 16]);
    const HIGH: u128 = u128::from_ne_bytes([128; 16]);
    while data.len() >= LEN + 15 {
        let first = u128::from_ne_bytes(data[..16].try_into().unwrap());
        let last = u128::from_ne_bytes(data[LEN - 1..LEN + 15].try_into().unwrap());
        let mismatch = (first ^ FIRST) | (last ^ LAST);
        if mismatch.wrapping_sub(ONES) & !mismatch & HIGH != 0
            && data[..LEN + 15].windows(LEN).any(|w| w == SIGNATURE)
        {
            return true;
        }
        data = &data[16..];
    }
    data.windows(LEN).any(|w| w == SIGNATURE)
}

fn has_plugin(m: *const Module) -> bool {
    // SAFETY: a loaded module owns the checked read-only span until teardown.
    unsafe {
        if (*m).nro != 0
            || (*m).loaded.load(Acquire) == 0
            || (*m).name.starts_with(b"main\0")
            || (*m).name.starts_with(b"sdk\0")
        {
            return false;
        }
        let (a, b) = ((*m).ro_off, (*m).data_off);
        if a == 0 || a >= b || b > (*m).key_page_off || b > (*m).size || (*m).base == 0 {
            return false;
        }
        let ro = std::slice::from_raw_parts(((*m).base + a) as *const u8, b - a);
        has_signature(ro)
    }
}
fn pagesize() -> usize {
    // SAFETY: Darwin reports the process page size.
    (unsafe { getpagesize() }).max(0x4000) as usize
}
const RW: i32 = 3;
const RX: i32 = 5;

fn reservation() -> Option<(*mut u8, usize, bool)> {
    // SAFETY: the loader offers three reserved pages or null. If startup
    // used independent images, accept only a separate, disjoint mapping.
    unsafe {
        let mut page = 0;
        let slot = dm_mod_rtld_slot(&mut page);
        if !slot.is_null() && page >= 4096 && mprotect(slot.cast(), 3 * page, RW) == 0 {
            return Some((slot, page, false));
        }
        let lowest = modules()
            .filter(|&m| (*m).loaded.load(Acquire) != 0)
            .map(low)
            .min()?;
        let page = pagesize();
        let len = 3 * page;
        for gap in (len..=0x1000_0000)
            .step_by(len)
            .take_while(|&gap| gap < lowest)
        {
            const PRIVATE_ANON: i32 = 0x1002;
            let p = mmap((lowest - gap) as *mut c_void, len, RW, PRIVATE_ANON, -1, 0);
            let at = p as usize;
            if at == usize::MAX {
                continue;
            }
            if !p.is_null()
                && at + len <= lowest
                && !modules()
                    .any(|m| (*m).base != 0 && at < (*m).base + (*m).size && low(m) < at + len)
            {
                return Some((p.cast(), page, true));
            }
            munmap(p, len);
        }
        None
    }
}

fn release(p: *mut u8, page: usize, owned: bool) {
    // SAFETY: the caller owns this live three-page mapping. Return borrowed
    // slots to the loader's original inaccessible state.
    unsafe {
        if owned {
            munmap(p.cast(), 3 * page);
        } else {
            mprotect(p.cast(), 3 * page, 0);
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_exl_fake_rtld() {
    if BASE.load(Acquire) != 0
        || modules().next().is_none()
        || (!PLUGINS.load(Relaxed) && !modules().any(has_plugin))
    {
        return;
    }
    let Some((slot, page, owned)) = reservation() else {
        unsafe {
            dm_log(c"[dm] [RED] exl: no room below the modules for a stand-in rtld; an exlaunch plugin will not find main".as_ptr())
        };
        return;
    };
    // SAFETY: reservation returned three writable, page-aligned pages.
    // Only a module header and path are needed for the loader walk.
    unsafe {
        slot.cast::<u32>().write(0x1400_0000);
        slot.add(4).cast::<u32>().write(page as u32);
        let ro = slot.add(page);
        ptr::copy_nonoverlapping(b"MOD0".as_ptr(), ro, 4);
        ro.add(32).cast::<u32>().write(0);
        ro.add(36).cast::<u32>().write(4);
        ptr::copy_nonoverlapping(c"rtld".as_ptr().cast(), ro.add(40), 5);
        if mprotect(slot.cast(), page, RX) != 0 || mprotect(ro.cast(), page, 1) != 0 {
            let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            dm_log(
                c"[dm] [RED] exl: mprotect failed for stand-in rtld at %p (errno=%d)".as_ptr(),
                slot,
                errno,
            );
            release(slot, page, owned);
            return;
        }
        OWNED.store(owned, Relaxed);
        PAGE.store(page, Relaxed);
        BASE.store(slot as usize, Release);
        dm_log(c"[dm] exl: stand-in rtld at %p, below the modules for an exlaunch plugin's module walk".as_ptr(),slot);
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_exl_rtld_base() -> usize {
    BASE.load(Acquire)
}
#[unsafe(no_mangle)]
extern "C" fn dm_exl_rtld_size() -> usize {
    if dm_exl_rtld_base() == 0 {
        0
    } else {
        3 * PAGE.load(Relaxed)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_exl_rtld_query(
    address: usize,
    base: *mut usize,
    size: *mut usize,
    state: *mut usize,
    perm: *mut usize,
) -> i32 {
    let b = dm_exl_rtld_base();
    let page = PAGE.load(Relaxed);
    let off = address.wrapping_sub(b);
    if b == 0 || off >= 3 * page {
        return 0;
    }
    let k = off / page;
    // SAFETY: QueryMemory supplies four writable 64-bit outputs.
    unsafe {
        base.write(b + k * page);
        size.write(page);
        state.write(if k == 2 { 4 } else { 3 });
        perm.write([5, 1, 3][k]);
    }
    1
}

// The shared code_write.h owns the alias and the rewriter's protection map.
// Never infer permission from a missing map. It must authorize the word.
struct Code {
    module: *const Module,
    changes: Changes,
    alias: *mut u8,
    bytes: usize,
    rx_end: usize,
}
// SAFETY: these records are unique, protected by VIEWS, and disposed before
// the loader releases its immutable module table.
unsafe impl Send for Code {}
impl Drop for Code {
    fn drop(&mut self) {
        // SAFETY: each call to the platform bridge is paired with one close.
        unsafe {
            feo_exl_close(self.alias, self.bytes, &mut self.changes);
        }
    }
}

struct View {
    dst: usize,
    src: usize,
    size: usize,
    snapshot: Vec<u32>,
}

struct Views {
    code: Vec<Code>,
    windows: Vec<View>,
    trace: Option<bool>,
}

static VIEWS: Mutex<Views> = Mutex::new(Views {
    code: Vec::new(),
    windows: Vec::new(),
    trace: None,
});
fn views() -> MutexGuard<'static, Views> {
    VIEWS.lock().unwrap_or_else(|e| e.into_inner())
}

fn module(src: usize) -> *const Module {
    // SAFETY: module_of classifies the guest address without dereferencing it.
    unsafe { module_of(src as *const c_void).cast() }
}

#[unsafe(no_mangle)]
extern "C" fn dm_exl_view_source_ok(src: usize, size: usize) -> i32 {
    if size == 0 || src.checked_add(size).is_none() {
        return 0;
    }
    let m = module(src);
    // SAFETY: loader metadata for a known module remains valid until teardown.
    unsafe {
        if m.is_null() || (*m).nro != 0 || (*m).loaded.load(Acquire) == 0 {
            return 0;
        }
        let bound = if (*m).key_page_off == 0 {
            (*m).size
        } else {
            (*m).key_page_off
        };
        let Some(offset) = src.checked_sub((*m).base) else {
            return 0;
        };
        i32::from(offset <= bound && size <= bound - offset)
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_exl_code_prepare(src: usize) {
    let m = module(src);
    // SAFETY: only the immutable loader fields of a known NSO are read.
    if m.is_null() || unsafe { (*m).nro != 0 } {
        return;
    }
    let need = |v: &Views| v.code.len() < 16 && !v.code.iter().any(|item| item.module == m);
    if !need(&views()) {
        return;
    }
    // Read the protection map before taking either the map or view lock.
    let mut changes = Changes {
        runs: ptr::null_mut(),
        count: 0,
        state: 0,
    };
    let page = pagesize();
    let record = unsafe {
        let alias = feo_exl_open(m, &mut changes);
        if alias.is_null() {
            dm_log(c"[dm] [RED] exl: no writable alias of %s: a plugin's hooks into it are not written".as_ptr(),(*m).name.as_ptr());
        }
        Code {
            module: m,
            changes,
            alias,
            bytes: (*m).size.next_multiple_of(page),
            rx_end: (*m).text_end.next_multiple_of(page),
        }
    };
    let mut v = views();
    if need(&v) && v.code.try_reserve(1).is_ok() {
        v.code.push(record);
    }
    // A record prepared concurrently but no longer needed drops after unlock.
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_exl_view_add(dst: usize, src: usize, size: usize) -> i32 {
    let mut snapshot = Vec::<u32>::new();
    let words = size / 4;
    if snapshot.try_reserve_exact(words).is_err() {
        unsafe {
            dm_log(c"[dm] [RED] exl: no memory for a %#llx-byte view's snapshot: refusing MapProcessMemory at %#llx".as_ptr(),size,dst)
        };
        return -1;
    }
    // SAFETY: the SVC dispatcher just initialized this page-aligned mapping
    // under the map lock. It retains ownership until the matching removal.
    unsafe {
        ptr::copy_nonoverlapping(dst as *const u32, snapshot.as_mut_ptr(), words);
        snapshot.set_len(words);
    }
    let mut v = views();
    if v.windows.len() >= 64 || v.windows.try_reserve(1).is_err() {
        drop(v);
        unsafe {
            dm_log(c"[dm] [RED] exl: more than %d writable views of code at once: refusing MapProcessMemory at %#llx".as_ptr(),64i32,dst)
        };
        return -1;
    }
    v.windows.push(View {
        dst,
        src,
        size,
        snapshot,
    });
    0
}

impl Views {
    fn sync(&mut self, idx: usize) {
        let view = &mut self.windows[idx];
        let m = module(view.src);
        let Some(code) = self
            .code
            .iter()
            .find(|c| c.module == m && !c.alias.is_null())
        else {
            return;
        };
        let trace = *self
            .trace
            .get_or_insert_with(|| unsafe { !getenv(c"DM_EXL_TRACE".as_ptr()).is_null() });
        // SAFETY: both guest ranges are retained by the dispatcher. Current
        // mappings are only synced while the view table is exclusively held.
        // Compare each view with its own snapshot to preserve overlapping
        // changes from shorter-lived views. Even refused words are consumed.
        unsafe {
            let Some(base) = view.src.checked_sub((*m).base) else {
                return;
            };
            if view.size > (*m).size.saturating_sub(base) {
                return;
            }
            let name = (*m).name.as_ptr();
            let (mut wrote, mut refused) = (0u32, 0u32);
            for (i, last) in view.snapshot.iter_mut().enumerate() {
                let word = (view.dst as *const u32).add(i).read_volatile();
                if *last == word {
                    continue;
                }
                *last = word;
                let off = base + i * 4;
                if off < code.rx_end && feo_exl_changed(&code.changes, off) != 0 {
                    if refused < 8 {
                        dm_log(c"[dm] [RED] exl: a plugin writes %s+%#llx, which the rewriter changed or moved (or changed.tsv is missing): not written".as_ptr(),name,off);
                    }
                    refused += 1;
                    continue;
                }
                let dest = (view.src as *mut u32).add(i);
                dm_guest_write_prepare(dest.cast(), 4);
                code.alias.add(off).cast::<u32>().write_volatile(word);
                if off < code.rx_end {
                    sys_icache_invalidate(dest.cast(), 4);
                }
                let got = dest.read_volatile();
                if got != word {
                    if refused < 8 {
                        dm_log(c"[dm] [RED] exl: %s+%#llx written through the alias but the code still reads %#x".as_ptr(),name,off,got);
                    }
                    refused += 1;
                    continue;
                }
                if trace && wrote < 4 {
                    dm_log(c"[dm] exl: %s+%#llx = %#x".as_ptr(), name, off, word);
                }
                wrote += 1;
            }
            if wrote != 0 || refused != 0 {
                let suffix = if refused > 0 {
                    c" (some refused, above)"
                } else {
                    c""
                };
                dm_log(
                    c"[dm] exl: %u words written into %s+%#llx..+%#llx%s".as_ptr(),
                    wrote,
                    name,
                    base,
                    base + view.size,
                    suffix.as_ptr(),
                );
            }
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_exl_view_remove(dst: usize, src: usize, size: usize) -> i32 {
    let mut v = views();
    let Some(idx) = v
        .windows
        .iter()
        .position(|w| (w.dst, w.src, w.size) == (dst, src, size))
    else {
        return 0;
    };
    v.sync(idx);
    v.windows.swap_remove(idx);
    1
}

#[unsafe(no_mangle)]
extern "C" fn dm_exl_sync_all() {
    let mut v = views();
    for i in 0..v.windows.len() {
        v.sync(i);
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_exl_teardown() {
    let mut v = views();
    v.windows.clear();
    v.code.clear();
    v.trace = None;
    drop(v);
    let base = BASE.swap(0, Acquire);
    if base != 0 {
        release(
            base as *mut u8,
            PAGE.load(Relaxed),
            OWNED.swap(false, Relaxed),
        );
    }
    PLUGINS.store(false, Relaxed);
}

// The loader supplies the enabled overlay roots. Keep their original byte
// spelling and order, including case-insensitive final /romfs components.
fn children(root: &[u8]) -> Vec<(u32, Vec<u8>)> {
    let Ok(entries) = fs::read_dir(Path::new(OsStr::from_bytes(root))) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for item in entries.flatten() {
        let file = item.file_name();
        let name = file.as_bytes();
        if name == b"main" {
            let path = CString::new(root).unwrap();
            unsafe {
                dm_log(c"[dm] [RED] exl: %s/main replaces the game's code, which is not supported: left out".as_ptr(),path.as_ptr());
            }
            continue;
        }
        let Some(digits) = name.strip_prefix(b"subsdk") else {
            continue;
        };
        if digits.is_empty()
            || name.len() >= 16
            || !digits.iter().all(u8::is_ascii_digit)
            || found.len() == 32
            || !item.path().is_file()
        {
            continue;
        }
        let index = digits
            .iter()
            .fold(0u32, |n, b| 10 * n + u32::from(*b - b'0'));
        found.push((index, name.to_vec()));
    }
    found.sort_unstable();
    found
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_exl_mod_modules(names: *mut *const c_char, n: i32, room: i32) -> i32 {
    if n < 1 || room < 0 || names.is_null() || n.checked_add(room).is_none() {
        return n;
    }
    let Some(overlays) = std::env::var_os("DM_ROMFS_OVERLAY") else {
        return n;
    };
    let mut count = n;
    for path in overlays
        .as_bytes()
        .split(|b| *b == b':')
        .filter(|p| !p.is_empty())
    {
        let mut root = &path[..path.len().min(1023)];
        while root.len() > 1 && root.ends_with(b"/") {
            root = &root[..root.len() - 1];
        }
        if let Some(i) = root.iter().rposition(|b| *b == b'/')
            && root[i + 1..].eq_ignore_ascii_case(b"romfs")
        {
            root = &root[..i];
        }
        let dir = [root, b"/exefs"].concat();
        for (_, name) in children(&dir) {
            // Paths from the environment and directory entries contain no
            // embedded NUL bytes. Return strdup memory so C callers can free it.
            let input = CString::new([&dir[..], b"/", &name].concat()).unwrap();
            let prefix = [&dir[..], b"/nxnative/", &name].concat();
            let ready = [b".patched.bin".as_slice(), b".fixups.tsv"]
                .iter()
                .all(|suffix| {
                    let p = CString::new([&prefix[..], suffix].concat()).unwrap();
                    unsafe { access(p.as_ptr(), 4) == 0 }
                });
            // SAFETY: the loader supplies n live, terminated names followed by
            // room spare slots. Move only the initialized suffix on insertion.
            unsafe {
                if !ready {
                    dm_log(c"[dm] [RED] exl: %s is not prepared (scripts/prepare_mod.py): the mod's code is left out".as_ptr(),input.as_ptr());
                    continue;
                }
                let active = std::slice::from_raw_parts(names, count as usize);
                let leaf = |p: &*const c_char| {
                    CStr::from_ptr(*p)
                        .to_bytes()
                        .rsplit(|b| *b == b'/')
                        .next()
                        .unwrap_or_default()
                };
                if active.iter().any(|s| leaf(s) == name) {
                    dm_log(
                        c"[dm] [RED] exl: %s has the name of a module already loaded: left out"
                            .as_ptr(),
                        input.as_ptr(),
                    );
                    continue;
                }
                if count - n == room {
                    dm_log(
                        c"[dm] [RED] exl: more than %d mod code plugins: %s left out".as_ptr(),
                        room,
                        input.as_ptr(),
                    );
                    continue;
                }
                let pos = active
                    .iter()
                    .position(|s| leaf(s) == b"sdk")
                    .unwrap_or(active.len());
                let path = strdup(CString::new(prefix).unwrap().as_ptr());
                if path.is_null() {
                    continue;
                }
                ptr::copy(names.add(pos), names.add(pos + 1), active.len() - pos);
                names.add(pos).write(path);
                count += 1;
                PLUGINS.store(true, Relaxed);
                dm_log(c"[dm] exl: mod code plugin %s".as_ptr(), input.as_ptr());
            }
        }
    }
    count
}
