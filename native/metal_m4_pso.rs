// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Metal 4 render pipeline construction. The replay layer owns the current
//! device, shader library, caches and queues. All returned ObjC objects are
//! +0 unless the caller explicitly asks for an owned result.
use crate::metal_helpers::{Map, nvn_hm_del, nvn_hm_get, nvn_hm_put};
use crate::metal_library::{
    Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string,
};
use crate::pipeline::{pso_color_valid, pso_ds_valid};
use core::ffi::{CStr, c_char};
use core::ptr::{self, null_mut};
use core::sync::atomic::{
    AtomicI32, AtomicU32, AtomicU64,
    Ordering::{Acquire, Relaxed, SeqCst},
};
use std::ffi::CString;
use std::sync::OnceLock;

unsafe extern "C" {
    fn objc_autorelease(obj: Id) -> Id;
    fn objc_retain(obj: Id) -> Id;
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    fn objc_initWeak(slot: *mut Id, obj: Id) -> Id;
    fn objc_destroyWeak(slot: *mut Id);
    fn objc_loadWeakRetained(slot: *mut Id) -> Id;
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn dispatch_group_create() -> Id;
    fn dispatch_group_enter(group: Id);
    fn dispatch_group_leave(group: Id);
    fn dispatch_group_wait(group: Id, timeout: u64) -> isize;
    fn dm_log(format: *const c_char, ...);
    fn getenv(name: *const c_char) -> *mut c_char;
    fn pso_gen_get_ex(
        hot: *mut Map,
        evict: *mut Map,
        warm: *mut Map,
        key: *const u8,
        archived: *mut i32,
    ) -> Id;
    fn feo_pipeline_store(
        hot: *mut Map,
        evict: *mut Map,
        warm: *mut Map,
        key: *const u8,
        value: Id,
        archived: i32,
    );
    static NSLocalizedDescriptionKey: Id;
}

const BORDER: u64 = 1;
const BIAS_Z0: u64 = 2;
const POOL_MARK: u64 = 4;
const SPARSE: u64 = 8;
const SB: u64 = 16;
const GMEM_WIDE: u64 = 32;
const MASK: u64 = 63;
const SPEC_ZERO: u64 = 64;
const SPEC_ROUND: u64 = 128;
const FACE: &CStr = c"built whole, colour map inherited";
const WHOLE: &CStr = c"built whole";
const PULL: &CStr = c"pulling base";

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Pair {
    v: u32,
    f: u32,
}

