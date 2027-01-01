// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Replay-thread copy, DrawTexture and temporal-scaler pipelines. Each family
//! keeps its original ARC-owned globals, also used by renderer teardown.
use core::{
    ffi::{c_char, c_void},
    ptr::null_mut,
    sync::atomic::{AtomicPtr, Ordering::Relaxed},
};

type Id = *mut c_void;
type Slot = *mut Id;
#[link(name = "objc")]
unsafe extern "C" {
    fn sel_registerName(name: *const c_char) -> Id;
    fn objc_msgSend();
    fn objc_getClass(name: *const c_char) -> Id;
    fn objc_storeStrong(slot: Slot, value: Id);
    fn objc_retain(value: Id) -> Id;
    fn objc_release(value: Id);
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
}

// Each call site fixes the arm64 signature and caches its immutable selector.
macro_rules! send {
    ($obj:expr,$name:literal $(,$ty:ty=>$arg:expr)* ; $result:ty) => {{
        static SEL:AtomicPtr<c_void>=AtomicPtr::new(null_mut());
        let mut sel=SEL.load(Relaxed);
        if sel.is_null() {
            sel=sel_registerName($name.as_ptr());
            SEL.store(sel, Relaxed);
        }
        let f:unsafe extern "C-unwind" fn(Id,Id $(,$ty)*)->$result=
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f($obj,sel $(,$arg)*)
    }};
}
struct Owned(Id);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { objc_release(self.0) }
    }
}
unsafe fn new(class: &core::ffi::CStr) -> Owned {
    unsafe { Owned(send!(objc_getClass(class.as_ptr()),c"new";Id)) }
}
unsafe fn string(name: &core::ffi::CStr) -> Id {
    unsafe {
        send!(objc_getClass(c"NSString".as_ptr()),c"stringWithUTF8String:",*const c_char=>name.as_ptr();Id)
    }
}

const COPY: usize = 0;
const DRAW: usize = 1;
const ALPHA: usize = 2;

#[repr(C)]
struct Family {
    cache: Slot,
    functions: [Slot; 5],
    table: Slot,
    samplers: Slot,
    depth: [Slot; 2],
    failed: *mut i32,
}

#[repr(C)]
struct Pipelines {
    device: Slot,
    library: unsafe extern "C-unwind" fn(*const c_char, Slot) -> Id,
    compile: unsafe extern "C-unwind" fn(Id, Slot) -> Id,
    record: unsafe extern "C-unwind" fn(Id) -> Id,
    mask: unsafe extern "C" fn(usize, u32) -> usize,
    failure: unsafe extern "C-unwind" fn(i32, i32, usize, Id),
    sets: [Family; 3],
}

#[repr(C)]
#[derive(Default)]
struct Render {
    pipeline: Id,
    table: Id,
    sampler: Id,
    depth: Id,
}

unsafe extern "C" {
    #[link_name = "feo_more_pipelines"]
    static API: Pipelines;
}

unsafe fn sampler(device: Id, linear: usize) -> Owned {
    unsafe {
        let d = new(c"MTLSamplerDescriptor");
        send!(d.0,c"setMinFilter:",usize=>linear;());
        send!(d.0,c"setMagFilter:",usize=>linear;());
        send!(d.0,c"setSAddressMode:",usize=>0;());
        send!(d.0,c"setTAddressMode:",usize=>0;());
        send!(d.0,c"setSupportArgumentBuffers:",bool=>true;());
        Owned(send!(device,c"newSamplerStateWithDescriptor:",Id=>d.0;Id))
    }
}

