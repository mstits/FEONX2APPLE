// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// NVN programs can be copied by value. Remember the creating device by
// guest address only until the first SetShaders, then keep stage metadata
// under the serial shared with every immutable copy in the Metal replay.
use core::{
    ffi::{CStr, c_char, c_void},
    ptr,
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};

type Ptr = *mut c_void;
type Arg = *const c_void;
#[derive(Clone, Copy)]
#[repr(C)]
struct Stage {
    data: u64,
    control: *const u8,
}
#[repr(C, packed)]
struct Extended {
    stage: Stage,
    extension: u64,
}
#[repr(C, packed)]
struct Program {
    magic: u32,
    count: u8,
    depth: u8,
    _pad: [u8; 2],
    stages: [Stage; 6],
    serial: u64,
}
#[repr(C, packed)]
struct Builder {
    device: Arg,
    stages: *const Stage,
    modules: *const Stage,
    count: i32,
    module_count: i32,
    trace: u32,
    callable: u32,
    flags: u32,
}
const _: () = {
    assert!(size_of::<Program>() == 112 && core::mem::offset_of!(Program, serial) == 104);
    assert!(size_of::<Extended>() == 24 && core::mem::offset_of!(Builder, flags) == 40);
};

unsafe extern "C" {
    fn dm_log(fmt: *const c_char, ...);
    fn getenv(name: *const c_char) -> *mut c_char;
    fn nvn_new_serial() -> u64;
    fn nvn_ctl_lens(control: Arg, nctl: *mut u32, ncode: *mut u32);
    fn feo_nvn_shader_id(stage: *const Stage, mapped: i32, key: *mut u8) -> i32;
    fn feo_nvn_backtrace();
    fn feo_nvn_submit_mutex() -> Ptr;
    fn feo_nvn_logging() -> i32;
    fn pthread_mutex_lock(mutex: Ptr) -> i32;
    fn pthread_mutex_unlock(mutex: Ptr) -> i32;
    fn mtl_prog_forget(program: Arg);
    fn mtl_prog_release(program: Ptr);
    fn mtl_prog_prefetch(program: Arg);
    fn own_prog_record(program: Arg) -> Arg;
    fn mtl_rt_program_set(
        program: Ptr,
        count: i32,
        modules: *const Stage,
        trace: u32,
        callable: u32,
        flags: u32,
    ) -> i32;
    fn mtl_rt_group_handle(program: Arg, indices: *const i32, out: Ptr);
}

#[derive(Default)]
struct Metadata {
    device: usize,
    keys: [Option<[u8; 8]>; 6],
    sizes: [Option<u32>; 6],
    // A guest can free the control section on return from SetShaders.
    // Keep a stable pointer to the bytes needed by deferred resolution.
    copies: Vec<Box<[u8]>>,
}

#[derive(Default)]
struct Catalog {
    pending: HashMap<usize, usize>,
    records: HashMap<u64, Metadata>,
}
static CATALOG: LazyLock<Mutex<Catalog>> = LazyLock::new(Mutex::default);
static DUMP: LazyLock<bool> =
    LazyLock::new(|| unsafe { !getenv(c"DM_NVN_SHDUMP".as_ptr()).is_null() });
static TRACE: LazyLock<Option<Vec<u8>>> = LazyLock::new(|| unsafe {
    let p = getenv(c"DM_NVN_PROGTRACE".as_ptr());
    (!p.is_null()).then(|| CStr::from_ptr(p).to_bytes().to_vec())
});

#[unsafe(no_mangle)]
extern "C" fn feo_nvn_reset_programs() {
    // Queue teardown is complete and Metal no longer reads stage controls.
    *CATALOG.lock().unwrap() = Catalog::default();
}

