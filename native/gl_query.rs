// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! GL query state and API strings. The context lock protects query names
//! and the three simultaneous occlusion targets. GPU completion publishes
//! its serial independently through the renderer's atomic counter.
use std::{
    ffi::{c_char, c_void},
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};

const INVALID_ENUM: u32 = 0x500;
const INVALID_VALUE: u32 = 0x501;
const INVALID_OPERATION: u32 = 0x502;
const SAMPLES: u32 = 0x8914;
const ANY_SAMPLES: u32 = 0x8c2f;
const CONSERVATIVE: u32 = 0x8d6a;
const TIMESTAMP: u32 = 0x8e28;
const RESULT: u32 = 0x8866;
const AVAILABLE: u32 = 0x8867;

// Prefix only. The trailing pass array and timestamp command buffer are
// strongly referenced Objective-C objects owned by the callbacks.
#[repr(C)]
struct Query {
    target: u32,
    deleted: i32,
    serial: u64,
    result: u64,
}

#[repr(C)]
struct Ops {
    destroy: unsafe extern "C" fn(*mut Query),
    pass_end: unsafe extern "C" fn(),
    reset: unsafe extern "C" fn(*mut Query),
    stamp: unsafe extern "C" fn(*mut Query) -> u64,
    wait: unsafe extern "C" fn(*mut Query, *mut f64) -> i32,
    submit: unsafe extern "C" fn(),
    drain: unsafe extern "C" fn(),
    samples: unsafe extern "C" fn(*mut Query) -> u64,
    done: *const AtomicU64,
}

#[repr(C)]
struct Table {
    slots: *mut *mut Query,
    active: *mut *mut Query,
    ops: *const Ops,
    count: u32,
}

const _: () = {
    assert!(size_of::<Query>() == 24 && size_of::<Table>() == 32);
    assert!(size_of::<Ops>() == 72 && align_of::<AtomicU64>() == 8);
};

impl Table {
    unsafe fn get(&self, name: u32) -> *mut Query {
        if name > 0 && name < self.count {
            unsafe { *self.slots.add(name as usize) }
        } else {
            ptr::null_mut()
        }
    }