impl Family {
    unsafe fn depth_states(&self, device: Id) {
        unsafe {
            let ds = new(c"MTLDepthStencilDescriptor");
            send!(ds.0,c"setDepthCompareFunction:",usize=>7;());
            send!(ds.0,c"setDepthWriteEnabled:",bool=>true;());
            let st = new(c"MTLStencilDescriptor");
            send!(st.0,c"setStencilCompareFunction:",usize=>7;());
            send!(st.0,c"setDepthStencilPassOperation:",usize=>2;());
            for (i, slot) in self.depth.iter().enumerate() {
                if i == 1 {
                    send!(ds.0,c"setBackFaceStencil:",Id=>st.0;());
                    send!(ds.0,c"setFrontFaceStencil:",Id=>st.0;());
                }
                let state = Owned(send!(device,c"newDepthStencilStateWithDescriptor:",Id=>ds.0;Id));
                objc_storeStrong(*slot, state.0);
            }
        }
    }
    unsafe fn prepare(&self, kind: usize) -> bool {
        unsafe {
            if !(*self.cache).is_null() {
                return true;
            }
            let mut error = null_mut();
            let dev = *API.device;
            let lib = (API.library)(
                if kind == DRAW { c"draw_tex" } else { c"copy" }.as_ptr(),
                &mut error,
            );
            let names: &[_] = match kind {
                DRAW => &[c"vs", c"fs"],
                ALPHA => &[c"vs", c"fsa"],
                _ => &[c"vs", c"fs", c"fsq", c"fsd", c"fsds"],
            };
            let mut ok = true;
            for (&slot, name) in self.functions.iter().zip(names) {
                let f = Owned(send!(lib,c"newFunctionWithName:",Id=>string(name);Id));
                objc_storeStrong(slot, f.0);
                ok &= !f.0.is_null();
            }
            if kind == COPY {
                self.depth_states(dev);
                ok &= self.depth.iter().all(|s| !(**s).is_null());
            }
            let ad = new(c"MTL4ArgumentTableDescriptor");
            send!(ad.0,c"setMaxTextureBindCount:",usize=>1+usize::from(kind==COPY);());
            send!(ad.0,c"setMaxSamplerStateBindCount:",usize=>1;());
            send!(ad.0,c"setMaxBufferBindCount:",usize=>1;());
            let table = Owned(
                send!(dev,c"newArgumentTableWithDescriptor:error:",Id=>ad.0,Slot=>&mut error;Id),
            );
            let bound = if kind == ALPHA {
                table.0
            } else {
                (API.record)(table.0)
            };
            objc_storeStrong(self.table, bound);
            ok &= !bound.is_null();
            if kind != DRAW {
                for i in 0..if kind == COPY { 2 } else { 1 } {
                    let s = sampler(dev, if kind == COPY { i } else { 1 });
                    objc_storeStrong(self.samplers.add(i), s.0);
                    ok &= !s.0.is_null();
                }
            }
            if !ok {
                *self.failed = 1;
                (API.failure)(kind as i32, 0, 0, error);
                return false;
            }
            objc_storeStrong(
                self.cache,
                send!(objc_getClass(c"NSMutableDictionary".as_ptr()),c"dictionary";Id),
            );
            true
        }
    }

