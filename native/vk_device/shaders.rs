// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Metal libraries and shader modules. A configured table directory takes
//! precedence over the optional trailer. A mapped metallib remains mapped
//! until Metal releases the dispatch-data subrange, including asynchronous
//! use after library creation.
use super::*;
use crate::{
    vk_shader::{Module, feo_vk_shader_teardown},
    vk_table::{ShaderInfo, feo_vk_table_find, feo_vk_table_load},
};

static TABLE: AtomicPtr<ShaderInfo> = AtomicPtr::new(null_mut());
static COUNT: AtomicI32 = AtomicI32::new(0);
static LIBRARY: Object = Object::new(null_mut());
const TABLE_PATH: &CStr = c"vk/vk_shaders.tsv";
const LIB_PATH: &CStr = c"vk/vk_shaders.metallib";

#[repr(C)]
#[derive(Default)]
struct Mapping {
    data: Data,
    size: usize,
    base: Id,
    span: usize,
}
unsafe extern "C" {
    fn dm_msl_trailer_read(path: Text, buffer: *mut Id, len: *mut usize) -> i32;
    fn dm_msl_trailer_map(path: Text, out: *mut c_void) -> i32;
    fn dispatch_data_create(base: *const u8, span: usize, queue: Id, destructor: Id) -> Id;
    fn dispatch_data_create_subrange(data: Id, offset: usize, len: usize) -> Id;
    fn dispatch_get_global_queue(qos: isize, flags: usize) -> Id;
    fn dispatch_release(value: Id);
    static _dispatch_data_destructor_munmap: Id;
    fn getenv(name: Text) -> *mut c_char;
    fn snprintf(out: *mut c_char, cap: usize, fmt: Text, ...) -> i32;
    fn strlcpy(dst: *mut c_char, src: Text, len: usize) -> usize;
    fn access(path: Text, mode: i32) -> i32;
    fn fopen(path: Text, mode: Text) -> Id;
    fn fmemopen(buffer: Id, len: usize, mode: Text) -> Id;
    fn CC_SHA256(data: Data, len: u32, out: *mut u8) -> *mut u8;
}

