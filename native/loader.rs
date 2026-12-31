// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! macOS module loader. Mapping, parsing and initial relocation happen
//! before guest execution. The host joins guest threads before teardown.
//! At run time only activation, data pages and binding counts can change.
include!("loader_abi.rs");
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

#[path = "loader_force.rs"]
mod force;
#[path = "loader_layout.rs"]
mod layout;
#[path = "loader_maps.rs"]
mod maps;
#[path = "loader_reloc.rs"]
mod reloc;
#[path = "loader_sdk.rs"]
mod sdk;
use layout::{install_key_page, read_layout, register_gates};
use maps::map_image;
use reloc::{rebind, relocate};

unsafe extern "C" {
    static mut g_flag: [i32; 6];
    fn pthread_key_create(key: *mut usize, destructor: Option<unsafe extern "C" fn(Ptr)>) -> i32;
    fn pthread_setspecific(key: usize, value: *const c_void) -> i32;
    fn now_ns() -> u64;
    fn dm_gates_teardown();
    fn arm32_teardown();
    fn arm32_call(addr: u32, r0: u32, r1: u32, r2: u32, r3: u32) -> u32;
    fn dm_exl_sync_all();
    fn hlecount_seal();
    fn svc_nro_deactivate(m: Ptr) -> i32;
    fn strndup(s: Text, len: usize) -> *mut c_char;
    fn ferror(file: Ptr) -> i32;
    fn fseek(file: Ptr, off: i64, whence: i32) -> i32;
    fn malloc(n: usize) -> Ptr;
    fn strcmp(a: Text, b: Text) -> i32;
}

// Process-lifetime pthread TSD slots, reused across sessions. No thread
// can observe partially constructed slots during the single-threaded load.
unsafe fn create_keys() {
    unsafe {
        if g_key18 == 0 {
            for slot in [
                &raw mut g_key18,
                &raw mut g_keytls,
                &raw mut g_keytlr,
                &raw mut g_keygate,
            ] {
                if pthread_key_create(slot, None) != 0 {
                    die!("cannot create the host key");
                }
            }
        }
        log!(
            "key numbers K18=%lu KTLS=%lu KTLR=%lu KGATE=%lu",
            g_key18,
            g_keytls,
            g_keytlr,
            g_keygate
        );
    }
}

unsafe fn tsd_check(m: *mut Module) {
    unsafe {
        pthread_setspecific(g_key18, 0x1234usize as *const c_void);
        let base: usize;
        core::arch::asm!("mrs {}, tpidrro_el0",out(reg) base, options(nostack,preserves_flags));
        let slots = (*m).base.add((*m).key_page_off).cast::<usize>();
        let offset = *slots.add((*m).key_idx[0] as usize);
        if ptr::read_volatile(((base & !7) as *const usize).add(offset / 8)) != 0x1234 {
            die!("TSD layout mismatch");
        }
        pthread_setspecific(g_key18, ptr::null());
    }
}

// SAFETY: callers supply a published module pointer. Bounds here refer to
// its image, excluding a separate front patch reservation. No references
// span guest data writes, which can also happen during lazy rebinding.
#[inline]
unsafe fn image<T>(m: *mut Module, off: usize, count: usize) -> *mut T {
    unsafe {
        if off > (*m).size || count > ((*m).size - off) / size_of::<T>() {
            die!("%s: module metadata out of range", (*m).name.as_ptr());
        }
        (*m).base.add(off).cast()
    }
}

unsafe fn dynamic(m: *mut Module, mut visit: impl FnMut(usize, usize)) {
    unsafe {
        let arm = (*m).is_arm32 != 0;
        let mut off = (if arm {
            (*m).dyn32 as usize
        } else {
            (*m).dynamic as usize
        })
        .wrapping_sub((*m).base as usize);
        loop {
            let (tag, value) = if arm {
                let d = image::<Dynamic<u32>>(m, off, 1).read_unaligned();
                off += 8;
                (d.tag as usize, d.value as usize)
            } else {
                let d = image::<Dynamic<usize>>(m, off, 1).read_unaligned();
                off += 16;
                (d.tag, d.value)
            };
            if tag == 0 {
                break;
            }
            visit(tag, value);
        }
    }
}