    // Borrowed pipelines live in the family's strong dictionary until teardown.
    unsafe fn lookup(
        &self,
        kind: usize,
        key: usize,
        format: usize,
        fragment: usize,
        stencil: bool,
        mask: u32,
    ) -> Id {
        unsafe {
            let number =
                send!(objc_getClass(c"NSNumber".as_ptr()),c"numberWithUnsignedLong:",usize=>key;Id);
            let hit = send!(*self.cache,c"objectForKeyedSubscript:",Id=>number;Id);
            if !hit.is_null() {
                return hit;
            }
            let pd = new(c"MTLRenderPipelineDescriptor");
            send!(pd.0,c"setVertexFunction:",Id=>*self.functions[0];());
            send!(pd.0,c"setFragmentFunction:",Id=>*self.functions[fragment];());
            if fragment >= 3 {
                send!(pd.0,c"setDepthAttachmentPixelFormat:",usize=>format;());
                if stencil {
                    send!(pd.0,c"setStencilAttachmentPixelFormat:",usize=>format;());
                }
            } else {
                let colors = send!(pd.0,c"colorAttachments";Id);
                let color = send!(colors,c"objectAtIndexedSubscript:",usize=>0;Id);
                send!(color,c"setPixelFormat:",usize=>format;());
                if kind != COPY {
                    let write = if kind == ALPHA {
                        1
                    } else {
                        (API.mask)(format, mask)
                    };
                    send!(color,c"setWriteMask:",usize=>write;());
                }
            }
            let mut error = null_mut();
            let pso = (API.compile)(pd.0, &mut error);
            if pso.is_null() {
                (API.failure)(kind as i32, 1, format, error);
            } else {
                send!(*self.cache,c"setObject:forKeyedSubscript:",Id=>pso,Id=>number;());
            }
            pso
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_dispatch_copy_init() -> i32 {
    unsafe { API.sets[COPY].prepare(COPY) as i32 }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_dispatch_copy_pipeline(
    format: usize,
    depth: i32,
    stencil: i32,
    scopy: i32,
    square: i32,
    linear: i32,
) -> Render {
    unsafe {
        let set = &API.sets[COPY];
        let frag = if depth != 0 {
            3 + usize::from(scopy != 0)
        } else {
            1 + usize::from(square != 0)
        };
        let key = (format * 2 + scopy as usize) * 2 + square as usize;
        let pipeline = set.lookup(COPY, key, format, frag, stencil != 0, 0);
        if pipeline.is_null() {
            return Render::default();
        }
        Render {
            pipeline,
            table: *set.table,
            sampler: *set.samplers.add(usize::from(linear != 0)),
            depth: if depth != 0 {
                *set.depth[usize::from(scopy != 0)]
            } else {
                null_mut()
            },
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_more_draw_texture_init() -> i32 {
    unsafe { API.sets[DRAW].prepare(DRAW) as i32 }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn dlss_alpha_pso(format: usize) -> Id {
    unsafe {
        let set = &API.sets[ALPHA];
        if *set.failed != 0 || !set.prepare(ALPHA) {
            return null_mut();
        }
        set.lookup(ALPHA, format, format, 1, false, 0)
    }
}

#[repr(C)]
struct Order {
    lock: *mut u32,
    words: Slot,
    present: *const Id,
    replay: Slot,
    feedback: Slot,
    relaxed: *mut i32,
    resident: unsafe extern "C-unwind" fn(Id),
    commit: unsafe extern "C-unwind" fn(),
    close: unsafe extern "C-unwind" fn(),
    visibility: unsafe extern "C-unwind" fn() -> usize,
    written: unsafe extern "C-unwind" fn(Id),
    invalidate: unsafe extern "C-unwind" fn(Id),
}

unsafe extern "C" {
    #[link_name = "feo_more_order"]
    static ORDER: Order;
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Triple(usize, usize, usize);

// The global word buffer is also retired under this lock. Keep a local strong
// reference after unlocking so teardown cannot free it while the copy encodes.
unsafe fn words() -> Owned {
    unsafe {
        os_unfair_lock_lock(ORDER.lock);
        if (*ORDER.words).is_null() {
            let buf =
                Owned(send!(*API.device,c"newBufferWithLength:options:",usize=>32,usize=>32;Id));
            objc_storeStrong(ORDER.words, buf.0);
            send!(buf.0,c"setLabel:",Id=>string(c"MetalFX order words");());
            (ORDER.resident)(buf.0);
            (ORDER.commit)();
        }
        let buf = Owned(objc_retain(*ORDER.words));
        os_unfair_lock_unlock(ORDER.lock);
        buf
    }
}

// MetalFX starts its own encoders. Both queue barriers must enclose real
// work, even when no crop is needed. Present commands use the second half
// of the scratch buffer so independent queues never write the same word.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn mfx_order(cb: Id, src: Id, origin: Triple, size: Triple, dst: Id) {
    unsafe {
        let buffer = words();
        let present = (0..3).any(|i| *ORDER.present.add(i) == cb);
        if cb == *ORDER.replay && !(*ORDER.feedback).is_null() {
            (ORDER.close)();
        }
        let enc = send!(cb,c"computeCommandEncoder";Id);
        let all = i64::MAX as usize;
        let blit = 1usize << 28;
        send!(enc,c"barrierAfterQueueStages:beforeStages:visibilityOptions:",usize=>all,usize=>blit,usize=>(ORDER.visibility)();());
        if dst.is_null() {
            let at = 16 * usize::from(present);
            send!(enc,c"copyFromBuffer:sourceOffset:toBuffer:destinationOffset:size:",Id=>buffer.0,usize=>at,Id=>buffer.0,usize=>at+8,usize=>4;());
        } else {
            (ORDER.written)(dst);
            (ORDER.invalidate)(dst);
            send!(enc,c"copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toTexture:destinationSlice:destinationLevel:destinationOrigin:",
                Id=>src,usize=>0,usize=>0,Triple=>origin,Triple=>size,Id=>dst,usize=>0,usize=>0,Triple=>Triple::default();());
        }
        send!(enc,c"barrierAfterStages:beforeQueueStages:visibilityOptions:",usize=>blit,usize=>all,usize=>(ORDER.visibility)();());
        send!(enc,c"endEncoding";());
        if cb == *ORDER.replay {
            *ORDER.relaxed = 0;
        }
    }
}

#[repr(C)]
struct Texture {
    payload: core::mem::MaybeUninit<[u64; 15]>,
    serial: u64,
}

#[repr(C)]
struct Targets {
    count: i32,
    slots: [*const Texture; 8],
}

#[repr(C)]
struct Layer {
    command: *const c_void,
    source: Id,
    target: Id,
    texture: *const Texture,
    render: Render,
    clip: *const c_void,
    level: u32,
    slice: u32,
    mask: u32,
    channels: u32,
}

type Region = [i32; 6];
#[repr(C)]
struct Draw {
    get: unsafe extern "C-unwind" fn(*const Texture) -> Id,
    sub: unsafe extern "C-unwind" fn(*const Targets, i32, *mut u64, *mut u32, *mut u32),
    integer: unsafe extern "C-unwind" fn(usize) -> i32,
    block: unsafe extern "C-unwind" fn(usize) -> i32,
    error: unsafe extern "C-unwind" fn(i32, usize),
    sparse: unsafe extern "C-unwind" fn(*const Texture),
    wrote: unsafe extern "C-unwind" fn(Id),
    invalidate: unsafe extern "C-unwind" fn(u64),
    before: unsafe extern "C-unwind" fn(*const Texture, Id, *mut Texture) -> i32,
    channels: unsafe extern "C-unwind" fn(usize) -> u32,
    encode: unsafe extern "C-unwind" fn(*const Layer, *mut Region) -> i32,
    valid: unsafe extern "C-unwind" fn(Id),
    store: unsafe extern "C-unwind" fn(*const Texture, Id, u32, u32, u32, *const Region),
    after: unsafe extern "C-unwind" fn(*const Texture, *const Texture, u32, u32, *const Region),
    note: unsafe extern "C-unwind" fn(*const Texture, Id, i32, i32),
    trace: unsafe extern "C-unwind" fn(*const Layer, i32),
    done: unsafe extern "C-unwind" fn(),
}
unsafe extern "C" {
    #[link_name = "feo_more_targets"]
    static TARGETS: Draw;
}
const _: () = {
    assert!(size_of::<Family>() == 88 && size_of::<Pipelines>() == 312);
    assert!(size_of::<Order>() == 96 && size_of::<Triple>() == 24);
    assert!(size_of::<Layer>() == 88 && size_of::<Draw>() == 136 && size_of::<Texture>() == 128);
};

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_more_draw_texture(
    command: *const c_void,
    source: Id,
    sampler: Id,
    targets: *const Targets,
    clip: *const c_void,
    channels: u32,
) {
    unsafe {
        let family = &API.sets[DRAW];
        for k in 0..(*targets).count.clamp(0, 8) {
            let rt = (*targets).slots[k as usize];
            let mask = channels >> (4 * k) & 15;
            if rt.is_null() || mask == 0 {
                continue;
            }
            let dst = Owned(objc_retain((TARGETS.get)(rt)));
            let mut serial = 0;
            let (mut level, mut slice) = (0, 0);
            (TARGETS.sub)(targets, k, &mut serial, &mut level, &mut slice);
            let format = send!(dst.0,c"pixelFormat";usize);
            if dst.0.is_null()
                || (TARGETS.integer)(format) != 0
                || (TARGETS.block)(format) != 0
                || send!(dst.0,c"usage";usize) & 4 == 0
            {
                (TARGETS.error)(k, format);
                continue;
            }
            // Mark the write before preparing the pipeline: a compressed
            // alias may need a partial fill to preserve untouched texels.
            (TARGETS.sparse)(rt);
            (TARGETS.wrote)(dst.0);
            (TARGETS.invalidate)((*rt).serial);
            let mut pair = core::mem::MaybeUninit::uninit();
            let paired = (TARGETS.before)(rt, dst.0, pair.as_mut_ptr());
            let pipeline = family.lookup(DRAW, format * 16 + mask as usize, format, 1, false, mask);
            if pipeline.is_null() {
                continue;
            }
            let layer = Layer {
                command,
                source,
                target: dst.0,
                texture: rt,
                render: Render {
                    pipeline,
                    table: *family.table,
                    sampler,
                    depth: null_mut(),
                },
                clip,
                level,
                slice,
                mask,
                channels: (TARGETS.channels)(format),
            };
            let mut region = [0; 6];
            match (TARGETS.encode)(&layer, &mut region) {
                ..0 => return,
                0 => continue,
                _ => {}
            }
            (TARGETS.valid)(dst.0);
            (TARGETS.store)(rt, dst.0, level, slice, 1, &region);
            if paired != 0 {
                (TARGETS.after)(rt, pair.as_ptr(), level, slice, &region);
            }
            if level == 0 {
                (TARGETS.note)(rt, dst.0, 0, 0);
            }
            (TARGETS.trace)(&layer, k);
        }
        (TARGETS.done)();
    }
}