fn submit<T>(body: impl FnOnce() -> T) -> T {
    unsafe {
        let lock = feo_nvn_submit_mutex();
        pthread_mutex_lock(lock);
        let result = body();
        pthread_mutex_unlock(lock);
        result
    }
}
fn track(program: *mut Program, device: Arg) {
    let mut c = CATALOG.lock().unwrap();
    if device.is_null() {
        c.pending.remove(&program.addr());
    } else {
        c.pending.insert(program.addr(), device.expose_provenance());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnProgramInitialize(p: *mut Program, device: Arg) -> u8 {
    unsafe {
        p.write_bytes(0, 1);
        (*p).magic = u32::from_le_bytes(*b"PROG");
    }
    track(p, device);
    1
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnProgramFinalize(p: *mut Program) {
    submit(|| unsafe {
        mtl_prog_forget(p.cast());
        mtl_prog_release(p.cast())
    });
    track(p, ptr::null());
    unsafe {
        (*p).magic = 0;
    }
}
fn sizes(stage: Stage) -> Option<(u32, u32)> {
    if stage.control.is_null() {
        return None;
    }
    let (mut ctl, mut code) = (0, 0);
    unsafe { nvn_ctl_lens(stage.control.cast(), &mut ctl, &mut code) };
    Some((ctl, code))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn prog_code_len(p: *const Program, index: u32) -> u32 {
    let i = index as usize;
    unsafe {
        if i >= 6 || i >= (*p).count as usize {
            return 0;
        }
        let serial = (*p).serial;
        if serial != 0
            && let Some(n) = CATALOG
                .lock()
                .unwrap()
                .records
                .get(&serial)
                .and_then(|k| k.sizes[i])
        {
            return n;
        }
        sizes((*p).stages[i]).map_or(0, |(_, code)| code)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn prog_key(p: *const Program, index: u32, out: *mut u8) -> i32 {
    let i = index as usize;
    unsafe {
        if i >= 6 || i >= (*p).count as usize {
            return 0;
        }
        let serial = (*p).serial;
        if serial != 0
            && let Some(key) = CATALOG
                .lock()
                .unwrap()
                .records
                .get(&serial)
                .and_then(|k| k.keys[i])
        {
            out.cast::<[u8; 8]>().write_unaligned(key);
            return 1;
        }
        // Metal may lock its own tables here. Never nest the catalog lock.
        let stage = (*p).stages[i];
        if feo_nvn_shader_id(&stage, 0, out) == 0 {
            return 0;
        }
        if serial != 0 {
            CATALOG
                .lock()
                .unwrap()
                .records
                .entry(serial)
                .or_default()
                .keys[i] = Some(out.cast::<[u8; 8]>().read_unaligned());
        }
        1
    }
}

fn trace_stage(key: [u8; 8], stage: Stage) {
    let Some(needle) = TRACE.as_ref() else {
        return;
    };
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut text = [0u8; 17];
    for (pair, byte) in text[..16].as_chunks_mut::<2>().0.iter_mut().zip(key) {
        pair[0] = HEX[(byte >> 4) as usize];
        pair[1] = HEX[(byte & 15) as usize];
    }
    if needle.windows(16).any(|w| w == &text[..16]) {
        unsafe {
            dm_log(
                c"[dm] [nvn] ProgramSetShaders key=%s control=%p code=%#llx".as_ptr(),
                text.as_ptr(),
                stage.control,
                stage.data,
            );
            feo_nvn_backtrace();
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnProgramSetShaders(
    p: *mut Program,
    count: i32,
    stages: *const Stage,
) -> u8 {
    if !(0..=6).contains(&count) {
        unsafe {
            dm_log(
                c"[dm] [RED] ProgramSetShaders stage count %d".as_ptr(),
                count,
            )
        };
        return 0;
    }
    let old = unsafe { (*p).serial };
    let device = {
        let mut c = CATALOG.lock().unwrap();
        c.pending
            .remove(&p.addr())
            .or_else(|| c.records.get(&old).map(|m| m.device))
            .unwrap_or_default()
    };
    submit(|| unsafe { mtl_prog_release(p.cast()) });
    let mut metadata = Metadata {
        device,
        ..Default::default()
    };
    unsafe {
        (*p).count = count as u8;
        if count > 0 {
            ptr::copy(
                stages.cast::<u8>(),
                (&raw mut (*p).stages).cast::<u8>(),
                count as usize * size_of::<Stage>(),
            );
        }
        let serial = nvn_new_serial();
        (*p).serial = serial;
        if device != 0 {
            let depth = AtomicU32::from_ptr(ptr::with_exposed_provenance_mut::<u32>(device).add(3))
                .load(Ordering::SeqCst);
            (*p).depth = if depth == 1 { 2 } else { 1 };
        }
        let dump = *DUMP;
        LazyLock::force(&TRACE);
        for i in 0..count as usize {
            let stage = stages.add(i).read_unaligned();
            let lens = sizes(stage);
            metadata.sizes[i] = lens.map(|(_, n)| n);
            let mut key = [0; 8];
            let ready = feo_nvn_shader_id(&stage, 1, key.as_mut_ptr()) != 0;
            if let Some((len, _)) = lens
                && (dump || !ready)
            {
                let bytes = core::slice::from_raw_parts(stage.control, len as usize)
                    .to_vec()
                    .into_boxed_slice();
                (*p).stages[i].control = bytes.as_ptr();
                metadata.copies.push(bytes);
            }
            if ready {
                metadata.keys[i] = Some(key);
                trace_stage(key, stage);
            }
        }
        CATALOG.lock().unwrap().records.insert(serial, metadata);
        own_prog_record(p.cast());
        if feo_nvn_logging() != 0 {
            dm_log(
                c"[dm] [nvn] ProgramSetShaders %p n=%d data0=%#llx".as_ptr(),
                p,
                count,
                if count == 0 {
                    0
                } else {
                    stages.read_unaligned().data
                },
            );
        }
        mtl_prog_prefetch(p.cast());
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnProgramSetShadersExt(
    p: *mut Program,
    count: i32,
    stages: *const Extended,
) -> u8 {
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !(0..=6).contains(&count) {
        unsafe {
            dm_log(
                c"[dm] [RED] ProgramSetShadersExt stage count %d".as_ptr(),
                count,
            )
        };
        return 0;
    }
    let mut plain = [Stage {
        data: 0,
        control: ptr::null(),
    }; 6];
    for (i, entry) in plain[..count as usize].iter_mut().enumerate() {
        let s = unsafe { stages.add(i).read_unaligned() };
        *entry = s.stage;
        if s.extension != 0 && !WARNED.swap(true, Ordering::Relaxed) {
            unsafe {
                dm_log(c"[dm] [nvn] ProgramSetShadersExt extension field nonzero (%#llx): unused by the host".as_ptr(),s.extension)
            };
        }
    }
    unsafe { h_nvnProgramSetShaders(p, count, plain.as_ptr()) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnProgramInitializeFromBuilder(p: *mut Program, b: *const Builder) -> u8 {
    unsafe {
        let (n, rt) = ((*b).count, (*b).module_count);
        if !(0..=6).contains(&n)
            || rt < 0
            || (n != 0 && (*b).stages.is_null())
            || (rt != 0 && (*b).modules.is_null())
            || (n != 0 && rt != 0)
        {
            dm_log(
                c"[dm] [RED] invalid or mixed raster/RT program builder: shaders=%d modules=%d"
                    .as_ptr(),
                n,
                rt,
            );
            return 0;
        }
        h_nvnProgramInitialize(p, (*b).device);
        if rt == 0 {
            return u8::from(n == 0 || h_nvnProgramSetShaders(p, n, (*b).stages) != 0);
        }
        let ok = submit(|| {
            if mtl_rt_program_set(
                p.cast(),
                rt,
                (*b).modules,
                (*b).trace,
                (*b).callable,
                (*b).flags,
            ) == 0
            {
                return false;
            }
            if (*p).serial == 0 {
                dm_log(
                    c"[dm] [RED] RT backend initialized a program without a real serial".as_ptr(),
                );
                return false;
            }
            true
        });
        if ok {
            own_prog_record(p.cast());
        } else {
            track(p, ptr::null());
        }
        u8::from(ok)
    }
}
#[repr(C)]
struct Group {
    indices: [i32; 3],
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnProgramGetShaderGroupHandle(p: *const Program, group: Group, out: Ptr) {
    submit(|| unsafe { mtl_rt_group_handle(p.cast(), group.indices.as_ptr(), out) })
}
#[unsafe(no_mangle)]
extern "C" fn h_nvnProgramGetScratchBytesPerWarp(_p: *const Program) -> u64 {
    0
}
#[unsafe(no_mangle)]
extern "C" fn h_nvnProgramSetDebugLabel(_p: *mut Program, _label: *const c_char) {}
#[unsafe(no_mangle)]
extern "C" fn h_nvnProgramSetSampleShading(_p: *mut Program, mode: i32) -> u8 {
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        unsafe {
            dm_log(c"[dm] [nvn] nvnProgramSetSampleShading mode %d: Metal shades per sample only where the shader reads the sample index".as_ptr(),mode)
        };
    }
    1
}