unsafe fn parse_dynamic(m: *mut Module) {
    unsafe {
        let header = image::<u32>(m, 4, 1).read_unaligned() as usize;
        let mod0 = image::<u8>(m, header, 16);
        if mod0.cast::<[u8; 4]>().read() != *b"MOD0" {
            die!("%s: no MOD0", (*m).name.as_ptr());
        }
        let arm = (*m).is_arm32 != 0;
        let end = header as i64 + mod0.add(12).cast::<i32>().read_unaligned() as i64;
        let limit = if arm { (*m).size } else { (*m).key_page_off };
        if end > 0 && end as usize <= limit {
            (*m).guest_size = (end as usize).next_multiple_of(4096);
        }
        let dyn_off =
            header.wrapping_add_signed(mod0.add(4).cast::<i32>().read_unaligned() as isize);
        if arm {
            (*m).dyn32 = image(m, dyn_off, 1);
        } else {
            (*m).dynamic = image(m, dyn_off, 1);
        }
        let (mut hash, mut names, mut symbols) = (0, None, None);
        dynamic(m, |tag, v| match tag {
            4 if arm => hash = v,   // DT_HASH
            5 => names = Some(v),   // DT_STRTAB
            6 => symbols = Some(v), // DT_SYMTAB
            12 => (*m).init = v,
            13 => (*m).fini = v,
            25 => (*m).init_array = v,
            27 => (*m).init_arraysz = v,
            _ => (),
        });
        if let (Some(st), Some(sym)) = (names, symbols) {
            (*m).strtab = image(m, st, 0);
            let width = if arm {
                size_of::<Sym32>()
            } else {
                size_of::<Sym64>()
            };
            let count = if hash != 0 {
                image::<u32>(m, hash, 2).add(1).read_unaligned() as usize
            } else {
                st.wrapping_sub(sym) / width
            };
            if arm {
                (*m).symtab32 = image(m, sym, count);
            } else {
                (*m).symtab = image(m, sym, count);
            }
            (*m).nsym = count as u32;
        } else if names.is_some() || symbols.is_some() {
            die!("%s: incomplete dynamic symbol table", (*m).name.as_ptr());
        }
        build_symhash(m);
    }
}

// This FNV-1a layout is visible through module_t::symh. Keep the first
// definition on duplicates, exactly like the linear lookup fallback.
fn sym_hash(name: &CStr) -> u32 {
    name.to_bytes()
        .iter()
        .fold(2166136261, |h, &b| (h ^ b as u32).wrapping_mul(16777619))
}