    unsafe fn in_use(&self, q: *mut Query) -> bool {
        unsafe { (0..3).any(|i| *self.active.add(i) == q) }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_query_generate(
    n: i32,
    ids: *mut u32,
    new: unsafe extern "C" fn() -> u32,
) -> u32 {
    if n < 0 || (n > 0 && ids.is_null()) {
        return INVALID_VALUE;
    }
    for i in 0..n as usize {
        unsafe { ids.add(i).write_unaligned(new()) };
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_query_delete(table: Table, n: i32, ids: *const u32) -> u32 {
    if n < 0 || (n > 0 && ids.is_null()) {
        return INVALID_VALUE;
    }
    unsafe {
        for i in 0..n as usize {
            let name = ids.add(i).read_unaligned();
            let q = table.get(name);
            if !q.is_null() {
                // The name can be reused immediately. The active target
                // continues recording into the old object until EndQuery.
                *table.slots.add(name as usize) = ptr::null_mut();
                if table.in_use(q) {
                    (*q).deleted = 1;
                } else {
                    ((*table.ops).destroy)(q);
                }
            }
        }
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_query_boundary(
    table: Table,
    target: u32,
    name: u32,
    begin: i32,
) -> u32 {
    let index = match target {
        SAMPLES => 0,
        ANY_SAMPLES => 1,
        CONSERVATIVE => 2,
        _ => return 1, // Unsupported targets are diagnostic-only.
    };
    unsafe {
        let slot = table.active.add(index);
        let ops = &*table.ops;
        if begin != 0 {
            let q = table.get(name);
            if q.is_null() || !(*slot).is_null() || table.in_use(q) {
                return INVALID_OPERATION;
            }
            let old = (*q).target;
            if old == TIMESTAMP || (old != 0 && (old == SAMPLES) != (target == SAMPLES)) {
                return INVALID_OPERATION;
            }
            (ops.pass_end)();
            (*q).target = target;
            (*q).result = 0;
            (*q).serial = 0;
            (ops.reset)(q);
            *slot = q;
        } else {
            let q = *slot;
            if q.is_null() {
                return INVALID_OPERATION;
            }
            (ops.pass_end)();
            *slot = ptr::null_mut();
            if (*q).deleted != 0 {
                (ops.destroy)(q);
            }
        }
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_query_counter(table: Table, name: u32, target: u32) -> u32 {
    if target != TIMESTAMP {
        return INVALID_ENUM;
    }
    unsafe {
        let q = table.get(name);
        if q.is_null() || !matches!((*q).target, 0 | TIMESTAMP) {
            return INVALID_OPERATION;
        }
        (*q).target = target;
        (*q).serial = ((*table.ops).stamp)(q);
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_query_get(
    table: Table,
    serial: u64,
    name: u32,
    param: u32,
    out: *mut c_void,
    signed64: i32,
) -> u32 {
    unsafe {
        let q = table.get(name);
        if q.is_null() || (*q).target == 0 || table.in_use(q) {
            return INVALID_OPERATION;
        }
        let ops = &*table.ops;
        let value = match param {
            AVAILABLE => {
                let ready = (*q).serial <= (*ops.done).load(Ordering::SeqCst);
                // Polling must make progress without an explicit glFlush.
                if (*q).serial == serial {
                    (ops.submit)();
                }
                u64::from(ready)
            }
            RESULT if (*q).target == TIMESTAMP => {
                let mut seconds = 0.;
                if (ops.wait)(q, &mut seconds) != 0 {
                    (*q).result = (seconds * 1e9) as u64;
                }
                (*q).result
            }
            RESULT => {
                if (*q).serial > (*ops.done).load(Ordering::SeqCst) {
                    if (*q).serial == serial {
                        (ops.submit)();
                    }
                    (ops.drain)();
                }
                (*q).result = (*q).result.wrapping_add((ops.samples)(q));
                if (*q).target == SAMPLES {
                    (*q).result
                } else {
                    u64::from((*q).result != 0)
                }
            }
            _ => return INVALID_ENUM,
        };
        if out.is_null() {
            return INVALID_VALUE;
        }
        if signed64 != 0 {
            out.cast::<i64>()
                .write_unaligned(value.min(i64::MAX as u64) as i64);
        } else {
            out.cast::<u32>()
                .write_unaligned(value.min(u32::MAX as u64) as u32);
        }
    }
    0
}

// Keep the compatibility string (including its trailing space) and indexed
// queries in the same order. No per-context allocation or first-use mutation.
macro_rules! extensions {
    ($($name:literal),* $(,)?) => {
        const EXTENSIONS: &[&str] = &[$(concat!($name, "\0")),*];
        const JOINED: &str = concat!($($name, " ",)* "\0");
    };
}
extensions!(
    "GL_ARB_ES3_2_compatibility",
    "GL_ARB_ES3_compatibility",
    "GL_ARB_ES2_compatibility",
    "GL_ARB_texture_compression_bptc",
    "GL_ARB_texture_compression_rgtc",
    "GL_EXT_texture_compression_s3tc",
    "GL_EXT_texture_filter_anisotropic",
    "GL_ARB_vertex_array_object",
    "GL_ARB_direct_state_access",
    "GL_ARB_half_float_vertex",
    "GL_ARB_framebuffer_object",
    "GL_ARB_texture_float",
    "GL_EXT_texture_sRGB",
    "GL_KHR_texture_compression_astc_ldr",
    "GL_NV_shadow_samplers_cube",
    "GL_ARB_multitexture",
    "GL_ARB_texture_compression",
    "GL_ARB_vertex_buffer_object",
    "GL_ARB_map_buffer_range",
    "GL_ARB_draw_elements_base_vertex",
    "GL_ARB_uniform_buffer_object",
    "GL_ARB_buffer_storage",
    "GL_ARB_sync",
    "GL_ARB_seamless_cube_map",
    "GL_ARB_copy_image",
    "GL_ATI_separate_stencil",
    "GL_ARB_fragment_program",
);

const GL_EXTENSIONS: u32 = 0x1f03;

#[unsafe(no_mangle)]
extern "C" fn feo_gl_query_count() -> i32 {
    EXTENSIONS.len() as i32
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_query_extension(name: u32, index: u32) -> *const c_char {
    if name != GL_EXTENSIONS {
        return ptr::null();
    }
    EXTENSIONS
        .get(index as usize)
        .map_or(ptr::null(), |s| s.as_ptr().cast())
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_query_string(
    name: u32,
    version: *const c_char,
    glsl: *const c_char,
) -> *const c_char {
    match name {
        0x1f00 => c"NVIDIA Corporation".as_ptr(),
        0x1f01 => c"NVIDIA Tegra X1 (nvgpu)/integrated (Metal)".as_ptr(),
        0x1f02 if version.is_null() => c"4.5.0 NVIDIA 349.00".as_ptr(),
        0x1f02 => version,
        0x8b8c if version.is_null() => c"4.50 NVIDIA".as_ptr(),
        0x8b8c => glsl,
        GL_EXTENSIONS => JOINED.as_ptr().cast(),
        _ => c"".as_ptr(),
    }
}