impl Pair {
    fn both(off: u64) -> Self {
        let s = if off & SB != 0 { u32::MAX } else { 0 };
        Self { v: s, f: s }
    }
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Color {
    pixel: u32,
    mask: u8,
    enabled: u8,
    src_rgb: u8,
    dst_rgb: u8,
    src_alpha: u8,
    dst_alpha: u8,
    rgb_op: u8,
    alpha_op: u8,
}
#[repr(C)]
#[derive(Default)]
struct BaseKey {
    vertex: Id,
    fragment: Id,
    off: u64,
    pair: Pair,
    samples: u32,
    a2c: u32,
    raster: u32,
    topology: u32,
    amplification: u32,
    whole: u16,
    indirect: u16,
    colors: [Color; 8],
    attrs: [[u32; 3]; 31],
    layouts: [[u32; 3]; 31],
}
const _: () = {
    assert!(size_of::<BaseKey>() == 896 && core::mem::offset_of!(BaseKey, attrs) == 152);
    assert!(size_of::<Color>() == 12 && size_of::<Pair>() == 8);
};

type ErrorSlot = *mut Id;
type Function = unsafe extern "C" fn(Id, u64, u32) -> Id;
type Predicate = unsafe extern "C" fn(Id) -> i32;
type Compile = unsafe extern "C" fn(Id, ErrorSlot) -> Id;
type Toggle = unsafe extern "C" fn() -> i32;
#[repr(C)]
struct Cache {
    hot: *mut Map,
    archive: *mut Map,
    warm: *mut Map,
}
impl Cache {
    unsafe fn get(&self, key: *const u8, arch: *mut i32) -> Id {
        unsafe { pso_gen_get_ex(self.hot, self.archive, self.warm, key, arch) }
    }
    unsafe fn store(&self, key: *const u8, value: Id, arch: i32) {
        unsafe {
            feo_pipeline_store(
                self.hot,
                self.archive,
                self.warm,
                key,
                objc_retain(value),
                arch,
            )
        };
    }
}
#[repr(C)]
struct Compiler {
    function: Function,
    legacy_function: Function,
    device: Compile,
    has_src1_mrt: Predicate,
    sparse_off: Predicate,
    known_bad: unsafe extern "C" fn(Id, Id, Id) -> i32,
    mark_bad: unsafe extern "C" fn(Id, Id, Id),
    died: Predicate,
    compiler: Toggle,
    fallback: unsafe extern "C" fn(Id) -> Id,
    desc_bad: Predicate,
    mark_desc_bad: unsafe extern "C" fn(Id),
    plain: Compile,
    now: unsafe extern "C" fn() -> u64,
    lookup: unsafe extern "C" fn(Id, i32, *mut i32, *mut i32, *mut Id) -> Id,
    capturing: Toggle,
    capture: unsafe extern "C" fn(Id, ErrorSlot, i32, *mut i32) -> Id,
    any_archive: Toggle,
    note_new: unsafe extern "C" fn(),
    specialize: unsafe extern "C" fn(Id, Id, ErrorSlot) -> Id,
    cache: Cache,
    miss: *mut Map,
    pending: *mut Map,
    trimmed: *mut Map,
    lock: *mut u32,
    archive_n: *const AtomicU32,
    whole: *const AtomicI32,
    own: *const AtomicI32,
    compact_enabled: *const i32,
    warm_running: *const AtomicI32,
    cap: *const AtomicI32,
    pre_tool: *const i32,
    compacted: *const AtomicI32,
    compact_bases: *const AtomicI32,
    compact_bad: *const AtomicI32,
    compact_ns: *const AtomicU64,
    legacy: *const AtomicU64,
    reused: *const AtomicU64,
    archived: *const AtomicU64,
    hits: *const AtomicU64,
    hit_ns: *const AtomicU64,
    misses: *const AtomicU64,
    miss_ns: *const AtomicU64,
    comp_ns: *const AtomicU64,
    built: *const AtomicU64,
    base_ns: *const AtomicU64,
    spec: *const AtomicU64,
    spec_ns: *const AtomicU64,
}
unsafe extern "C" {
    static feo_m4_compiler: Compiler;
}

fn env_is(name: &CStr, value: &CStr) -> bool {
    unsafe {
        let p = getenv(name.as_ptr());
        !p.is_null() && CStr::from_ptr(p) == value
    }
}

unsafe fn at(array: Id, i: usize) -> Id {
    unsafe { send!(array,c"objectAtIndexedSubscript:", usize=>i;Id) }
}

unsafe fn color_from(c: Id) -> Color {
    unsafe {
        Color {
            pixel: send!(c,c"pixelFormat";usize) as u32,
            mask: send!(c,c"writeMask";usize) as u8,
            enabled: send!(c,c"isBlendingEnabled";bool).into(),
            src_rgb: send!(c,c"sourceRGBBlendFactor";usize) as u8,
            dst_rgb: send!(c,c"destinationRGBBlendFactor";usize) as u8,
            src_alpha: send!(c,c"sourceAlphaBlendFactor";usize) as u8,
            dst_alpha: send!(c,c"destinationAlphaBlendFactor";usize) as u8,
            rgb_op: send!(c,c"rgbBlendOperation";usize) as u8,
            alpha_op: send!(c,c"alphaBlendOperation";usize) as u8,
        }
    }
}

unsafe fn set_color(a: Id, c: Color) {
    unsafe {
        send!(a,c"setPixelFormat:",usize=>c.pixel as usize;());
        send!(a,c"setWriteMask:",usize=>c.mask as usize;());
        send!(a,c"setBlendingState:",isize=>c.enabled as isize;());
        send!(a,c"setSourceRGBBlendFactor:",usize=>c.src_rgb as usize;());
        send!(a,c"setDestinationRGBBlendFactor:",usize=>c.dst_rgb as usize;());
        send!(a,c"setRgbBlendOperation:",usize=>c.rgb_op as usize;());
        send!(a,c"setSourceAlphaBlendFactor:",usize=>c.src_alpha as usize;());
        send!(a,c"setDestinationAlphaBlendFactor:",usize=>c.dst_alpha as usize;());
        send!(a,c"setAlphaBlendOperation:",usize=>c.alpha_op as usize;());
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pso_col4(a: Id, c: Id) {
    unsafe {
        set_color(a, color_from(c));
    }
}

// Use a single conversion for the concrete and specialized forms. Metal
// returns a specialization descriptor with its fixed state at the defaults,
// even when the base is multisampled or uses vertex amplification.
unsafe fn fixed_and_colors(m: Id, d: Id, unspecialized: bool) {
    unsafe {
        send!(m,c"setRasterSampleCount:",usize=>send!(d,c"rasterSampleCount";usize);());
        send!(m,c"setAlphaToCoverageState:",isize=>isize::from(send!(d,c"isAlphaToCoverageEnabled";bool));());
        send!(m,c"setRasterizationEnabled:",bool=>send!(d,c"isRasterizationEnabled";bool);());
        send!(m,c"setInputPrimitiveTopology:",usize=>send!(d,c"inputPrimitiveTopology";usize);());
        let count = send!(d,c"maxVertexAmplificationCount";usize);
        if count > 1 {
            send!(m,c"setMaxVertexAmplificationCount:",usize=>count;());
        }
        if send!(d,c"supportIndirectCommandBuffers";bool) {
            send!(m,c"setSupportIndirectCommandBuffers:",isize=>1;());
        }
        let to = send!(m,c"colorAttachments";Id);
        let from = if unspecialized {
            null_mut()
        } else {
            send!(d,c"colorAttachments";Id)
        };
        for i in 0..8 {
            let a = at(to, i);
            let c = if unspecialized {
                Color {
                    pixel: 263,
                    mask: 16,
                    enabled: 2,
                    src_rgb: 19,
                    dst_rgb: 19,
                    src_alpha: 19,
                    dst_alpha: 19,
                    rgb_op: 5,
                    alpha_op: 5,
                }
            } else {
                color_from(at(from, i))
            };
            set_color(a, c);
        }
    }
}

unsafe fn descriptor(d: Id, unspec: bool, off: u64, pair: Pair, function: Function) -> Id {
    unsafe {
        let fragment = send!(d,c"fragmentFunction";Id);
        if fragment.is_null() && send!(d,c"isRasterizationEnabled";bool) {
            return null_mut();
        }
        let vertex = function(send!(d,c"vertexFunction";Id), off & MASK, pair.v);
        let pixel = if fragment.is_null() {
            null_mut()
        } else {
            function(fragment, off, pair.f)
        };
        if vertex.is_null() || (!fragment.is_null() && pixel.is_null()) {
            return null_mut();
        }
        let m = send!(objc_getClass(c"MTL4RenderPipelineDescriptor".as_ptr()),c"new";Id);
        send!(m,c"setVertexFunctionDescriptor:",Id=>vertex;());
        send!(m,c"setFragmentFunctionDescriptor:",Id=>pixel;());
        send!(m,c"setVertexDescriptor:",Id=>send!(d,c"vertexDescriptor";Id);());
        fixed_and_colors(m, d, unspec);
        objc_autorelease(m)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pso_desc4_sb(d: Id, unspec: i32, off: u64, pair: Pair) -> Id {
    unsafe { descriptor(d, unspec != 0, off, pair, feo_m4_compiler.function) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pso_desc4(d: Id, unspec: i32, off: u64) -> Id {
    unsafe { pso_desc4_sb(d, unspec, off, Pair::both(off)) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pso_whole_on() -> i32 {
    unsafe {
        let slot = &*feo_m4_compiler.whole;
        let old = slot.load(Relaxed);
        if old >= 0 {
            return old;
        }
        let enabled = i32::from(!env_is(c"DM_PSO_WHOLE", c"0"));
        if slot.swap(enabled, Relaxed) < 0 && enabled == 0 {
            dm_log(c"[dm] [nvn-mtl] DM_PSO_WHOLE=0: Metal 4 render pipelines use unspecialized bases + specialization (diagnostic)".as_ptr());
        }
        enabled
    }
}

unsafe fn label_is(d: Id, label: &CStr) -> bool {
    unsafe {
        let s = send!(d,c"label";Id);
        !s.is_null() && send!(s,c"isEqualToString:",Id=>string(label);bool)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pso_whole_direct(d: Id) -> i32 {
    unsafe {
        if !send!(d,c"isRasterizationEnabled";bool)
            || send!(d,c"fragmentFunction";Id).is_null()
            || label_is(d, FACE)
        {
            return 0;
        }
        i32::from(
            label_is(d, WHOLE)
                || (!label_is(d, PULL)
                    && pso_whole_on() != 0
                    && (feo_m4_compiler.has_src1_mrt)(d) == 0),
        )
    }
}

fn canonical(off: u64) -> u64 {
    let mut out = off & (MASK | SPEC_ZERO | SPEC_ROUND);
    if off & SPEC_ZERO != 0 {
        out |= off & (0xffff << 8);
    }
    if off & SPEC_ROUND != 0 {
        out |= off & (0xffffff << 24);
    }
    out
}
unsafe fn fill_base(d: Id, off: u64, pair: Pair, whole: bool, k: &mut BaseKey) {
    unsafe {
        k.vertex = send!(d,c"vertexFunction";Id);
        k.fragment = send!(d,c"fragmentFunction";Id);
        k.off = canonical(off);
        k.pair = pair;
        k.samples = send!(d,c"rasterSampleCount";usize) as u32;
        k.a2c = send!(d,c"isAlphaToCoverageEnabled";bool).into();
        k.raster = send!(d,c"isRasterizationEnabled";bool).into();
        k.topology = send!(d,c"inputPrimitiveTopology";usize) as u32;
        k.amplification = send!(d,c"maxVertexAmplificationCount";usize) as u32;
        k.indirect = send!(d,c"supportIndirectCommandBuffers";bool).into();
        if whole {
            k.whole = 1;
            let attachments = send!(d,c"colorAttachments";Id);
            for (i, c) in k.colors.iter_mut().enumerate() {
                *c = color_from(at(attachments, i));
            }
        }
        let vd = send!(d,c"vertexDescriptor";Id);
        if !vd.is_null() {
            let attrs = send!(vd,c"attributes";Id);
            let layouts = send!(vd,c"layouts";Id);
            for i in 0..31 {
                let a = at(attrs, i);
                let l = at(layouts, i);
                k.attrs[i] = [
                    send!(a,c"format";usize) as u32,
                    send!(a,c"offset";usize) as u32,
                    send!(a,c"bufferIndex";usize) as u32,
                ];
                k.layouts[i] = [
                    send!(l,c"stride";usize) as u32,
                    send!(l,c"stepFunction";usize) as u32,
                    send!(l,c"stepRate";usize) as u32,
                ];
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pbase_key_of_sb(d: Id, off: u64, pair: Pair, key: *mut BaseKey) {
    unsafe {
        key.write(BaseKey::default());
        fill_base(d, off, pair, pso_whole_direct(d) != 0, &mut *key);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pbase_key_of(d: Id, off: u64, key: *mut BaseKey) {
    unsafe {
        pbase_key_of_sb(d, off, Pair::both(off), key);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pso_desc_formats_valid(d: Id, slot: *mut i32, format: *mut u32) -> i32 {
    unsafe {
        let colors = send!(d,c"colorAttachments";Id);
        for i in 0..8 {
            let pf = send!(at(colors,i),c"pixelFormat";usize) as u32;
            if pso_color_valid(pf) == 0 {
                if !slot.is_null() {
                    *slot = i as i32;
                }
                if !format.is_null() {
                    *format = pf;
                }
                return 0;
            }
        }
        if !slot.is_null() {
            *slot = -1;
        }
        pso_ds_valid(
            send!(d,c"depthAttachmentPixelFormat";usize) as u32,
            send!(d,c"stencilAttachmentPixelFormat";usize) as u32,
        )
    }
}

// A new-prefixed method on some OS versions returns an autoreleased object.
// Only the first request probes ownership. A weak reference that survives
// the inner pool denotes a +1 return. In both cases hand out a +0 result.
#[unsafe(no_mangle)]
unsafe extern "C" fn spec_desc(base: Id, own: &AtomicI32) -> Id {
    unsafe {
        let get = || send!(base,c"newRenderPipelineDescriptorForSpecialization";Id);
        match own.load(Relaxed) {
            1 => return objc_autorelease(get()),
            2 => {}
            _ => {
                let pool = objc_autoreleasePoolPush();
                let raw = get();
                let mut weak = null_mut();
                objc_initWeak(&mut weak, raw);
                objc_autoreleasePoolPop(pool);
                let kept = Owned(objc_loadWeakRetained(&mut weak));
                objc_destroyWeak(&mut weak);
                if raw.is_null() {
                    return null_mut();
                }
                if !kept.0.is_null() {
                    own.store(1, Relaxed);
                    return objc_autorelease(raw);
                }
                own.store(2, Relaxed);
            }
        }
        let pool = objc_autoreleasePoolPush();
        let result = objc_retain(get());
        objc_autoreleasePoolPop(pool);
        objc_autorelease(result)
    }
}

unsafe fn sparse_retry(
    has_sparse: bool,
    known_bad: impl FnOnce() -> bool,
    mark_bad: impl FnOnce(),
    mut compile: impl FnMut(bool, ErrorSlot) -> Id,
    error: ErrorSlot,
) -> Id {
    if has_sparse && known_bad() {
        return compile(true, error);
    }
    let mut e = null_mut();
    let ps = compile(false, &mut e);
    unsafe {
        if ps.is_null() && has_sparse && (feo_m4_compiler.died)(e) != 0 {
            let mut e2 = null_mut();
            let retry = compile(true, &mut e2);
            if !retry.is_null() {
                mark_bad();
                dm_log(c"[dm] [nvn-mtl] pipeline compiled with dm_sparse_off=false after compiler crash".as_ptr());
                return retry;
            }
            if !error.is_null() {
                *error = if e2.is_null() { e } else { e2 };
            }
        } else if !error.is_null() && !e.is_null() {
            *error = e;
        }
    }
    ps
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pso_build_dev_sb(d: Id, off: u64, pair: Pair, error: ErrorSlot) -> Id {
    unsafe {
        let c = &feo_m4_compiler;
        let vertex = send!(d,c"vertexFunction";Id);
        let fragment = send!(d,c"fragmentFunction";Id);
        let v = if off & SPARSE != 0 {
            (c.function)(vertex, off & MASK, pair.v)
        } else {
            null_mut()
        };
        let f = if off & SPARSE != 0 && !fragment.is_null() {
            (c.function)(fragment, off, pair.f)
        } else {
            null_mut()
        };
        sparse_retry(
            (c.sparse_off)(v) != 0 || (c.sparse_off)(f) != 0,
            || (c.known_bad)(v, f, null_mut()) != 0,
            || (c.mark_bad)(v, f, null_mut()),
            |fallback, e| {
                let spec = if fallback { off & !SPARSE } else { off };
                let vf = (c.legacy_function)(vertex, spec & MASK, pair.v);
                let ff = (c.legacy_function)(fragment, spec, pair.f);
                if vf == vertex && ff == fragment {
                    return (c.device)(d, e);
                }
                let copy = Owned(send!(d,c"copy";Id));
                send!(copy.0,c"setVertexFunction:",Id=>vf;());
                send!(copy.0,c"setFragmentFunction:",Id=>ff;());
                (c.device)(copy.0, e)
            },
            error,
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pso_build_dev(d: Id, off: u64, error: ErrorSlot) -> Id {
    unsafe { pso_build_dev_sb(d, off, Pair::both(off), error) }
}

unsafe fn fail(error: ErrorSlot, code: isize, text: &str) -> Id {
    unsafe {
        if !error.is_null() {
            let msg = CString::new(text).expect("static pipeline diagnostic");
            let info = send!(objc_getClass(c"NSDictionary".as_ptr()),c"dictionaryWithObject:forKey:",Id=>string(&msg),Id=>NSLocalizedDescriptionKey;Id);
            *error = send!(objc_getClass(c"NSError".as_ptr()),c"errorWithDomain:code:userInfo:",Id=>string(c"nxnative.NVN.Pipeline"),isize=>code,Id=>info;Id);
        }
        null_mut()
    }
}

// Keep PbaseBuild as the table value. Other replay paths can plant a
// lookup in this map. Use addresses of its ARC slots rather than assuming
// Objective-C ivar offsets. A local +1 reference pins the fields while
// another thread removes the job after publication.
#[repr(C)]
struct Job {
    done: *mut Id,
    looked: *mut Id,
    ps: *mut Id,
    found: *mut Id,
    error: *mut Id,
    compiled: *mut i32,
    archived: *mut i32,
    found_arch: *mut i32,
}
unsafe extern "C" {
    fn feo_m4_job(job: Id) -> Job;
}
unsafe fn enter_group(slot: *mut Id) {
    unsafe {
        let group = Owned(dispatch_group_create());
        dispatch_group_enter(group.0);
        objc_storeStrong(slot, group.0);
    }
}

unsafe fn add(counter: *const AtomicU64, n: u64) {
    unsafe {
        (*counter).fetch_add(n, SeqCst);
    }
}

impl Compiler {
    unsafe fn archive_count(&self) {
        unsafe {
            (*self.archive_n).store((*self.cache.archive).n, Relaxed);
        }
    }

    unsafe fn resolve(&self, d: Id, k: &BaseKey, compile: bool, error: ErrorSlot) -> (Id, i32) {
        let key = ptr::from_ref(k).cast::<u8>();
        unsafe {
            let (_hold, owner, known) = loop {
                let mut archived = 0;
                os_unfair_lock_lock(self.lock);
                let base = self.cache.get(key, &mut archived);
                self.archive_count();
                if !base.is_null() {
                    // Retain before unlocking, as the trim thread can drop the cache hold.
                    let result = objc_retain(base);
                    os_unfair_lock_unlock(self.lock);
                    add(self.reused, 1);
                    return (objc_autorelease(result), archived);
                }
                let known = !nvn_hm_get(self.miss, key).is_null();
                if known && !compile {
                    os_unfair_lock_unlock(self.lock);
                    return (null_mut(), 0);
                }
                let raw = nvn_hm_get(self.pending, key);
                if raw.is_null() {
                    let hold = Owned(send!(objc_getClass(c"PbaseBuild".as_ptr()),c"new";Id));
                    let job = feo_m4_job(hold.0);
                    enter_group(job.done);
                    enter_group(job.looked);
                    nvn_hm_put(self.pending, key, objc_retain(hold.0));
                    os_unfair_lock_unlock(self.lock);
                    break (hold, job, known);
                }
                let hold = Owned(objc_retain(raw));
                os_unfair_lock_unlock(self.lock);
                let job = feo_m4_job(hold.0);
                // A lookup-only waiter must never queue behind compaction
                // or behind the owner's compile on an archive miss.
                dispatch_group_wait(if compile { *job.done } else { *job.looked }, u64::MAX);
                let base = if compile { *job.ps } else { *job.found };
                if !base.is_null() {
                    let archived = if compile {
                        *job.archived
                    } else {
                        *job.found_arch
                    };
                    add(self.reused, 1);
                    return (objc_autorelease(objc_retain(base)), archived);
                }
                if !compile {
                    return (null_mut(), 0);
                }
                if *job.compiled != 0 {
                    if !error.is_null() {
                        *error = objc_autorelease(objc_retain(*job.error));
                    }
                    return (null_mut(), 0);
                }
                // A lookup-only owner missed. Reacquire the lock and elect
                // exactly one waiting compiler to build this base.
            };

            let t0 = (self.now)();
            let layout = i32::from(k.whole != 0 || k.attrs.iter().any(|a| a[0] != 0));
            let mut from_run = 0;
            let mut fallback = null_mut();
            let mut base = if known {
                null_mut()
            } else {
                (self.lookup)(d, layout, &mut from_run, null_mut(), &mut fallback)
            };
            let t1 = (self.now)();
            let compact = from_run != 0
                && *self.compact_enabled != 0
                && (*self.warm_running).load(Relaxed) != 0;
            let hit = !base.is_null();
            let archived = i32::from(hit && k.raster != 0 && !compact);
            if hit {
                add(self.archived, 1);
                add(self.hits, 1);
                add(self.hit_ns, t1.wrapping_sub(t0));
            }
            objc_storeStrong(owner.found, base);
            *owner.found_arch = archived;
            dispatch_group_leave(*owner.looked);
            let mut be = null_mut();
            if hit && compact {
                // Capturing original functions avoids mixing archive imports
                // with fresh bases in the Metal serializer.
                let mut captured = 0;
                if (self.capturing)() != 0 {
                    let source = if fallback.is_null() { d } else { fallback };
                    let copy = (self.capture)(source, null_mut(), layout, &mut captured);
                    if !copy.is_null() {
                        base = copy;
                    }
                }
                add(self.compact_ns, (self.now)().wrapping_sub(t1));
                if captured != 0 {
                    (*self.compacted).fetch_add(1, SeqCst);
                    (*self.compact_bases).fetch_add(1, SeqCst);
                } else {
                    (*self.compact_bad).store(1, SeqCst);
                }
            }
            if !hit {
                if !known && (self.any_archive)() != 0 {
                    add(self.misses, 1);
                    add(self.miss_ns, t1.wrapping_sub(t0));
                }
                if compile {
                    base = (self.capture)(d, &mut be, layout, null_mut());
                    add(self.comp_ns, (self.now)().wrapping_sub(t1));
                    if !base.is_null() {
                        add(self.built, 1);
                        if (*self.cap).load(SeqCst) != 0 {
                            (self.note_new)();
                        }
                    }
                }
            }
            if !base.is_null() || compile {
                add(self.base_ns, (self.now)().wrapping_sub(t0));
            }
            os_unfair_lock_lock(self.lock);
            if !base.is_null() {
                self.cache.store(key, base, archived);
                if archived != 0 {
                    nvn_hm_del(self.trimmed, key);
                }
                self.archive_count();
            } else if !known {
                let marker = send!(objc_getClass(c"NSNull".as_ptr()),c"null";Id);
                drop(Owned(nvn_hm_put(self.miss, key, objc_retain(marker))));
            }
            objc_storeStrong(owner.ps, base);
            *owner.archived = archived;
            if compile && !hit {
                objc_storeStrong(owner.error, be);
                *owner.compiled = 1;
            }
            drop(Owned(nvn_hm_del(self.pending, key)));
            dispatch_group_leave(*owner.done);
            os_unfair_lock_unlock(self.lock);
            if base.is_null() && compile && !error.is_null() {
                *error = be;
            }
            (base, archived)
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pso_build_ex_sb(
    d: Id,
    off: u64,
    pair: Pair,
    error: ErrorSlot,
    compile: i32,
    archived_out: *mut i32,
) -> Id {
    unsafe {
        let c = &feo_m4_compiler;
        if !archived_out.is_null() {
            *archived_out = 0;
        }
        let (mut slot, mut format) = (-1, 0);
        if pso_desc_formats_valid(d, &mut slot, &mut format) == 0 {
            if error.is_null() {
                return null_mut();
            }
            let msg = if slot >= 0 {
                format!(
                    "invalid color attachment {slot} pipeline format {format} (compile={compile})"
                )
            } else {
                format!(
                    "invalid depth/stencil pipeline formats {}/{} (compile={compile})",
                    send!(d,c"depthAttachmentPixelFormat";usize),
                    send!(d,c"stencilAttachmentPixelFormat";usize)
                )
            };
            return fail(error, 1, &msg);
        }
        let compiler = (c.compiler)() != 0;
        let raster = send!(d,c"isRasterizationEnabled";bool);
        let face = raster && label_is(d, FACE);
        let compiling_error = if compile == 0 { null_mut() } else { error };
        if (face || (raster && label_is(d, WHOLE))) && (c.has_src1_mrt)(d) != 0 {
            return fail(
                compiling_error,
                3,
                "dual-source blending with multiple render targets is unsupported on whole pipelines",
            );
        }
        let whole = !face && pso_whole_direct(d) != 0;
        let b = if compiler {
            descriptor(d, raster && !whole && !face, off, pair, c.function)
        } else {
            null_mut()
        };
        if face {
            if b.is_null() {
                return fail(
                    compiling_error,
                    2,
                    "a colour-mapped pipeline needs the Metal 4 compiler and function descriptors",
                );
            }
            if compile == 0 {
                return null_mut();
            }
            send!(b,c"setColorAttachmentMappingState:",isize=>1;());
            let fb = (c.fallback)(b);
            return sparse_retry(
                !fb.is_null(),
                || (c.desc_bad)(b) != 0,
                || (c.mark_desc_bad)(b),
                |fallback, e| (c.plain)(if fallback { fb } else { b }, e),
                error,
            );
        }
        if b.is_null() {
            if compile == 0 {
                return null_mut();
            }
            if (c.has_src1_mrt)(d) != 0 {
                return fail(
                    error,
                    3,
                    "dual-source blending with multiple render targets is unsupported on MTLDevice pipelines",
                );
            }
            add(c.legacy, 1);
            return pso_build_dev_sb(d, off, pair, error);
        }
        let mut k = BaseKey::default();
        fill_base(d, off, pair, whole, &mut k);
        let (base, archived) = c.resolve(b, &k, compile != 0, error);
        if base.is_null() {
            return base;
        }
        let result = if !raster || whole || *c.pre_tool != 0 {
            base
        } else {
            let start = (c.now)();
            let desc = spec_desc(base, &*c.own);
            fixed_and_colors(desc, d, false);
            let ps = (c.specialize)(desc, base, error);
            if !ps.is_null() {
                add(c.spec, 1);
            }
            add(c.spec_ns, (c.now)().wrapping_sub(start));
            ps
        };
        if !result.is_null() && !archived_out.is_null() {
            *archived_out = archived;
        }
        result
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pso_build_ex_a(
    d: Id,
    off: u64,
    e: ErrorSlot,
    compile: i32,
    archived: *mut i32,
) -> Id {
    unsafe { pso_build_ex_sb(d, off, Pair::both(off), e, compile, archived) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pso_build_ex(d: Id, off: u64, e: ErrorSlot, compile: i32) -> Id {
    unsafe { pso_build_ex_a(d, off, e, compile, null_mut()) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pso_build(d: Id, off: u64, e: ErrorSlot) -> Id {
    unsafe { pso_build_ex_a(d, off, e, 1, null_mut()) }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Key {
    vs: Id,
    fs: Id,
    colors: [u32; 8],
    depth: u32,
    stencil: u32,
    samples: u32,
    enabled: u32,
    channels: u32,
    coverage: u32,
    blend: [u64; 8],
    attrs: [u32; 16],
    streams: [[u32; 2]; 16],
    logical: [u8; 8],
    function: Id,
    alpha: u32,
    logic: u32,
    high: [u32; 16],
    border: u8,
    checked: u8,
    wide: u8,
    indirect: u8,
    early: u8,
    mark_off: u8,
    sparse: u8,
    bias: u8,
}
#[repr(C)]
struct Binding {
    kind: u8,
    flags: [u8; 3],
    reg: u16,
    other: [u8; 18],
    sized: u8,
    tail: [u8; 3],
}
#[repr(C)]
struct Buffer {
    stage: i32,
    index: i32,
    address: u64,
    size: u64,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Shader {
    name: *const c_char,
    live: *const AtomicU32,
    bindings: *const Binding,
    inputs: *const u8,
    count: i32,
    input_count: i32,
    stage: i32,
    outputs: u32,
    sparse: u8,
    pool: u8,
    image_writes: u8,
    tex_pool: u8,
    depth_zero: u8,
    blend_zero: u8,
    early: u8,
    pull: u8,
    layer: u8,
    typed: u8,
}
#[repr(C)]
struct Raster {
    map: *const u8,
    blend: *const u64,
    attributes: *const u32,
    streams: *const [u32; 2],
    nattr: i32,
    enabled: u32,
    channels: u32,
    coverage: u32,
    bias: u8,
    indirect: u8,
    depth: u8,
    test: u8,
    write: u8,
    always: u8,
    stencil: u8,
    counting: u8,
}
#[repr(C)]
struct Geometry {
    function: Id,
    pipeline: *mut Id,
    mask: *mut u32,
    wide: *mut u8,
    failed: *mut i8,
}
#[repr(C)]
struct Keys {
    address: unsafe extern "C" fn(u64, u64, *mut Id, *mut u64, *mut u64, *mut u64) -> i32,
    zero: unsafe extern "C" fn(*const u32, *const u8, u32, *const u64) -> u32,
    round: unsafe extern "C" fn(*const u32, *const u8, u32, *const u64, i32) -> u32,
    fits: Toggle,
    device: Compile,
    defer: unsafe extern "C" fn(Id),
    alpha: unsafe extern "C" fn(Id, *const u32, *const u8) -> u32,
    logic: unsafe extern "C" fn(*const Key, Id, i32) -> u32,
    mark_off: Toggle,
    border: unsafe extern "C" fn(Id, i32) -> i32,
    ubo: *const [Buffer; 16],
    ssbo: *const [Buffer; 16],
    wide: *const AtomicI32,
}
const _: () = {
    assert!(size_of::<Key>() == 424 && core::mem::offset_of!(Key, border) == 416);
    assert!(size_of::<Binding>() == 28 && core::mem::offset_of!(Binding, sized) == 24);
    assert!(size_of::<Shader>() == 64 && size_of::<Raster>() == 56);
};
unsafe extern "C" {
    static feo_m4_keys: Keys;
    fn feo_m4_read_shader(shader: Id) -> Shader;
    fn feo_m4_read_raster() -> Raster;
    fn feo_m4_read_geometry(shader: Id) -> Geometry;
    fn feo_pipeline_layout(
        key: *mut Key,
        inputs: *const u8,
        count: i32,
        attributes: *const u32,
        len: i32,
        streams: *const [u32; 2],
    );
    fn pso_key_vbuf_bias(key: *mut Key, bias: u32);
    fn nvn_sparse_gen() -> u64;
    fn nvn_sparse_alias(lo: u64, hi: u64) -> i32;
    fn objc_storeStrong(slot: *mut Id, obj: Id);
}

impl Shader {
    unsafe fn needs_sparse(self, stage: i32) -> bool {
        unsafe {
            if self.sparse == 0 || nvn_sparse_gen() == 0 || !(0..7).contains(&stage) {
                return false;
            }
            let ops = &feo_m4_keys;
            for i in 0..self.count.max(0) as usize {
                let b = &*self.bindings.add(i);
                if b.sized == 0 || b.reg >= 16 {
                    continue;
                }
                let buffers = match b.kind {
                    6 => ops.ssbo,
                    12 => ops.ubo,
                    _ => continue,
                };
                let u = &(*buffers.add(stage as usize))[b.reg as usize];
                if u.address == 0
                    || u.size == 0
                    || u.address & 3 != 0
                    || u.size / 4 > i32::MAX as u64
                {
                    continue;
                }
                let (mut metal, mut offset, mut gpu, mut length) = (null_mut(), 0, 0, 0);
                if (ops.address)(
                    u.address,
                    u.size,
                    &mut metal,
                    &mut offset,
                    &mut gpu,
                    &mut length,
                ) != 0
                    && length > offset
                    && length - offset >= u.size
                {
                    continue;
                }
                if nvn_sparse_alias(u.address, u.address.wrapping_add(u.size)) != 0 {
                    return true;
                }
            }
            false
        }
    }
    unsafe fn checked(shaders: &[Self]) -> u8 {
        if shaders.iter().all(|s| s.live.is_null()) {
            return 0;
        }
        unsafe {
            if (feo_m4_keys.fits)() == 0 {
                return 255;
            }
            shaders
                .iter()
                .filter(|s| !s.live.is_null())
                .map(|s| (*s.live).load(Acquire).count_ones())
                .sum::<u32>()
                .min(254) as u8
        }
    }
    unsafe fn mask(self) -> u32 {
        if self.live.is_null() {
            u32::MAX
        } else {
            unsafe { !(*self.live).load(Acquire) }
        }
    }
    unsafe fn compute_mask(self) -> u32 {
        unsafe {
            if self.live.is_null() {
                u32::MAX
            } else if (feo_m4_keys.fits)() == 0 {
                0
            } else {
                self.mask()
            }
        }
    }
    fn early_allowed(self, state: &Raster) -> bool {
        self.early != 0
            && state.depth != 0
            && state.test != 0
            && state.write == 0
            && state.always == 0
            && state.stencil == 0
            && state.counting == 0
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn sbuf_sparse_need_sh(sh: Id, stage: i32) -> i32 {
    unsafe { feo_m4_read_shader(sh).needs_sparse(stage).into() }
}

fn pair_flags(k: &Key) -> u64 {
    (u64::from(k.border == 0) * BORDER)
        | (u64::from(k.sparse == 0) * SPARSE)
        | (u64::from(k.checked == 0) * SB)
        | (u64::from(k.wide != 0) * GMEM_WIDE)
}

// Each output selects two zero-factor bits and three rounding bits. Unknown
// reflection supplies all ones, so both words survive unchanged.
fn blend_flags(mask: u64, zero: u32, round: u32, outputs: u32) -> u64 {
    let mut bits = 0u64;
    let mut selected = outputs & 255;
    while selected != 0 {
        let i = selected.trailing_zeros();
        bits |= (3u64 << (8 + 2 * i)) | (7u64 << (24 + 3 * i));
        selected &= selected - 1;
    }
    mask | SPEC_ZERO
        | SPEC_ROUND
        | ((((zero as u64 & 0xffff) << 8) | ((round as u64) << 24)) & bits)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pso_off(k: &Key, fs: Id, merged: i32) -> u64 {
    unsafe {
        let mut mask = pair_flags(k);
        if k.mark_off != 0 {
            mask |= POOL_MARK;
        }
        if k.bias != 0 {
            if feo_m4_read_shader(k.vs).depth_zero != 0 {
                mask |= BIAS_Z0;
            }
            return mask;
        }
        if fs.is_null() {
            return mask;
        }
        let pixel = feo_m4_read_shader(fs);
        if pixel.blend_zero == 0 {
            return mask;
        }
        let lm = if merged != 0 {
            k.logical.as_ptr()
        } else {
            ptr::null()
        };
        let zero = (feo_m4_keys.zero)(k.colors.as_ptr(), lm, k.enabled, k.blend.as_ptr());
        let round = (feo_m4_keys.round)(
            k.colors.as_ptr(),
            lm,
            k.enabled,
            k.blend.as_ptr(),
            i32::from(k.logic != 0),
        );
        blend_flags(mask, zero, round, pixel.outputs)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn sb_fits_elig3(a: Id, b: Id, c: Id) -> i32 {
    unsafe {
        [a, b, c]
            .into_iter()
            .any(|s| !s.is_null() && !feo_m4_read_shader(s).live.is_null())
            .into()
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn sb_checked_need3(a: Id, b: Id, c: Id) -> u8 {
    unsafe {
        Shader::checked(&[
            feo_m4_read_shader(a),
            feo_m4_read_shader(b),
            feo_m4_read_shader(c),
        ])
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn sb_checked_need(a: Id, b: Id) -> u8 {
    unsafe { Shader::checked(&[feo_m4_read_shader(a), feo_m4_read_shader(b)]) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn sb_mask_for(s: Id, checked: u8) -> u32 {
    match checked {
        0 => u32::MAX,
        255 => 0,
        _ => unsafe { feo_m4_read_shader(s).mask() },
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn sb_pair_of(k: &Key, vs: Id, fs: Id) -> Pair {
    unsafe {
        Pair {
            v: sb_mask_for(vs, k.checked),
            f: sb_mask_for(fs, k.checked),
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cps_sb_mask(cs: Id) -> u32 {
    unsafe { feo_m4_read_shader(cs).compute_mask() }
}
fn compute_flags(sb: u32, wide: bool) -> u64 {
    (u64::from(sb == u32::MAX) * SB) | (u64::from(wide) * GMEM_WIDE)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cps_off(cs: Id, border: i32, pmark: i32, sparse: i32) -> i32 {
    unsafe {
        let s = feo_m4_read_shader(cs);
        let wide = (*feo_m4_keys.wide).load(Relaxed) != 0;
        let mut flags = compute_flags(s.compute_mask(), wide);
        if border == 0 {
            flags |= BORDER;
        }
        if pmark != 0 && s.tex_pool != 0 {
            flags |= POOL_MARK;
        }
        if sparse == 0 {
            flags |= SPARSE;
        }
        flags as i32
    }
}

unsafe fn error_text(error: Id) -> *const c_char {
    unsafe { send!(send!(error,c"localizedDescription";Id),c"UTF8String";*const c_char) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn geo_pso_for(sh: Id, label: *const c_char, min: u32, sticky: i32) -> Id {
    if sh.is_null() {
        return null_mut();
    }
    unsafe {
        let geo = feo_m4_read_geometry(sh);
        if geo.function.is_null() || (sticky != 0 && *geo.failed != 0) {
            return null_mut();
        }
        let s = feo_m4_read_shader(sh);
        let mask = s.compute_mask();
        let wide = u8::from((*feo_m4_keys.wide).load(Relaxed) != 0);
        let old = *geo.pipeline;
        let enough = |p: Id| send!(p,c"maxTotalThreadsPerThreadgroup";usize) >= min as usize;
        if !old.is_null() && *geo.mask == mask && *geo.wide == wide {
            return if enough(old) { old } else { null_mut() };
        }
        let spec = compute_flags(mask, wide != 0);
        let mut error = null_mut();
        let ps = (feo_m4_keys.device)(
            (feo_m4_compiler.legacy_function)(geo.function, spec, mask),
            &mut error,
        );
        if ps.is_null() || !enough(ps) {
            if sticky != 0 {
                (feo_m4_keys.defer)(old);
                objc_storeStrong(geo.pipeline, null_mut());
                *geo.failed = 1;
            }
            let reason = if !ps.is_null() {
                c"threadgroup limit too small".as_ptr()
            } else if !error.is_null() {
                error_text(error)
            } else {
                c"pipeline build failed".as_ptr()
            };
            dm_log(
                c"[dm] [nvn-mtl] [RED] %s %s: %s".as_ptr(),
                label,
                s.name,
                reason,
            );
            return null_mut();
        }
        // An in-flight Metal 4 command buffer borrows the replaced state.
        (feo_m4_keys.defer)(old);
        objc_storeStrong(geo.pipeline, ps);
        *geo.mask = mask;
        *geo.wide = wide;
        ps
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pso_early_read_only(fs: Id) -> i32 {
    unsafe {
        feo_m4_read_shader(fs)
            .early_allowed(&feo_m4_read_raster())
            .into()
    }
}
impl Key {
    fn normalize(&mut self, merged: bool) {
        unsafe {
            crate::pipeline::pso_ds_pair(&mut self.depth, &mut self.stencil);
        }
        for i in 0..8 {
            if !merged && self.colors[i] == 0 {
                self.enabled &= !(1 << i);
                self.channels &= !(15 << (4 * i));
            }
            self.blend[i] = if self.enabled & (1 << i) == 0 {
                0
            } else {
                self.blend[i] & ((1 << 47) - 1)
            };
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pso_key_fill(
    out: *mut Key,
    vs: Id,
    mut fs: Id,
    colors: &[u32; 8],
    depth: u32,
    stencil: u32,
    samples: u32,
    merged: i32,
) {
    unsafe {
        let ops = &feo_m4_keys;
        let state = feo_m4_read_raster();
        if state.bias != 0 {
            fs = null_mut();
        }
        out.write(Key {
            vs,
            fs,
            colors: *colors,
            depth,
            stencil,
            samples,
            enabled: state.enabled,
            channels: state.channels,
            coverage: state.coverage,
            bias: state.bias,
            indirect: state.indirect,
            ..Key::default()
        });
        let k = &mut *out;
        let v = feo_m4_read_shader(vs);
        let f = feo_m4_read_shader(fs);
        if k.bias == 0 {
            k.alpha = (ops.alpha)(
                fs,
                colors.as_ptr(),
                if merged != 0 { state.map } else { ptr::null() },
            );
            for i in 0..8 {
                if k.colors[i] != 0 || merged != 0 {
                    k.blend[i] = *state.blend.add(i);
                }
            }
            k.logic = (ops.logic)(k, fs, merged);
            k.early = u8::from(
                merged == 0
                    && depth != 0
                    && k.coverage == 0
                    && k.alpha == 0
                    && k.logic == 0
                    && f.early_allowed(&state),
            );
        }
        k.mark_off = u8::from(
            (v.pool | f.pool) != 0
                && (v.image_writes | f.image_writes) == 0
                && (ops.mark_off)() != 0,
        );
        k.sparse = if v.needs_sparse(v.stage) || f.needs_sparse(1) {
            2
        } else {
            0
        };
        k.checked = Shader::checked(&[v, f]);
        k.wide = u8::from((*ops.wide).load(Relaxed) != 0);
        let border = (ops.border)(vs, v.stage);
        k.border = if k.bias != 0 {
            border as u8
        } else {
            u8::from(border != 0 || (ops.border)(fs, 1) != 0)
        };
        feo_pipeline_layout(
            k,
            v.inputs,
            v.input_count,
            state.attributes,
            state.nattr,
            state.streams,
        );
        k.normalize(merged != 0);
    }
}

// The pending table itself stays in the renderer so teardown can clear its
// strong references. Access is under its mutex, including the short windows
// in which a slot can be reclaimed by a speculative admission.
#[repr(C)]
struct Pending {
    key: Key,
    state: Id,
    desc: Id,
    used: i32,
    done: i32,
    running: i32,
    demand: i32,
    taking: i32,
    archived: i32,
    off: u64,
    pair: Pair,
    generation: u32,
    order: u64,
}
#[repr(C)]
struct Amplified {
    key: Key,
    state: Id,
    done: i32,
}
const _: () = {
    assert!(size_of::<Pending>() == 496 && core::mem::offset_of!(Pending, order) == 488);
    assert!(size_of::<Amplified>() == 440);
};
#[repr(C)]
struct Jobs {
    slots: *mut Pending,
    mu: Id,
    cv: Id,
    wait: unsafe extern "C" fn(Id, Id) -> i32,
    teardown: *const AtomicI32,
    kicked: *const AtomicU64,
    finished: *const AtomicU64,
    taken: *mut u64,
    stolen: *mut u64,
    submit_mark: *mut u64,
    serial: *const u64,
    pipelines: Cache,
    hybrid: Cache,
    failed: *mut Map,
    pull_failed: *mut Map,
    demand: *mut Map,
    pull: *mut i32,
    made: *const AtomicU64,
    none: *const AtomicU64,
    queued: *const AtomicU64,
    hy_ns: *const AtomicU64,
    hy_lock: *mut u32,
    kick_set: *mut Id,
    amp_lock: *mut u32,
    amp: *mut Amplified,
    amp_n: *mut i32,
    face: Id,
    amplified: Id,
    discard: Id,
    bp_n: *mut u64,
    bp_ns: *mut u64,
    wait_n: *mut u64,
    wait_ns: *mut u64,
    pred_ns: *const AtomicU64,
    desc: unsafe extern "C" fn(*const Key, Id, Id, Id, i32) -> Id,
    pull_fn: unsafe extern "C" fn(Id) -> Id,
    convert: unsafe extern "C" fn(Id, *const Key) -> i32,
    predict: unsafe extern "C" fn(),
}
unsafe extern "C" {
    static feo_m4_jobs: Jobs;
    fn feo_pipeline_slot(slots: *const Pending, key: *const Key, spec: i32) -> i32;
    fn feo_m4_budget(budget: Id) -> *mut u32;
    fn feo_m4_push(q: Id, slot: i32, generation: u32, d: Id, off: u64, pair: Pair);
    fn feo_m4_amplify(i: i32, face: i32, d: Id, off: u64, pair: Pair, vs: Id, fs: Id);
    fn feo_m4_record(k: *const Key, vs: Id, fs: Id, merged: i32);
    fn feo_m4_trace(k: *const Key, vs: Id, fs: Id, hit: i32);
    fn pso_gen_peek(hot: *const Map, warm: *const Map, k: *const u8) -> Id;
    fn pthread_mutex_lock(m: Id) -> i32;
    fn pthread_mutex_unlock(m: Id) -> i32;
    fn pthread_cond_broadcast(cv: Id) -> i32;
    fn dispatch_queue_create(label: *const c_char, attr: Id) -> Id;
    fn dispatch_queue_attr_make_with_qos_class(attr: Id, qos: u32, priority: i32) -> Id;
    fn dispatch_get_global_queue(qos: isize, flags: usize) -> Id;
    fn sysctlbyname(
        name: *const c_char,
        buffer: Id,
        len: *mut usize,
        new: Id,
        new_len: usize,
    ) -> i32;
}

fn queue_count(performance_cores: i32) -> usize {
    (performance_cores / 2).clamp(1, 8) as usize
}

struct Queues {
    ids: [usize; 8],
    count: usize,
    index: AtomicU32,
}

// Use one utility queue per pair of performance cores for the compiles
// behind stand-ins. Predictions stay on the global user-initiated queue.
// The queues and their +1 references live across embedded session resets.
#[unsafe(no_mangle)]
unsafe extern "C" fn pp_bg_queue() -> Id {
    #[unsafe(link_section = "__DATA,__dm_keep")]
    static QUEUES: OnceLock<Queues> = OnceLock::new();
    let queues = QUEUES.get_or_init(|| unsafe {
        let mut cores = 0i32;
        let mut size = size_of::<i32>();
        if sysctlbyname(
            c"hw.perflevel0.physicalcpu".as_ptr(),
            (&raw mut cores).cast(),
            &mut size,
            null_mut(),
            0,
        ) != 0
        {
            cores = 2;
        }
        let count = queue_count(cores);
        let mut ids = [0usize; 8];
        let attr = dispatch_queue_attr_make_with_qos_class(null_mut(), 0x11, 0);
        for id in &mut ids[..count] {
            *id = dispatch_queue_create(c"dm.nvn.pso-bg".as_ptr(), attr) as usize;
        }
        Queues {
            ids,
            count,
            index: AtomicU32::new(0),
        }
    });
    let index = queues.index.fetch_add(1, Relaxed) as usize % queues.count;
    queues.ids[index] as Id
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pso_predict_due(fresh: i32) -> i32 {
    unsafe {
        let j = &feo_m4_jobs;
        if fresh == 0 || *j.submit_mark == *j.serial {
            return 0;
        }
        *j.submit_mark = *j.serial;
        1
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pso_pend_find(k: &Key) -> i32 {
    unsafe { feo_pipeline_slot(feo_m4_jobs.slots, k, -1) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pso_pend_slot(k: &Key, spec: i32, generation: *mut u32) -> i32 {
    unsafe {
        let j = &feo_m4_jobs;
        let index = feo_pipeline_slot(j.slots, k, spec);
        if index < 0 {
            return -1;
        }
        let p = &mut *j.slots.add(index as usize);
        p.key = *k;
        objc_storeStrong(&mut p.state, null_mut());
        objc_storeStrong(&mut p.desc, null_mut());
        p.used = 1;
        p.done = 0;
        p.running = 0;
        p.taking = 0;
        p.archived = 0;
        p.demand = i32::from(spec == 0);
        p.order = (*j.kicked).fetch_add(1, SeqCst).wrapping_add(1);
        p.generation = p.generation.wrapping_add(1);
        *generation = p.generation;
        index
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pso_pend_start_sb(
    index: i32,
    generation: u32,
    d: Id,
    off: u64,
    pair: Pair,
    q: Id,
) {
    unsafe {
        let j = &feo_m4_jobs;
        pthread_mutex_lock(j.mu);
        let p = &mut *j.slots.add(index as usize);
        if p.generation == generation {
            objc_storeStrong(&mut p.desc, d);
            p.off = off;
            p.pair = pair;
        }
        pthread_mutex_unlock(j.mu);
        feo_m4_push(q, index, generation, d, off, pair);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pso_pend_start(index: i32, generation: u32, d: Id, off: u64, q: Id) {
    unsafe {
        pso_pend_start_sb(index, generation, d, off, Pair::both(off), q);
    }
}

// The block in the host holds d strongly through this call. Index -1 is a
// cache-only pulling base with no table entry and no submit-thread waiter.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_worker(index: i32, generation: u32, d: Id, off: u64, pair: Pair) {
    unsafe {
        let mut error = null_mut();
        if index < 0 {
            pso_build_ex_sb(d, off, pair, &mut error, 1, null_mut());
            return;
        }
        let j = &feo_m4_jobs;
        pthread_mutex_lock(j.mu);
        let p = &mut *j.slots.add(index as usize);
        if p.used == 0 || p.generation != generation {
            pthread_mutex_unlock(j.mu);
            return;
        }
        if (*j.teardown).load(SeqCst) != 0 {
            objc_storeStrong(&mut p.state, null_mut());
            objc_storeStrong(&mut p.desc, null_mut());
            p.done = 1;
            add(j.finished, 1);
            pthread_cond_broadcast(j.cv);
            pthread_mutex_unlock(j.mu);
            return;
        }
        if p.running != 0 {
            pthread_mutex_unlock(j.mu);
            return;
        }
        p.running = 1;
        objc_storeStrong(&mut p.desc, null_mut());
        pthread_mutex_unlock(j.mu);
        let mut archived = 0;
        let state = pso_build_ex_sb(d, off, pair, &mut error, 1, &mut archived);
        pthread_mutex_lock(j.mu);
        let p = &mut *j.slots.add(index as usize);
        if p.generation == generation {
            objc_storeStrong(&mut p.state, state);
            p.archived = archived;
            p.done = 1;
        }
        add(j.finished, 1);
        pthread_cond_broadcast(j.cv);
        pthread_mutex_unlock(j.mu);
    }
}

unsafe fn admit(k: &Key, d: Id, spec: i32, budget: Id, fs: Id) -> i32 {
    unsafe {
        let j = &feo_m4_jobs;
        let mut generation = 0;
        pthread_mutex_lock(j.mu);
        let count = if spec == 1 {
            feo_m4_budget(budget)
        } else {
            null_mut()
        };
        let i = if count.is_null() || *count < 2 {
            pso_pend_slot(k, spec, &mut generation)
        } else {
            -1
        };
        if i >= 0 && !count.is_null() {
            *count += 1;
        }
        pthread_mutex_unlock(j.mu);
        if i < 0 {
            return 0;
        }
        let off = pso_off(k, fs, 0);
        let pair = sb_pair_of(k, k.vs, fs);
        let queue = if spec == 0 {
            pp_bg_queue()
        } else {
            dispatch_get_global_queue(0x19, 0)
        };
        pso_pend_start_sb(i, generation, d, off, pair, queue);
        1
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pso_pend_kick_d(k: &Key, d: Id, spec: i32, budget: Id) -> i32 {
    unsafe { admit(k, d, spec, budget, k.fs) }
}
impl Key {
    fn bytes(&self) -> *const u8 {
        ptr::from_ref(self).cast()
    }
    unsafe fn cached(&self) -> bool {
        unsafe {
            let cache = &feo_m4_jobs.pipelines;
            !pso_gen_peek(cache.hot, cache.warm, self.bytes()).is_null()
        }
    }
    unsafe fn kick(&self, vs: Id, fs: Id, spec: i32, budget: Id) -> i32 {
        unsafe {
            if self.cached() {
                return 0;
            }
            feo_m4_trace(self, vs, fs, -1);
            pso_pend_kick_d(
                self,
                (feo_m4_jobs.desc)(self, vs, fs, null_mut(), 0),
                spec,
                budget,
            )
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pso_pend_kick(k: &Key, vs: Id, fs: Id, budget: Id) -> i32 {
    unsafe { k.kick(vs, fs, 1, budget) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pso_pend_kick_next(k: &Key, vs: Id, fs: Id) -> i32 {
    unsafe { k.kick(vs, fs, 2, null_mut()) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn demand_record(k: &Key, vs: Id, fs: Id) {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if !ENABLED.get_or_init(|| !env_is(c"DM_PSO_DEMAND_RECORD", c"0")) {
        return;
    }
    unsafe {
        let map = feo_m4_jobs.demand;
        if !nvn_hm_get(map, k.bytes()).is_null() || (*map).n >= 65536 {
            return;
        }
        nvn_hm_put(map, k.bytes(), ptr::without_provenance_mut(1));
        feo_m4_record(k, vs, fs, 0);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pso_pend_demand_d(k: &Key, d: Id, fs: Id) -> i32 {
    if d.is_null() {
        return 0;
    }
    unsafe { admit(k, d, 0, null_mut(), fs) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pso_pend_demand(k: &Key, vs: Id, fs: Id) -> i32 {
    unsafe {
        if k.cached() {
            return 0;
        }
        pso_pend_demand_d(k, (feo_m4_jobs.desc)(k, vs, fs, null_mut(), 0), fs)
    }
}

// Transfer a table's strong reference into the current autorelease pool.
// Taking a queued compile also removes the descriptor, so its worker
// cannot run it a second time after a later admission reuses the slot.
unsafe fn remove_state(p: &mut Pending, archived: *mut i32) -> Id {
    unsafe {
        let state = if p.done != 0 {
            objc_retain(p.state)
        } else {
            null_mut()
        };
        if !archived.is_null() && p.done != 0 {
            *archived = p.archived;
        }
        objc_storeStrong(&mut p.state, null_mut());
        p.used = 0;
        p.archived = 0;
        objc_autorelease(state)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pso_pend_take_a(k: &Key, archived: *mut i32) -> Id {
    unsafe {
        if !archived.is_null() {
            *archived = 0;
        }
        let j = &feo_m4_jobs;
        pthread_mutex_lock(j.mu);
        let i = pso_pend_find(k);
        if i < 0 {
            pthread_mutex_unlock(j.mu);
            return null_mut();
        }
        let p = j.slots.add(i as usize);
        if (*p).done == 0 && (*p).running == 0 && !(*p).desc.is_null() {
            let d = Owned(objc_retain((*p).desc));
            let (off, pair) = ((*p).off, (*p).pair);
            objc_storeStrong(&raw mut (*p).desc, null_mut());
            (*p).used = 0;
            *j.stolen = (*j.stolen).wrapping_add(1);
            pthread_mutex_unlock(j.mu);
            let mut error = null_mut();
            return pso_build_ex_sb(d.0, off, pair, &mut error, 1, archived);
        }
        (*p).taking = 1;
        // No Rust reference to the slot survives this condition wait.
        while (*p).done == 0 && (*j.teardown).load(SeqCst) == 0 {
            (j.wait)(j.cv, j.mu);
        }
        let result = remove_state(&mut *p, archived);
        (*p).taking = 0;
        pthread_mutex_unlock(j.mu);
        result
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pso_pend_take(k: &Key) -> Id {
    unsafe { pso_pend_take_a(k, null_mut()) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pso_pend_try_a(k: &Key, out: *mut Id, archived: *mut i32) -> i32 {
    unsafe {
        if !archived.is_null() {
            *archived = 0;
        }
        let j = &feo_m4_jobs;
        pthread_mutex_lock(j.mu);
        let i = pso_pend_find(k);
        *out = null_mut();
        let state = if i < 0 {
            0
        } else {
            let p = &mut *j.slots.add(i as usize);
            if p.done == 0 {
                1
            } else {
                *out = remove_state(p, archived);
                objc_storeStrong(&mut p.desc, null_mut());
                2
            }
        };
        pthread_mutex_unlock(j.mu);
        state
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pso_pend_try(k: &Key, out: *mut Id) -> i32 {
    unsafe { pso_pend_try_a(k, out, null_mut()) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn hybrid_on() -> i32 {
    static ENABLED: OnceLock<i32> = OnceLock::new();
    *ENABLED.get_or_init(||unsafe{
        let disabled=env_is(c"DM_PSO_HYBRID",c"0");
        let enabled=(feo_m4_compiler.compiler)()!=0 && !disabled;
        if !enabled{dm_log(c"[dm] [nvn-mtl] hybrid pipelines off: a draw whose pipeline is not built yet waits for it".as_ptr());}
        enabled.into()
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pso_desc_pull(k: &Key, vs: Id, fs: Id) -> Id {
    if k.bias != 0 {
        return null_mut();
    }
    unsafe {
        let function = (feo_m4_jobs.pull_fn)(vs);
        if function.is_null() {
            return null_mut();
        }
        let d = (feo_m4_jobs.desc)(k, vs, fs, null_mut(), 0);
        send!(d,c"setVertexFunction:",Id=>function;());
        let vertex = send!(objc_getClass(c"MTLVertexDescriptor".as_ptr()),c"vertexDescriptor";Id);
        send!(d,c"setVertexDescriptor:",Id=>vertex;());
        if send!(d,c"label";Id).is_null() {
            send!(d,c"setLabel:",Id=>string(PULL);());
        }
        d
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hy_base_kick_sb(d: Id, off: u64, pair: Pair) {
    unsafe {
        let j = &feo_m4_jobs;
        let mut key = BaseKey::default();
        fill_base(d, off, pair, pso_whole_direct(d) != 0, &mut key);
        let bytes = send!(objc_getClass(c"NSData".as_ptr()),c"dataWithBytes:length:",*const BaseKey=>&key,usize=>size_of::<BaseKey>();Id);
        os_unfair_lock_lock(j.hy_lock);
        if (*j.kick_set).is_null() {
            objc_storeStrong(
                j.kick_set,
                send!(objc_getClass(c"NSMutableSet".as_ptr()),c"set";Id),
            );
        }
        let fresh = !send!(*j.kick_set,c"containsObject:",Id=>bytes;bool);
        if fresh {
            send!(*j.kick_set,c"addObject:",Id=>bytes;());
        }
        os_unfair_lock_unlock(j.hy_lock);
        if fresh {
            add(j.queued, 1);
            feo_m4_push(pp_bg_queue(), -1, 0, d, off, pair);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hybrid_get(k: &Key, vs: Id, fs: Id) -> Id {
    unsafe {
        let j = &feo_m4_jobs;
        let cached = j.hybrid.get(k.bytes(), null_mut());
        if !cached.is_null() {
            return cached;
        }
        if feo_m4_read_shader(vs).pull == 0 {
            return null_mut();
        }
        let d = pso_desc_pull(k, vs, fs);
        if d.is_null() {
            return null_mut();
        }
        // Pair archives use dynamic blend and rounding so a single pulling
        // descriptor serves all color states of a shader pair.
        let off = pair_flags(k);
        let pair = sb_pair_of(k, vs, fs);
        let mut archived = 0;
        let mut error = null_mut();
        let ps = pso_build_ex_sb(d, off, pair, &mut error, 0, &mut archived);
        if ps.is_null() {
            hy_base_kick_sb(d, off, pair);
            add(j.none, 1);
        } else {
            add(j.made, 1);
            j.hybrid.store(k.bytes(), ps, archived);
        }
        ps
    }
}

unsafe fn name(sh: Id) -> *const c_char {
    if sh.is_null() {
        c"-".as_ptr()
    } else {
        unsafe { feo_m4_read_shader(sh).name }
    }
}
unsafe fn remember(map: *mut Map, k: &Key, obj: Id) {
    unsafe {
        drop(Owned(nvn_hm_put(map, k.bytes(), objc_retain(obj))));
    }
}
unsafe fn fail_key(map: *mut Map, k: &Key) {
    unsafe {
        remember(map, k, send!(objc_getClass(c"NSNull".as_ptr()),c"null";Id));
    }
}
fn now() -> u64 {
    unsafe { (feo_m4_compiler.now)() }
}
unsafe fn accumulate(dst: *mut u64, n: u64) {
    unsafe {
        *dst = (*dst).wrapping_add(n);
    }
}
impl Jobs {
    unsafe fn elapsed(&self, start: u64) {
        unsafe {
            accumulate(self.bp_n, 1);
            accumulate(self.bp_ns, now().wrapping_sub(start));
        }
    }
    unsafe fn scan(&self, fresh: bool) {
        unsafe {
            if pso_predict_due(fresh.into()) != 0 {
                let start = now();
                (self.predict)();
                accumulate(self.bp_ns, now().wrapping_sub(start));
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pull_pso(k: &Key, vs: Id, fs: Id) -> Id {
    unsafe {
        let j = &feo_m4_jobs;
        let cached = j.hybrid.get(k.bytes(), null_mut());
        if !cached.is_null() {
            return cached;
        }
        if !nvn_hm_get(j.pull_failed, k.bytes()).is_null() {
            return null_mut();
        }
        if hybrid_on() != 0 && k.cached() {
            return hybrid_get(k, vs, fs);
        }
        let d = pso_desc_pull(k, vs, fs);
        let mut error = null_mut();
        let start = now();
        let mut archived = 0;
        let ps = if d.is_null() {
            null_mut()
        } else {
            pso_build_ex_sb(
                d,
                pso_off(k, fs, 0),
                sb_pair_of(k, vs, fs),
                &mut error,
                1,
                &mut archived,
            )
        };
        j.elapsed(start);
        if ps.is_null() {
            if !d.is_null() {
                dm_log(c"[dm] [nvn-mtl] [RED] pulling pipeline for vertex %s fragment %s: %s (its draws convert their vertex attributes on the CPU)".as_ptr(),
                    name(vs),name(fs),error_text(error));
            }
            fail_key(j.pull_failed, k);
        } else {
            j.hybrid.store(k.bytes(), ps, archived);
            add(j.made, 1);
            feo_m4_record(k, vs, fs, 0);
        }
        ps
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sm_amp_get(k: &Key, vs: Id, fs: Id) -> Id {
    unsafe {
        let j = &feo_m4_jobs;
        let cached = nvn_hm_get(j.pipelines.hot, k.bytes());
        if !cached.is_null() {
            return cached;
        }
        os_unfair_lock_lock(j.amp_lock);
        let n = *j.amp_n;
        let bytes = |key: *const Key| key.cast::<[u8; size_of::<Key>()]>();
        for i in 0..n {
            let entry = &*j.amp.add(i as usize);
            if *bytes(&entry.key) == *bytes(k) {
                let ps = if entry.done != 0 {
                    entry.state
                } else {
                    null_mut()
                };
                os_unfair_lock_unlock(j.amp_lock);
                if ps.is_null() {
                    return null_mut();
                }
                remember(j.pipelines.hot, k, ps);
                return nvn_hm_get(j.pipelines.hot, k.bytes());
            }
        }
        if n >= 128 {
            os_unfair_lock_unlock(j.amp_lock);
            return null_mut();
        }
        let entry = &mut *j.amp.add(n as usize);
        entry.key = *k;
        objc_storeStrong(&mut entry.state, null_mut());
        entry.done = 0;
        *j.amp_n += 1;
        os_unfair_lock_unlock(j.amp_lock);
        let d = (j.desc)(k, vs, fs, null_mut(), 0);
        feo_m4_amplify(
            n,
            i32::from(k.function == j.face),
            d,
            pso_off(k, fs, 0),
            sb_pair_of(k, vs, fs),
            vs,
            fs,
        );
        null_mut()
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_amp_worker(
    i: i32,
    face: i32,
    d: Id,
    off: u64,
    pair: Pair,
    vs: Id,
    fs: Id,
) {
    unsafe {
        let j = &feo_m4_jobs;
        let mut error = null_mut();
        let ps = pso_build_ex_sb(d, off, pair, &mut error, 1, null_mut());
        if ps.is_null() {
            let (kind, why) = if face != 0 {
                (c"face-split draw", c"those draws keep a target per layer")
            } else {
                (c"slice-merged pass", c"those passes stay apart")
            };
            dm_log(c"[dm] [nvn-mtl] [RED] %s: no amplified pipeline for vertex %s fragment %s: %s (%s)".as_ptr(),
                kind.as_ptr(),name(vs),name(fs),error_text(error),why.as_ptr());
        }
        os_unfair_lock_lock(j.amp_lock);
        let entry = &mut *j.amp.add(i as usize);
        objc_storeStrong(&mut entry.state, ps);
        entry.done = 1;
        os_unfair_lock_unlock(j.amp_lock);
    }
}

unsafe fn write_c(dst: *mut c_char, n: usize, bytes: &[u8]) {
    if n == 0 {
        return;
    }
    let len = bytes.len().min(n - 1);
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), dst.cast(), len);
        *dst.add(len) = 0;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_hint(
    fs: Id,
    colors: &[u32; 8],
    b: *mut c_char,
    n: usize,
) -> *const c_char {
    use core::fmt::Write;
    let s = unsafe { feo_m4_read_shader(fs) };
    if fs.is_null() || s.typed != 0 {
        return c"".as_ptr();
    }
    let key = unsafe { CStr::from_ptr(s.name) }.to_bytes();
    if key.len() < 16 {
        return c"".as_ptr();
    }
    let mut result = format!(
        "; if its outputs are integers, add to shader_facts_manual.tsv: {}\t{{\"fout\":{{",
        String::from_utf8_lossy(&key[..16])
    );
    let mut any = false;
    for (i, color) in colors.iter().enumerate() {
        if result.len() >= n || s.outputs & (1 << i) == 0 {
            continue;
        }
        let kind = match crate::pipeline::pso_color_int_kind(*color) {
            1 => "uint",
            2 => "sint",
            _ => continue,
        };
        let separator = if any { "," } else { "" };
        let _ = write!(result, "{separator}\"{i}\":\"{kind}\"");
        any = true;
    }
    if any {
        result.push_str("}}");
    }
    unsafe {
        write_c(b, n, result.as_bytes());
    }
    if any { b } else { c"".as_ptr() }
}

#[repr(C)]
struct Draw {
    vs: Id,
    fs: Id,
    fragment: Id,
    colors: *const [u32; 8],
    map: *const [u8; 8],
    depth: u32,
    stencil: u32,
    samples: u32,
    discard: i32,
    amplify: i32,
}

const WHY: [&CStr; 5] = [
    c"hybrid off",
    c"merged pass or readable tile",
    c"diagnostic fragment",
    c"no pulling entry",
    c"pulling base not made yet",
];

unsafe fn log_wait(k: &Key, why: usize, elapsed: u64) {
    static LEFT: OnceLock<AtomicI32> = OnceLock::new();
    let left = LEFT.get_or_init(|| {
        AtomicI32::new(if env_is(c"DM_PSO_WAITLOG", c"1") {
            40
        } else {
            0
        })
    });
    if elapsed > 20_000_000 && left.load(Relaxed) > 0 {
        left.fetch_sub(1, Relaxed);
        unsafe {
            dm_log(
                c"[dm] [nvn-mtl] pipeline wait %.1f ms (%s): vertex %s fragment %s, %u samples"
                    .as_ptr(),
                elapsed as f64 / 1e6,
                WHY[why].as_ptr(),
                name(k.vs),
                name(k.fs),
                k.samples,
            );
        }
    }
}

impl Draw {
    unsafe fn discard(&self, k: &mut Key) -> Id {
        unsafe {
            let j = &feo_m4_jobs;
            k.function = j.discard;
            let cached = nvn_hm_get(j.pipelines.hot, k.bytes());
            if !cached.is_null() {
                return cached;
            }
            if !nvn_hm_get(j.failed, k.bytes()).is_null() {
                return null_mut();
            }
            let mut error = null_mut();
            let d = (j.desc)(k, k.vs, null_mut(), null_mut(), 0);
            let ps = pso_build_ex_sb(
                d,
                pso_off(k, null_mut(), 0),
                sb_pair_of(k, k.vs, null_mut()),
                &mut error,
                1,
                null_mut(),
            );
            if !ps.is_null() {
                remember(j.pipelines.hot, k, ps);
            } else {
                dm_log(
                    c"[dm] [nvn-mtl] [RED] rasterizer-discard pipeline (vertex %s): %s".as_ptr(),
                    name(k.vs),
                    error_text(error),
                );
                fail_key(j.failed, k);
            }
            ps
        }
    }

    unsafe fn miss(&self, k: &Key, merged: bool) -> Id {
        unsafe {
            let j = &feo_m4_jobs;
            let (vs, fs) = (k.vs, k.fs);
            let (mut ps, mut took, mut fast, mut archived) = (null_mut(), false, false, 0);
            let mut e = null_mut();
            let start = now();
            let pred0 = (*j.pred_ns).load(SeqCst);
            *j.pull = 0;
            let mut why = usize::from(merged);
            if !merged && hybrid_on() != 0 {
                let v = feo_m4_read_shader(vs);
                why = if v.pull == 0 || v.layer != 0 || k.bias != 0 {
                    3
                } else {
                    4
                };
                let state = pso_pend_try_a(k, &mut ps, &mut archived);
                if state == 2 {
                    took = true;
                } else {
                    if state == 0 {
                        let d = (j.desc)(k, vs, fs, null_mut(), 0);
                        ps = pso_build_ex_sb(
                            d,
                            pso_off(k, fs, 0),
                            sb_pair_of(k, vs, fs),
                            &mut e,
                            0,
                            &mut archived,
                        );
                        fast = !ps.is_null();
                    }
                    if ps.is_null() {
                        let h = hybrid_get(k, vs, fs);
                        if !h.is_null() {
                            if state == 0 {
                                pso_pend_demand(k, vs, fs);
                            }
                            demand_record(k, vs, fs);
                            *j.pull = 1;
                            add(j.hy_ns, now().wrapping_sub(start));
                            j.scan(state == 0);
                            return h;
                        }
                    }
                }
            }
            if ps.is_null() && !took && !merged {
                ps = pso_pend_take_a(k, &mut archived);
            }
            if !ps.is_null() && !fast {
                accumulate(j.taken, 1);
            }
            if ps.is_null() {
                let d = (j.desc)(k, vs, fs, self.fragment, merged.into());
                ps = pso_build_ex_sb(
                    d,
                    pso_off(k, fs, merged.into()),
                    sb_pair_of(k, vs, fs),
                    &mut e,
                    1,
                    &mut archived,
                );
            }
            if !took && !fast {
                let w = now()
                    .wrapping_sub(start)
                    .wrapping_sub((*j.pred_ns).load(SeqCst).wrapping_sub(pred0));
                accumulate(j.wait_n.add(why), 1);
                accumulate(j.wait_ns.add(why), w);
                log_wait(k, why, w);
            }
            j.elapsed(start);
            if ps.is_null() {
                let mut hint = [0; 200];
                dm_log(c"[dm] [nvn-mtl] [RED] failed to create render pipeline (vertex %s fragment %s): %s%s".as_ptr(),
                    name(vs),name(fs),error_text(e),feo_m4_hint(fs,&*self.colors,hint.as_mut_ptr(),hint.len()));
                fail_key(j.failed, k);
                return null_mut();
            }
            feo_m4_record(k, vs, fs, merged.into());
            j.pipelines
                .store(k.bytes(), ps, i32::from(archived != 0 && !merged));
            // Submit and record the real demand before starting lookahead.
            static PREDICT: OnceLock<bool> = OnceLock::new();
            if *PREDICT.get_or_init(|| {
                let on = !env_is(c"DM_NVN_PREDICT", c"0");
                if !on {
                    dm_log(
                        c"[dm] [nvn-mtl] DM_NVN_PREDICT=0: no parallel precompile prediction"
                            .as_ptr(),
                    );
                }
                on
            }) {
                j.scan(true);
            }
            ps
        }
    }
}

// The pipeline tables pin every returned pointer. The fast hit intentionally
// incurs no retain/autorelease pair on the submit thread.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_draw(draw: &Draw, override_mark: i32, bias: u32) -> Id {
    unsafe {
        let j = &feo_m4_jobs;
        let merged = !draw.map.is_null();
        let mut k = Key::default();
        pso_key_fill(
            &mut k,
            draw.vs,
            draw.fs,
            &*draw.colors,
            draw.depth,
            draw.stencil,
            draw.samples,
            merged.into(),
        );
        pso_key_vbuf_bias(&mut k, bias);
        let (vs, fs) = (k.vs, k.fs);
        if override_mark >= 0 {
            k.mark_off = u8::from(
                (feo_m4_read_shader(vs).pool != 0 || feo_m4_read_shader(fs).pool != 0)
                    && override_mark != 0,
            );
        }
        if draw.discard != 0 {
            return draw.discard(&mut k);
        }
        if merged {
            k.logical = *draw.map;
            k.function = draw.fragment;
        }
        if draw.amplify != 0 {
            if merged || !k.function.is_null() {
                return null_mut();
            }
            k.function = j.amplified;
            return sm_amp_get(&k, vs, fs);
        }
        static ALL: OnceLock<bool> = OnceLock::new();
        let all=*ALL.get_or_init(||{
            let on=env_is(c"DM_PSO_PULL_ALL",c"1");
            if on{dm_log(c"[dm] [nvn-mtl] DM_PSO_PULL_ALL=1: every draw with a pulling pipeline draws with it (diagnostic)".as_ptr());}
            on
        });
        if !merged {
            let h = if (j.convert)(vs, &k) != 0 {
                pull_pso(&k, vs, fs)
            } else if all && hybrid_on() != 0 {
                hybrid_get(&k, vs, fs)
            } else {
                null_mut()
            };
            if !h.is_null() {
                *j.pull = 1;
                return h;
            }
        }
        let cached = j.pipelines.get(k.bytes(), null_mut());
        feo_m4_trace(&k, vs, fs, i32::from(!cached.is_null()));
        if !cached.is_null() {
            return cached;
        }
        if !nvn_hm_get(j.failed, k.bytes()).is_null() {
            return null_mut();
        }
        draw.miss(&k, merged)
    }
}

// 'kicked', 'done' and 'stolen' arrive in one mutex-protected snapshot.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_report(
    out: *mut c_char,
    n: usize,
    values: &[u64; 28],
    previous: &mut [u64; 28],
    extra: &[u64; 18],
    last: &mut [u64; 15],
) {
    use core::fmt::Write;
    let d: [u64; 28] = core::array::from_fn(|i| values[i].wrapping_sub(previous[i]));
    let delta: [u64; 15] = core::array::from_fn(|i| extra[i].wrapping_sub(last[i]));
    let ms = |ns: u64| ns as f64 / 1e6;
    let mut path = String::new();
    if d[22] | d[24] | d[26] != 0 {
        let _ = write!(
            path,
            "; archive hits by path: lookupArchives {} / {:.1} ms, direct unopened {} / {:.1} ms, direct {} / {:.1} ms",
            d[22],
            ms(d[23]),
            d[24],
            ms(d[25]),
            d[26],
            ms(d[27])
        );
        path.truncate(159);
    }
    let flight = values[14].wrapping_sub(values[15]).wrapping_sub(values[16]);
    let mut result = format!(
        concat!(
            "on the submit thread pipelines {:.1} ms, shader libraries {:.1} ms, predictions {} / {:.1} ms (builds admitted {}); ",
            "all threads: archive lookups found {} / {:.1} ms, found none {} / {:.1} ms{}, ",
            "specializations {} / {:.1} ms, bases compiled {} / {:.1} ms; ",
            "draws with a hybrid pipeline {} ({} pulling pipelines made, {} misses with no pulling base ready); ",
            "background builds kicked {}, done {}, made by the draw {}, in flight {}; ",
            "base lookups handed to the background {} (found {}, {:.1} ms); draws that waited:"
        ),
        ms(d[0]),
        ms(d[1]),
        d[10],
        ms(d[11]),
        d[18],
        d[2],
        ms(d[3]),
        d[4],
        ms(d[5]),
        path,
        d[6],
        ms(d[7]),
        d[8],
        ms(d[9]),
        d[12],
        d[13],
        d[17],
        d[14],
        d[15],
        d[16],
        flight,
        d[19],
        d[20],
        ms(d[21])
    );
    for i in 0..5 {
        if extra[i] > last[i] {
            let _ = write!(
                result,
                " {} {} / {:.1} ms,",
                WHY[i].to_string_lossy(),
                delta[i],
                ms(delta[i + 5])
            );
        }
    }
    if (10..13).any(|i| extra[i] > last[i]) {
        let _ = write!(
            result,
            "; compute pipelines from the archive bundled with the app {}, from this device's archive {}, built {} ({:.1} ms looking up, {:.1} ms building)",
            delta[10],
            delta[11],
            delta[12],
            ms(delta[13]),
            ms(delta[14])
        );
    }
    if extra[15] | extra[16] != 0 {
        let _ = write!(
            result,
            "; bias-clamp draws {} (skipped active-FS {}, vs libs {})",
            extra[15], extra[16], extra[17]
        );
    }
    unsafe {
        write_c(out, n, result.as_bytes());
    }
    *previous = *values;
    last.copy_from_slice(&extra[..15]);
}