unsafe fn symbol(m: *mut Module, i: u32) -> Sym64 {
    unsafe {
        if i >= (*m).nsym {
            die!("%s: symbol index out of range", (*m).name.as_ptr());
        }
        if (*m).is_arm32 == 0 {
            return (*m).symtab.add(i as usize).read_unaligned();
        }
        let s = (*m).symtab32.add(i as usize).read_unaligned();
        Sym64 {
            st_name: s.st_name,
            st_info: s.st_info,
            st_other: s.st_other,
            st_shndx: s.st_shndx,
            st_value: s.st_value as usize,
            st_size: s.st_size as usize,
        }
    }
}
unsafe fn symbol_name(m: *mut Module, s: &Sym64) -> Text {
    unsafe { (*m).strtab.add(s.st_name as usize) }
}
unsafe fn build_symhash(m: *mut Module) {
    unsafe {
        let cap = ((*m).nsym as usize * 2).max(16).next_power_of_two();
        if cap > u32::MAX as usize {
            die!("%s: too many symbols", (*m).name.as_ptr());
        }
        (*m).symh = calloc(cap, size_of::<u32>()).cast();
        if (*m).symh.is_null() {
            die!("%s: symbol index allocation failed", (*m).name.as_ptr());
        }
        let mask = cap as u32 - 1;
        (*m).symh_mask = mask;
        for i in 1..(*m).nsym {
            let s = symbol(m, i);
            let off = (*m).strtab as usize - (*m).base as usize + s.st_name as usize;
            let name = image::<c_char>(m, off, 1);
            // Bound C-string scans to the mapped image even for imports.
            if strnlen(name, (*m).size - off) == (*m).size - off {
                die!("%s: unterminated symbol name", (*m).name.as_ptr());
            }
            if s.st_shndx == 0 {
                continue;
            }
            let mut bucket = sym_hash(CStr::from_ptr(name)) & mask;
            loop {
                let entry = (*m).symh.add(bucket as usize);
                if *entry == 0 {
                    *entry = i;
                    break;
                }
                if strcmp(symbol_name(m, &symbol(m, *entry)), name) == 0 {
                    break;
                }
                bucket = (bucket + 1) & mask;
            }
        }
    }
}

unsafe extern "C" {
    fn strnlen(name: Text, limit: usize) -> usize;
}

