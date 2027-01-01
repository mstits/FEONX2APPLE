// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Module creation, stage selection and runtime shader compilation.
//! Pipeline records borrow ShaderInfo beyond the shader module's lifetime.
//! Entries therefore stay at stable addresses until the host drains the queue
//! and destroys all live objects in vk_rt_teardown.
use crate::vk_table::{ShaderInfo, ShaderResource};
use std::{
    collections::BTreeMap,
    ffi::{CStr, c_char, c_void},
    fs, mem,
    os::unix::ffi::OsStrExt,
    path::PathBuf,
    ptr, slice,
    sync::{Arc, Mutex, Once, OnceLock},
};

type Id = *mut c_void;
type Key = [u8; 17];
type Error = [u8; 256];

#[repr(C)]
struct CreateInfo {
    tag: u32,
    next: Id,
    flags: u32,
    size: usize,
    code: *const u8,
}

#[repr(C)]
pub(crate) struct Module {
    pub(crate) info: *const ShaderInfo,
    pub(crate) runtime: *const c_void,
    pub(crate) function: Id,
    pub(crate) dual: Id,
    pub(crate) key: Key,
    pub(crate) tried_dual: i32,
}

// vk_spirv.h. Ownership of resources and the optional dual source can
// transfer directly to the cache since the two resource layouts agree.
#[repr(C)]
struct Translated {
    entry: Key,
    metal: [u8; 52],
    stage: i32,
    wg: [u16; 3],
    res: *mut ShaderResource,
    nres: i32,
    source: *mut u8,
    dual: *mut u8,
}
#[repr(C)]
struct Translation {
    entries: *mut Translated,
    count: i32,
    error: Error,
}

const _: () = {
    assert!(size_of::<Module>() == 56 && mem::offset_of!(Module, key) == 32);
    assert!(size_of::<CreateInfo>() == 40 && mem::offset_of!(CreateInfo, size) == 24);
    assert!(size_of::<Translated>() == 120 && size_of::<Translation>() == 272);
};

unsafe extern "C" {
    fn vk_spirv_translate(
        code: *const c_void,
        size: usize,
        key: *const u8,
        output: *mut Translation,
    ) -> i32;
    fn vk_spirv_free(output: *mut Translation);
    fn calloc(count: usize, size: usize) -> *mut u8;
    fn free(p: Id);
    fn objc_release(o: Id);
    fn dm_log(format: *const c_char, ...);
    fn feo_vk_shader_key(data: *const u8, len: usize, key: *mut u8);
    fn feo_vk_shader_offline(key: *const u8) -> *const ShaderInfo;
    fn feo_vk_shader_track(module: *mut Module, ready: i32);
    fn feo_vk_shader_drop(module: *mut Module);
}
unsafe extern "C-unwind" {
    fn feo_vk_shader_init() -> Id;
    fn feo_vk_shader_compile(src: *const u8, error: *mut u8) -> Id;
    fn feo_vk_shader_function(module: *mut Module, library: Id);
}

impl Drop for Translation {
    fn drop(&mut self) {
        unsafe { vk_spirv_free(self) }
    }
}

struct Entry {
    info: ShaderInfo,
    library: Id,
    dual_source: *mut u8,
    dual_library: OnceLock<Id>,
}
impl Drop for Entry {
    fn drop(&mut self) {
        // The ARC bridge hands off +1 references, including on cache races.
        unsafe {
            objc_release(self.library);
            if let Some(&dual) = self.dual_library.get()
                && !dual.is_null()
            {
                objc_release(dual);
            }
            free(self.info.res.cast());
            free(self.dual_source.cast());
        }
    }
}

struct Runtime {
    entries: Vec<Entry>,
}
// The translated bytes are privately owned. Only the OnceLock changes
// after publication. MTLLibrary supports concurrent function lookups.
unsafe impl Send for Runtime {}
unsafe impl Sync for Runtime {}
static CACHE: Mutex<BTreeMap<Key, Arc<Runtime>>> = Mutex::new(BTreeMap::new());

#[unsafe(no_mangle)]
pub(crate) extern "C" fn feo_vk_shader_teardown() {
    let retired = mem::take(&mut *CACHE.lock().unwrap());
    drop(retired); // ARC releases after unlocking.
}