pub(super) fn library() -> Id {
    LIBRARY.load(Acquire)
}
pub(super) fn table() -> *const ShaderInfo {
    TABLE.load(Acquire)
}
pub(super) fn count() -> i32 {
    COUNT.load(Acquire)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_table_open(
    dir: Text,
    path: *mut c_char,
    cap: usize,
    buffer: *mut Id,
    trailer: *mut i32,
) -> Id {
    unsafe {
        buffer.write(null_mut());
        if !trailer.is_null() {
            trailer.write(0);
        }
        if !dir.is_null() && *dir != 0 {
            snprintf(path, cap, c"%s/%s".as_ptr(), dir, TABLE_PATH.as_ptr());
            return fopen(path, c"r".as_ptr());
        }
        let mut buf = null_mut();
        let mut len = 0;
        if dm_msl_trailer_read(TABLE_PATH.as_ptr(), &mut buf, &mut len) == 0 {
            return null_mut();
        }
        if !trailer.is_null() {
            trailer.write(1);
        }
        if len == 0 {
            free(buf);
            return fopen(c"/dev/null".as_ptr(), c"r".as_ptr());
        }
        let file = fmemopen(buf, len, c"r".as_ptr());
        if file.is_null() {
            free(buf);
        } else {
            buffer.write(buf);
        }
        file
    }
}

unsafe fn mapped_library(m: Mapping) -> Id {
    unsafe {
        let queue = dispatch_get_global_queue(0x11, 0);
        let storage = dispatch_data_create(
            m.base.cast(),
            m.span,
            queue,
            _dispatch_data_destructor_munmap,
        );
        let data = dispatch_data_create_subrange(storage, m.data.addr() - m.base.addr(), m.size);
        dispatch_release(storage);
        let mut err = null_mut();
        let lib =
            msg!(device(), "newLibraryWithData:error:" => Id, data => Id, &mut err => *mut Id);
        dispatch_release(data);
        if lib.is_null() {
            log!(
                "[RED] shader library failed to load trailer vk/vk_shaders.metallib: %s",
                description(err)
            );
        }
        lib
    }
}

pub(super) unsafe fn load() {
    unsafe {
        let dir = getenv(c"DM_MSL_DIR".as_ptr());
        let mut path = [0; 1024];
        let mut rows = null_mut();
        let mut n = 0;
        if feo_vk_table_load(dir, path.as_mut_ptr(), path.len(), &mut rows, &mut n) == 0 {
            return;
        }
        TABLE.store(rows, Release);
        COUNT.store(n, Release);
        let have_dir = !dir.is_null() && *dir != 0;
        if have_dir {
            snprintf(
                path.as_mut_ptr(),
                path.len(),
                c"%s/%s".as_ptr(),
                dir,
                LIB_PATH.as_ptr(),
            );
        }
        let library = if have_dir && access(path.as_ptr(), 0) == 0 {
            let name = string(CStr::from_ptr(path.as_ptr()));
            let url = msg!(class(c"NSURL"), "fileURLWithPath:" => Id, name => Id);
            let mut err = null_mut();
            let lib =
                msg!(device(), "newLibraryWithURL:error:" => Id, url => Id, &mut err => *mut Id);
            if lib.is_null() {
                log!(
                    "[RED] shader library failed to load %s: %s",
                    path.as_ptr(),
                    description(err)
                );
            }
            lib
        } else {
            let mut mapping = Mapping::default();
            if dm_msl_trailer_map(LIB_PATH.as_ptr(), (&raw mut mapping).cast()) != 0 {
                mapped_library(mapping)
            } else {
                if have_dir {
                    log!("[RED] shader library failed to open %s", path.as_ptr());
                } else {
                    log!(
                        "[RED] DM_MSL_DIR not set and DM_ROMFS has no vk/vk_shaders.metallib trailer"
                    );
                }
                null_mut()
            }
        };
        LIBRARY.store(library, Release);
    }
}

pub(super) unsafe fn teardown() {
    unsafe {
        let rows = TABLE.swap(null_mut(), SeqCst);
        let n = COUNT.swap(0, SeqCst);
        for i in 0..n as usize {
            free((*rows.add(i)).res.cast());
        }
        free(rows.cast());
        feo_vk_shader_teardown();
        release(LIBRARY.swap(null_mut(), SeqCst));
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_shader_key(data: *const u8, len: usize, key: *mut u8) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    unsafe {
        let mut hash = [0u8; 32];
        CC_SHA256(data.cast(), len as u32, hash.as_mut_ptr());
        for (i, &byte) in hash[..8].iter().enumerate() {
            key.add(2 * i).write(HEX[(byte >> 4) as usize]);
            key.add(2 * i + 1).write(HEX[(byte & 15) as usize]);
        }
        key.add(16).write(0);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_shader_compile(src: *const u8, error: *mut u8) -> Id {
    pool(|| unsafe {
        let source = string(CStr::from_ptr(src.cast()));
        let mut err = null_mut();
        let lib = if source.is_null() {
            null_mut()
        } else {
            let opts = temporary(c"MTLCompileOptions");
            msg!(opts, "setLanguageVersion:" => (), (2 << 16) + 3 => usize);
            msg!(opts, "setPreserveInvariance:" => (), true => bool);
            if msg!(opts, "respondsToSelector:" => bool, sel_registerName(c"setMathMode:".as_ptr()) => Id)
            {
                msg!(opts, "setMathMode:" => (), 1 => usize);
            } else {
                msg!(opts, "setFastMathEnabled:" => (), false => bool);
            }
            msg!(
                device(),
                "newLibraryWithSource:options:error:" => Id,
                source => Id,
                opts => Id,
                &mut err => *mut Id,
            )
        };
        if lib.is_null() {
            let why = if err.is_null() {
                c"Metal compile failed".as_ptr()
            } else {
                description(err)
            };
            strlcpy(error.cast(), why, 256);
        }
        lib
    })
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_shader_init() -> Id {
    unsafe {
        init();
    }
    library()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_shader_offline(key: *const u8) -> *const ShaderInfo {
    unsafe { feo_vk_table_find(table(), count(), key.cast()) }
}

pub(super) unsafe fn named(lib: Id, key: *const u8, suffix: &str) -> Id {
    unsafe {
        let mut name = [0i8; 96];
        snprintf(
            name.as_mut_ptr(),
            name.len(),
            c"vk_%s%.*s".as_ptr(),
            key,
            suffix.len() as i32,
            suffix.as_ptr(),
        );
        msg!(lib, "newFunctionWithName:" => Id, string(CStr::from_ptr(name.as_ptr())) => Id)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_shader_function(m: *mut Module, lib: Id) {
    pool(|| unsafe {
        (*m).function = named(lib, (*m).key.as_ptr(), "");
    })
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_shader_track(m: *mut Module, ready: i32) {
    unsafe {
        if ready != 0 {
            olog!("CreateShaderModule %s", (*m).key.as_ptr());
        }
        lifetime::track(m.cast(), lifetime::Kind::Shader);
    }
}
pub(super) unsafe fn drop_module(m: *mut Module) {
    unsafe {
        release((*m).function);
        release((*m).dual);
        free(m.cast());
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_shader_drop(m: *mut Module) {
    if untrack(m.cast()) != 0 {
        unsafe {
            drop_module(m);
        }
    }
}