unsafe fn find_symbol(m: *mut Module, name: Text) -> Option<u32> {
    unsafe {
        if (*m).symh.is_null() {
            if (*m).is_arm32 != 0 {
                return None;
            }
            return (1..(*m).nsym).find(|&i| {
                let s = symbol(m, i);
                s.st_shndx != 0 && strcmp(symbol_name(m, &s), name) == 0
            });
        }
        let mask = (*m).symh_mask;
        let mut bucket = sym_hash(CStr::from_ptr(name)) & mask;
        loop {
            let i = *(*m).symh.add(bucket as usize);
            if i == 0 {
                return None;
            }
            if strcmp(symbol_name(m, &symbol(m, i)), name) == 0 {
                return Some(i);
            }
            bucket = (bucket + 1) & mask;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn module_sym(m: *mut Module, name: Text) -> Ptr {
    unsafe {
        let Some(i) = find_symbol(m, name) else {
            return ptr::null_mut();
        };
        (*m).base.wrapping_add(symbol(m, i).st_value).cast()
    }
}

// A local symbol with the same name cannot hide a later export.
unsafe fn module_find_export(m: *mut Module, name: Text) -> *const Sym64 {
    unsafe {
        if (*m).is_arm32 != 0 {
            return ptr::null();
        }
        if let Some(start) = find_symbol(m, name) {
            for i in start..(*m).nsym {
                let s = symbol(m, i);
                if s.st_shndx != 0
                    && s.st_info >> 4 != 0
                    && (i == start || strcmp(symbol_name(m, &s), name) == 0)
                {
                    return (*m).symtab.add(i as usize);
                }
            }
        }
        ptr::null()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn module_of(p: *const c_void) -> Ptr {
    unsafe {
        let addr = p as usize;
        for i in 0..g_nmod as usize {
            let m = g_mod.add(i);
            let base = (*m).base as usize;
            if addr.wrapping_sub(base) < (*m).size
                || ((*m).patch_off < 0
                    && addr.wrapping_sub(base.wrapping_add_signed((*m).patch_off as isize))
                        < (*m).patch_len)
            {
                return m.cast();
            }
        }
        ptr::null_mut()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_game_imports(prefix: Text) -> i32 {
    unsafe {
        let prefix = CStr::from_ptr(prefix).to_bytes();
        for i in 0..g_nmod as usize {
            let m = g_mod.add(i);
            if (*m).nro == 0 && strcmp((*m).name.as_ptr(), c"main".as_ptr()) != 0 {
                continue;
            }
            for j in 1..(*m).nsym {
                let s = symbol(m, j);
                if s.st_shndx == 0
                    && CStr::from_ptr(symbol_name(m, &s))
                        .to_bytes()
                        .starts_with(prefix)
                {
                    return 1;
                }
            }
        }
        0
    }
}

// Activation order is independent of image order. The vector stores
// addresses of stable module records owned by the current session.
#[derive(Default)]
struct Registry {
    order: Vec<usize>,
    forced: force::Index,
    refused: Vec<[u8; 32]>,
}
static MODULES: std::sync::LazyLock<RwLock<Registry>> =
    std::sync::LazyLock::new(|| RwLock::new(Registry::default()));
fn read_registry() -> RwLockReadGuard<'static, Registry> {
    MODULES.read().unwrap_or_else(|e| e.into_inner())
}
fn write_registry() -> RwLockWriteGuard<'static, Registry> {
    MODULES.write().unwrap_or_else(|e| e.into_inner())
}
unsafe fn loaded_sym(order: &[usize], name: Text) -> Ptr {
    unsafe {
        for &m in order {
            let p = module_sym(m as *mut Module, name);
            if !p.is_null() {
                return p;
            }
        }
        ptr::null_mut()
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn guest_sym(name: Text) -> Ptr {
    unsafe { loaded_sym(&read_registry().order, name) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn guest_next_sym(caller: *const c_void, name: Text) -> Ptr {
    unsafe {
        let registry = read_registry();
        let from = module_of(caller) as usize;
        let Some(i) = registry.order.iter().position(|&entry| entry == from) else {
            return ptr::null_mut();
        };
        for &entry in &registry.order[i + 1..] {
            let m = entry as *mut Module;
            let s = module_find_export(m, name);
            if !s.is_null() {
                return (*m).base.wrapping_add(s.read_unaligned().st_value).cast();
            }
        }
        ptr::null_mut()
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn guest_module_sym(base: usize, name: Text) -> Ptr {
    unsafe {
        for &entry in &read_registry().order {
            let m = entry as *mut Module;
            if (*m).base as usize == base {
                return module_sym(m, name);
            }
        }
        ptr::null_mut()
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn guest_lookup_symbol(name: Text) -> Ptr {
    unsafe {
        let registry = &mut *write_registry();
        let p = loaded_sym(&registry.order, name);
        if p.is_null() {
            return p;
        }
        let forced = registry.forced.lookup(&registry.order, name);
        if forced.is_null() { p } else { forced }
    }
}

// Manifest identities are the packer's existing 32-byte values. Retain
// the same refused rows separately, never allocating module slots for them.
#[unsafe(no_mangle)]
unsafe extern "C" fn nro_refused(id: *const u8) -> i32 {
    unsafe { read_registry().refused.contains(&*id.cast::<[u8; 32]>()) as i32 }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nro_find(id: *const u8) -> Ptr {
    unsafe {
        for i in 0..g_nmod as usize {
            let m = g_mod.add(i);
            if (*m).nro != 0 && (*m).sha256 == *id.cast::<[u8; 32]>() {
                return m.cast();
            }
        }
        ptr::null_mut()
    }
}

unsafe fn allocate_modules(n: i32, manifest: Ptr) -> usize {
    unsafe {
        let mut count = n;
        if count <= 0 {
            die!("no modules to load");
        }
        if !manifest.is_null() {
            let mut line = [0; 512];
            let mut name = [0; 16];
            while !fgets(line.as_mut_ptr(), 512, manifest).is_null() {
                if line[0] as u8 == b'#'
                    || sscanf(line.as_ptr(), c"%15s".as_ptr(), name.as_mut_ptr()) != 1
                    || strcmp(name.as_ptr(), c"refused".as_ptr()) == 0
                {
                    continue;
                }
                if count == i32::MAX {
                    die!("too many modules");
                }
                count += 1;
            }
            if ferror(manifest) != 0 || fseek(manifest, 0, 0) != 0 {
                die!("cannot read NRO manifest");
            }
        }
        g_mod = calloc(count as usize, size_of::<Module>()).cast();
        if g_mod.is_null() {
            die!("cannot allocate %d module slots", count);
        }
        count as usize
    }
}

unsafe fn preload_nros(registry: &mut Registry, dir: Text, file: Ptr, path: Text, capacity: usize) {
    if file.is_null() {
        return;
    }
    unsafe {
        let start = g_nmod;
        let mut data = 0usize;
        let mut line = [0; 512];
        while !fgets(line.as_mut_ptr(), 512, file).is_null() {
            if matches!(line[0] as u8, b'#' | b'\n') {
                continue;
            }
            let mut name = [0; 16];
            let mut hex = [0; 65];
            let mut size = 0u32;
            if sscanf(
                line.as_ptr(),
                c"%15s %64s %u".as_ptr(),
                name.as_mut_ptr(),
                hex.as_mut_ptr(),
                &raw mut size,
            ) != 3
                || CStr::from_ptr(hex.as_ptr()).to_bytes().len() != 64
            {
                die!("%s: bad row %s", path, line.as_ptr());
            }
            let mut id = [0u8; 32];
            for (i, byte) in id.iter_mut().enumerate() {
                sscanf(hex.as_ptr().add(2 * i), c"%2hhx".as_ptr(), byte as *mut u8);
            }
            if strcmp(name.as_ptr(), c"refused".as_ptr()) == 0 {
                if registry.refused.len() < 16 {
                    registry.refused.push(id);
                }
                continue;
            }
            if g_nmod as usize >= capacity {
                die!("%s: NRO manifest grew while loading", path);
            }
            let m = g_mod.add(g_nmod as usize);
            (*m).name = name;
            (*m).nro = 1;
            (*m).nro_size = size;
            (*m).sha256 = id;
            read_layout(m, dir);
            map_image(m, dir);
            parse_dynamic(m);
            register_gates(m, dir);
            let off = image::<u32>(m, 0x30, 1).read_unaligned() as usize;
            let len = image::<u32>(m, 0x34, 1).read_unaligned() as usize;
            if off != (*m).data_off || off > (*m).key_page_off || len > (*m).key_page_off - off {
                die!("%s: NRO data layout mismatch", (*m).name.as_ptr());
            }
            (*m).pristine_len = len;
            data += len;
            g_nmod += 1;
        }
        fclose(file);
        log!(
            "NRO: %d modules mapped (%s), loaded when the game asks; initialized data %.1f MB, snapshotted on first load",
            g_nmod - start,
            path,
            data as f64 / 1048576.0
        );
    }
}

// Only initialized data is snapshotted, on first activation. A reload
// restores that snapshot and zeroes the following bss, leaving code sealed.
unsafe fn reset_data(m: *mut Module) {
    unsafe {
        if (*m).loaded.load(SeqCst) != 0 {
            let suffix = if (*m).alone != 0 {
                c" alone (a JIT plugin whose environment was not destroyed)"
            } else {
                c""
            };
            die!(
                "NRO %s: loaded again while it is loaded%s",
                (*m).name.as_ptr(),
                suffix.as_ptr()
            );
        }
        let len = (*m).pristine_len;
        let data = (*m).base.add((*m).data_off);
        if (*m).pristine.is_null() {
            (*m).pristine = malloc(len.max(1)).cast();
            if (*m).pristine.is_null() {
                die!("%s: pristine data copy", (*m).name.as_ptr());
            }
            ptr::copy_nonoverlapping(data, (*m).pristine, len);
        }
        if (*m).loads != 0 {
            ptr::copy_nonoverlapping((*m).pristine, data, len);
            ptr::write_bytes(data.add(len), 0, (*m).key_page_off - (*m).data_off - len);
        }
        (*m).loads = (*m).loads.wrapping_add(1);
        (*m).loaded.store(1, SeqCst);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nro_load(m: *mut Module) {
    unsafe {
        let mut registry = write_registry();
        reset_data(m);
        registry.order.push(m as usize);
        relocate(&mut registry, m, false);
        let count = rebind(&mut registry, m, true);
        let loads = (*m).loads;
        drop(registry);
        log!(
            "NRO %s loaded (load %u, base %p): %u imports of the modules loaded before bound to it",
            (*m).name.as_ptr(),
            loads,
            (*m).base,
            count
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nro_load_alone(m: *mut Module) {
    unsafe {
        let mut registry = write_registry();
        reset_data(m);
        (*m).alone = 1;
        relocate(&mut registry, m, true);
    }
}

unsafe fn deactivate(m: *mut Module) {
    unsafe {
        if svc_nro_deactivate(m.cast()) == 0 {
            die!(
                "NRO %s: cannot unload while a mapped stack borrows its data",
                (*m).name.as_ptr()
            );
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nro_unload_alone(m: *mut Module) {
    unsafe {
        let registry = write_registry();
        if (*m).alone == 0 {
            die!(
                "NRO %s: unloaded alone but not loaded alone",
                (*m).name.as_ptr()
            );
        }
        deactivate(m);
        (*m).alone = 0;
        drop(registry);
        log!("NRO %s unloaded (it was loaded alone)", (*m).name.as_ptr());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nro_unload(m: *mut Module) {
    unsafe {
        let mut registry = write_registry();
        deactivate(m);
        if let Some(i) = registry.order.iter().position(|&addr| addr == m as usize) {
            registry.order.remove(i);
        }
        let count = rebind(&mut registry, m, false);
        drop(registry);
        log!(
            "NRO %s unloaded: %u imports that pointed into it bound again",
            (*m).name.as_ptr(),
            count
        );
    }
}

static mut MODULE_DIR: [c_char; 1024] = [0; 1024];
#[unsafe(no_mangle)]
extern "C" fn dm_module_dir() -> Text {
    (&raw const MODULE_DIR).cast()
}

static mut MANUAL_LOOKUP: Ptr = ptr::null_mut();
unsafe fn install_manual_lookup(m: *mut Module) {
    unsafe {
        if (*m).is_arm32 != 0 {
            return;
        }
        let symbol = module_find_export(
            m,
            c"_ZN2nn2ro6detail36g_pLookupGlobalManualFunctionPointerE".as_ptr(),
        );
        if symbol.is_null() {
            return;
        }
        let off = symbol.read_unaligned().st_value;
        if off >= (*m).data_off
            && off < (*m).key_page_off
            && (*m).key_page_off - off >= size_of::<Ptr>()
        {
            image::<*mut Ptr>(m, off, 1).write_unaligned(&raw mut MANUAL_LOOKUP);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn load_modules(dir: Text, names: *mut Text, n: i32) {
    unsafe {
        layout::g_fps_cut_active = 0;
        strlcpy((&raw mut MODULE_DIR).cast(), dir, 1024);
        let start = now_ns();
        let (mut mapping, mut parsing, mut gates) = (0u64, 0u64, 0u64);
        let mut path = [0; 1024];
        snprintf(path.as_mut_ptr(), 1024, c"%s/nro.tsv".as_ptr(), dir);
        let manifest = fopen(path.as_ptr(), c"r".as_ptr());
        let capacity = allocate_modules(n, manifest);
        let mut registry = Registry::default();
        if registry.order.try_reserve_exact(capacity).is_err() {
            die!("cannot allocate %d module slots", capacity as i32);
        }
        for i in 0..n as usize {
            let m = g_mod.add(i);
            let full = *names.add(i);
            let name = if let Some(pos) = CStr::from_ptr(full)
                .to_bytes()
                .iter()
                .rposition(|&b| b == b'/')
            {
                (*m).dir = strndup(full, pos);
                if (*m).dir.is_null() {
                    die!("module folder");
                }
                full.add(pos + 1)
            } else {
                (*m).dir = dm_module_dir();
                full
            };
            strlcpy((*m).name.as_mut_ptr(), name, 16);
            read_layout(m, (*m).dir);
        }
        create_keys();
        maps::jit_layout_init();
        if (*g_mod).is_arm32 == 0 {
            maps::mod_span_init(n);
        }
        for i in 0..n as usize {
            let m = g_mod.add(i);
            let t = now_ns();
            map_image(m, (*m).dir);
            mapping += now_ns() - t;
            if i == 0 && (*m).is_arm32 == 0 {
                tsd_check(m);
            }
            let t = now_ns();
            parse_dynamic(m);
            parsing += now_ns() - t;
            if (*m).is_arm32 == 0 {
                let t = now_ns();
                register_gates(m, (*m).dir);
                gates += now_ns() - t;
            }
            let external = (*m).dir != dm_module_dir();
            log!(
                "%s: base %p size %#zx%s%s",
                (*m).name.as_ptr(),
                (*m).base,
                (*m).size,
                if external {
                    c" from ".as_ptr()
                } else {
                    c"".as_ptr()
                },
                if external { (*m).dir } else { c"".as_ptr() }
            );
            (*m).loaded.store(1, SeqCst);
            registry.order.push(m as usize);
            g_nmod += 1;
        }
        registry.forced = force::Index::build(true).0;
        let t = now_ns();
        for i in 0..g_nmod as usize {
            let m = g_mod.add(i);
            relocate(&mut registry, m, false);
            install_manual_lookup(m);
        }
        let relocation = now_ns() - t;
        registry.forced.report();
        preload_nros(&mut registry, dir, manifest, path.as_ptr(), capacity);
        *write_registry() = registry;
        hlecount_seal();
        if g_flag[5] != 0 {
            log!(
                "① breakdown: mapping (read + copy + seal pages) %.1f ms, dynamic section parsing %.1f ms, gate registration %.1f ms, relocation + forced takeover %.1f ms, total %.1f ms",
                mapping as f64 / 1e6,
                parsing as f64 / 1e6,
                gates as f64 / 1e6,
                relocation as f64 / 1e6,
                (now_ns() - start) as f64 / 1e6
            );
        }
    }
}

// Dependencies occur later in the startup list. DT_INIT runs in reverse
// order so constructors can use the SDK and later modules immediately.
#[unsafe(no_mangle)]
unsafe extern "C" fn run_module_inits() {
    unsafe {
        for i in (0..g_nmod as usize).rev() {
            let m = g_mod.add(i);
            if (*m).init == 0 || (*m).nro != 0 {
                continue;
            }
            if (*m).is_arm32 != 0 {
                log!(
                    "%s (arm32): DT_INIT +%#llx (init_array %llu entries)",
                    (*m).name.as_ptr(),
                    (*m).init,
                    (*m).init_arraysz / 4
                );
                arm32_call((*m).guest_base32.wrapping_add((*m).init as u32), 0, 0, 0, 0);
            } else {
                log!(
                    "%s: DT_INIT +%#llx (init_array %llu entries)",
                    (*m).name.as_ptr(),
                    (*m).init,
                    (*m).init_arraysz / 8
                );
                let init: unsafe extern "C" fn() =
                    core::mem::transmute((*m).base.wrapping_add((*m).init));
                init();
                dm_exl_sync_all();
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_modules_teardown() {
    unsafe {
        dm_gates_teardown();
        *write_registry() = Registry::default();
        for i in 0..g_nmod as usize {
            let m = g_mod.add(i);
            free((*m).symh.cast());
            free((*m).pristine.cast());
            if !(*m).dir.is_null() && (*m).dir != dm_module_dir() {
                free((*m).dir.cast_mut().cast());
            }
            maps::unmap_image(m);
        }
        maps::teardown_spans();
        free(g_mod.cast());
        g_mod = ptr::null_mut();
        g_nmod = 0;
        sdk::reset();
        arm32_teardown();
        layout::reset();
        MANUAL_LOOKUP = ptr::null_mut();
    }
}