unsafe fn runtime(key: Key, create: &CreateInfo, error: &mut Error) -> Option<*const Runtime> {
    if let Some(hit) = CACHE.lock().unwrap().get(&key) {
        return Some(Arc::as_ptr(hit));
    }

    // Compile outside the lock. Other game threads may be creating modules.
    let mut output: Translation = unsafe { mem::zeroed() };
    if unsafe { vk_spirv_translate(create.code.cast(), create.size, key.as_ptr(), &mut output) }
        == 0
        || output.count <= 0
        || output.entries.is_null()
    {
        *error = output.error;
        if error[0] == 0 {
            let msg = b"runtime SPIR-V translator unavailable";
            error[..msg.len()].copy_from_slice(msg);
        }
        return None;
    }
    let count = output.count as usize;
    let mut entries = Vec::new();
    if entries.try_reserve_exact(count).is_err() {
        error[..13].copy_from_slice(b"out of memory");
        return None;
    }
    for src in unsafe { slice::from_raw_parts_mut(output.entries, count) } {
        let library = unsafe { feo_vk_shader_compile(src.source, error.as_mut_ptr()) };
        if library.is_null() {
            return None;
        }
        entries.push(Entry {
            info: ShaderInfo {
                key,
                entry: src.entry,
                metal: src.metal,
                frag: i32::from(src.stage == 1),
                comp: i32::from(src.stage == 2),
                wg: src.wg,
                res: mem::take(&mut src.res),
                nres: src.nres,
                ..ShaderInfo::default()
            },
            library,
            dual_source: mem::take(&mut src.dual),
            dual_library: OnceLock::new(),
        });
    }
    drop(output);
    let module = Arc::new(Runtime { entries });
    let mut cache = CACHE.lock().unwrap();
    if let Some(hit) = cache.get(&key) {
        return Some(Arc::as_ptr(hit));
    }
    let result = Arc::as_ptr(&module);
    cache.insert(key, module);
    drop(cache);
    let suffix = if count == 1 { c"entry" } else { c"entries" };
    unsafe {
        dm_log(
            c"[dm] [vk] runtime shader %s (%zu bytes of SPIR-V, %zu %s)".as_ptr(),
            key.as_ptr(),
            create.size,
            count,
            suffix.as_ptr(),
        )
    };
    Some(result)
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_shader_library(
    rt: *const Runtime,
    info: *const ShaderInfo,
    dual: i32,
) -> Id {
    let Some(runtime) = (unsafe { rt.as_ref() }) else {
        return ptr::null_mut();
    };
    let Some(entry) = runtime.entries.iter().find(|e| ptr::eq(&e.info, info)) else {
        return ptr::null_mut();
    };
    if dual == 0 {
        return entry.library;
    }
    if entry.dual_source.is_null() {
        return ptr::null_mut();
    }
    *entry.dual_library.get_or_init(|| {
        let mut error = [0; 256];
        let lib = unsafe { feo_vk_shader_compile(entry.dual_source, error.as_mut_ptr()) };
        if lib.is_null() {
            unsafe {
                dm_log(
                    c"[dm] [vk] [RED] runtime dual-source shader %s failed to compile: %s".as_ptr(),
                    entry.info.key.as_ptr(),
                    error.as_ptr(),
                )
            };
        }
        lib
    })
}

fn stage(info: &ShaderInfo) -> u32 {
    if info.frag != 0 {
        16
    } else if info.comp != 0 {
        32
    } else if info.geom_vp != 0 || info.geom_in != 0 {
        8
    } else if info.tess_points != 0 {
        2
    } else if info.tess_domain != 0 {
        4
    } else {
        1
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_vk_shader_entry(
    m: *const Module,
    table: *const ShaderInfo,
    count: i32,
    name: *const c_char,
    kind: u32,
) -> *const ShaderInfo {
    if name.is_null() {
        return ptr::null();
    }
    let mut key = [0; 17];
    unsafe {
        feo_vk_shader_key(
            name.cast(),
            CStr::from_ptr(name).to_bytes().len(),
            key.as_mut_ptr(),
        )
    };
    let matches = |info: &ShaderInfo| stage(info) == kind && info.entry == key;
    if let Some(rt) = unsafe { (*m).runtime.cast::<Runtime>().as_ref() } {
        if let Some(e) = rt.entries.iter().find(|e| matches(&e.info)) {
            return &e.info;
        }
    } else if count > 0 {
        let rows = unsafe { slice::from_raw_parts(table, count as usize) };
        let module = unsafe { (*m).key };
        let start = rows.partition_point(|row| row.key < module);
        if let Some(info) = rows[start..]
            .iter()
            .take_while(|r| r.key == module)
            .find(|r| matches(r))
        {
            return info;
        }
    }
    unsafe {
        dm_log(
            c"[dm] [vk] [RED] shader %s has no entry %s for stage %#x".as_ptr(),
            (*m).key.as_ptr(),
            name,
            kind,
        )
    };
    ptr::null()
}

// Explicit offline capture. Publish whole files only, even when a game
// creates the same module on two threads or is stopped during submission.
unsafe fn capture(key: &Key, create: &CreateInfo) -> bool {
    static DIRECTORY: OnceLock<Option<PathBuf>> = OnceLock::new();
    static WRITE: Mutex<()> = Mutex::new(());
    static WARNING: Once = Once::new();
    let Some(dir) = DIRECTORY.get_or_init(|| {
        let path = PathBuf::from(std::env::var_os("DM_VK_CAPTURE")?);
        let label = path.as_os_str().as_bytes();
        unsafe {
            dm_log(
                c"[dm] [vk] shader capture → %.*s".as_ptr(),
                label.len() as i32,
                label.as_ptr(),
            )
        };
        Some(path)
    }) else {
        return false;
    };
    let _guard = WRITE.lock().unwrap();
    let path = dir
        .join(std::ffi::OsStr::from_bytes(&key[..16]))
        .with_extension("spv");
    if !path.exists() {
        let temp = path.with_extension(format!("spv.{}.tmp", std::process::id()));
        let code = if create.size == 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(create.code, create.size) }
        };
        if fs::write(&temp, code)
            .and_then(|_| fs::rename(&temp, &path))
            .is_err()
        {
            let _ = fs::remove_file(temp);
            WARNING.call_once(|| {
                let label = dir.as_os_str().as_bytes();
                unsafe {
                    dm_log(
                        c"[dm] [vk] [RED] shader capture cannot write to %.*s".as_ptr(),
                        label.len() as i32,
                        label.as_ptr(),
                    )
                };
            });
        }
    }
    true
}

#[unsafe(export_name = "h_vkCreateShaderModule")]
unsafe extern "C-unwind" fn create(
    _: Id,
    ci: *const CreateInfo,
    _: Id,
    out: *mut *mut Module,
) -> i32 {
    let library = unsafe { feo_vk_shader_init() };
    let create = unsafe { &*ci };
    let m = unsafe { calloc(1, size_of::<Module>()).cast::<Module>() };
    if m.is_null() {
        return -1;
    }
    let mut key = [0; 17];
    unsafe {
        feo_vk_shader_key(create.code, create.size, key.as_mut_ptr());
        (*m).key = key;
    }
    let capturing = unsafe { capture(&key, create) };
    let mut info = unsafe { feo_vk_shader_offline(key.as_ptr()) };
    let mut error = [0; 256];
    if let Some(row) = unsafe { info.as_ref() } {
        if row.entry[0] == 0
            && row.geom_vp == 0
            && (row.tess_domain == 0 || row.tess_points != 0)
            && !library.is_null()
        {
            unsafe { feo_vk_shader_function(m, library) };
        }
    } else if (!capturing || !library.is_null())
        && let Some(rt) = unsafe { runtime(key, create, &mut error) }
    {
        unsafe { (*m).runtime = rt.cast() };
        let runtime = unsafe { &*rt };
        let first = &runtime.entries[0];
        info = &first.info;
        if first.info.entry[0] == 0 {
            unsafe { feo_vk_shader_function(m, first.library) };
        }
    }
    unsafe { (*m).info = info };
    let ready = unsafe {
        !(*m).function.is_null()
            || info
                .as_ref()
                .is_some_and(|s| s.geom_vp != 0 || s.entry[0] != 0 || s.tess_domain != 0)
    };
    if !ready {
        unsafe {
            if error[0] != 0 {
                dm_log(
                    c"[dm] [vk] [RED] shader %s (%zu bytes of SPIR-V) is not in the library (runtime compile failed: %s)".as_ptr(),
                    key.as_ptr(),
                    create.size,
                    error.as_ptr(),
                );
            } else {
                dm_log(
                    c"[dm] [vk] [RED] shader %s (%zu bytes of SPIR-V) is not in the library"
                        .as_ptr(),
                    key.as_ptr(),
                    create.size,
                );
            }
        }
    }
    unsafe {
        feo_vk_shader_track(m, i32::from(ready));
        out.write(m)
    };
    0
}

#[unsafe(export_name = "h_vkDestroyShaderModule")]
unsafe extern "C-unwind" fn destroy(_: Id, module: *mut Module, _: Id) {
    if !module.is_null() {
        unsafe { feo_vk_shader_drop(module) };
    }
}
