// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Presentation and spatial upscaling for the Apple silicon host.
//!
//! There are two independent users of MetalFX. Presentation scales raw display
//! values before HDR routing. A game dispatch scales a scene before the game's
//! UI, with the input and output encodings identified by shader reflection.
//! The driver owns the ARC slots in both caches and resets them at teardown.
use std::{
    ffi::{CStr, c_char, c_void},
    ptr::null_mut,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
};

type Id = *mut c_void;
type Text = *const c_char;
type Crop = [usize; 4];
type Region = [i32; 6];
const NIL: Id = null_mut();
const RGBA8: usize = 70;
const SRGB8: usize = 71;
const RGBA16F: usize = 115;
const PRIVATE: usize = 2;
const READ: usize = 1;
const RENDER: usize = 4;
const VIEW: usize = 16;
const SRGB: i32 = 2;
const KEEP: i32 = 3;
const ROOT: i32 = 4;
const SAME: i32 = 5;
const COPY_EDGE: i32 = 1 << 29;
const COPY_SQUARE: i32 = 1 << 30;
const BILINEAR: i32 = 1;
const METALFX: i32 = 2;

#[repr(C)]
#[derive(Clone, Copy)]
struct Viewport {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    near: f64,
    far: f64,
}

#[repr(C)]
struct ClearColor(f64, f64, f64, f64);
#[repr(C)]
struct Triple(usize, usize, usize);
#[repr(C)]
struct Resource(u64);

#[repr(C)]
#[derive(Default)]
struct PresentFx {
    scaler: Id,
    input: Id,
    output: Id,
    made_at: u64,
    in_place: u64,
    direct: u64,
    made: i32,
    refused: [usize; 6],
}

#[repr(C)]
#[derive(Default)]
struct GameFx {
    scaler: Id,
    input: Id,
    output: Id,
    read: Id,
    key: [usize; 7],
    used: u64,
    refused: i32,
}

const _: () = {
    assert!(size_of::<PresentFx>() == 104 && std::mem::offset_of!(PresentFx, refused) == 56);
    assert!(size_of::<GameFx>() == 104 && std::mem::offset_of!(GameFx, key) == 32);
};

#[repr(C)]
struct Driver {
    device: *const Id,
    args: *const Id,
    compiler: *mut Id,
    pipeline_lock: Id,
    pipelines: *mut Id,
    sampler: *mut Id,
    mode: *mut i32,
    game_on: *mut i32,
    game_mode: *mut i32,
    made: *mut u64,
    present_n: *const u64,
    routes: *const Text,
    present: *mut PresentFx,
    cache: *mut [GameFx; 8],
    clock: *mut u64,
    drawn: *mut u64,
    kept: *mut u64,
    straight: *mut [u64; 2],
}

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_msgSend();
    fn sel_registerName(name: Text) -> Id;
    fn objc_getClass(name: Text) -> Id;
    fn objc_retain(obj: Id) -> Id;
    fn objc_release(obj: Id);
    fn objc_storeStrong(slot: *mut Id, obj: Id);
}

unsafe extern "C" {
    #[link_name = "feo_m8_fx"]
    static HOST: Driver;
    fn pthread_mutex_lock(lock: Id) -> i32;
    fn pthread_mutex_unlock(lock: Id) -> i32;
    fn dm_log(fmt: Text, ...);
    fn now_ns() -> u64;
    fn strnlen(s: Text, n: usize) -> usize;
    fn feo_present_shape(w: *mut f64, h: *mut f64);
    fn feo_present_crop(w: usize, h: usize, crop: *const i32, rect: *mut usize) -> i32;
    fn feo_present_viewport(w: f64, h: f64, dw: f64, dh: f64) -> Viewport;
    fn feo_present_raw_pf(pf: usize) -> usize;
    fn feo_hdr_route(src: usize, dst: usize, vi: i32) -> i32;
    fn feo_hdr_uniforms(uv: *mut f32, w: usize, h: usize, rect: *const Crop, flip: i32, route: i32);
    fn feo_fx_wanted(vp: Viewport, w: usize, h: usize) -> i32;
    fn feo_up_mfx_rect(words: *const [u32; 4], w: usize, h: usize, r: *mut Region) -> i32;
    fn feo_up_mfx_color(code: *const u8, len: usize) -> i32;
    fn feo_up_mfx_bindings(bindings: *const [u8; 28], n: i32, tex: *mut i32, img: *mut i32) -> i32;
    fn feo_pf_unorm_color(pf: usize) -> i32;
    fn pf_srgb_linear(pf: usize) -> usize;
}

unsafe extern "C-unwind" {
    fn feo_m8_library(error: *mut Id) -> Id;
    fn feo_m8_pipeline(pd: Id, error: *mut Id) -> Id;
    fn feo_m8_resident(out: Id, uvb: Id);
    fn feo_m8_cb_end(cb: Id);
    fn feo_m8_submit(
        cb: Id,
        al: Id,
        raw: Id,
        out: Id,
        uvb: Id,
        state: *const PresentFx,
        kind: i32,
        done: Id,
    );
    fn feo_m8_raw_error(format: usize);
    fn feo_fx_mode(cached: *mut i32) -> i32;
    fn feo_up_mfx_on(cached: *mut i32, mode: *mut i32) -> i32;
    fn feo_m8_code(program: *const c_void, stage: u32, code: *mut *const u8) -> u32;
    fn feo_m8_fx_drain();
    fn feo_m8_fx_add(texture: Id);
    fn feo_m8_fx_remove(texture: Id);
    fn feo_m8_fx_defer(object: Id, view: i32);
    fn feo_m8_fx_try(desc: Id) -> Id;
    fn feo_m8_order(cb: Id, src: Id, origin: Triple, size: Triple, dst: Id);
    fn feo_m8_visibility() -> usize;
    fn feo_m8_uv(address: u64);
    fn feo_m8_present_end(encoder: Id);
    fn feo_m8_block(pf: usize) -> i32;
    fn feo_m8_int_ds(pf: usize) -> i32;
    fn feo_m8_up_begin();
    fn feo_m8_up_dirty();
    fn feo_m8_up_copy(src: Id, dst: Id, from: *const Region, to: *const Region, flags: i32) -> i32;
    fn feo_m8_record(sc: Id, color: Id, result: Id, out: Id, w: usize, h: usize);
}

// Resolve each selector once. On arm64 the descriptor methods take NSUInteger,
// BOOL is one byte, and the viewport and clear colour have different ABIs.
macro_rules! msg {
    ($target:expr, $sel:literal $(, $t:ty => $v:expr)*; $ret:ty) => {{
        static SEL: OnceLock<usize> = OnceLock::new();
        let sel = *SEL.get_or_init(|| sel_registerName($sel.as_ptr()) as usize) as Id;
        let f: unsafe extern "C-unwind" fn(Id, Id $(, $t)*) -> $ret =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f($target, sel $(, $v)*)
    }};
}
macro_rules! class {
    ($name:literal) => {{
        static CLASS: OnceLock<usize> = OnceLock::new();
        *CLASS.get_or_init(|| objc_getClass($name.as_ptr()) as usize) as Id
    }};
}
macro_rules! mlog {
    ($message:literal $(, $arg:expr)* $(,)?) => {
        dm_log(concat!("[dm] [nvn-mtl] ", $message, "\0").as_ptr().cast() $(, $arg)*)
    };
}

struct Owned(Id);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { objc_release(self.0) };
    }
}

unsafe fn string(s: Text) -> Id {
    unsafe { msg!(class!(c"NSString"), c"stringWithUTF8String:", Text => s; Id) }
}

unsafe fn error_text(error: Id) -> Text {
    unsafe { msg!(msg!(error, c"localizedDescription"; Id), c"UTF8String"; Text) }
}

unsafe fn attachment0(desc: Id) -> Id {
    unsafe {
        let attachments = msg!(desc, c"colorAttachments"; Id);
        msg!(attachments, c"objectAtIndexedSubscript:", usize => 0; Id)
    }
}

struct PipelineLock;
impl Drop for PipelineLock {
    fn drop(&mut self) {
        unsafe { pthread_mutex_unlock(HOST.pipeline_lock) };
    }
}

// Both queue paths and screenshot workers share the same pipelines. Keep the
// dictionary as the owner so that nvn_teardown releases each PSO and sampler.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn present_pipeline(format: usize, route: i32) -> Id {
    unsafe {
        let key = msg!(class!(c"NSNumber"), c"numberWithUnsignedLongLong:", u64 => ((format as u64) << 8) | route as u64; Id);
        pthread_mutex_lock(HOST.pipeline_lock);
        let _guard = PipelineLock;
        let hit = msg!(*HOST.pipelines, c"objectForKey:", Id => key; Id);
        if !hit.is_null() {
            return hit;
        }
        let mut error = NIL;
        let lib = feo_m8_library(&mut error);
        if lib.is_null() {
            mlog!("FATAL present shader compile failed %s", error_text(error));
            std::process::abort();
        }
        let name = *HOST.routes.add(route as usize);
        let pd = Owned(msg!(class!(c"MTLRenderPipelineDescriptor"), c"new"; Id));
        let vertex = Owned(msg!(lib, c"newFunctionWithName:", Id => string(c"vs".as_ptr()); Id));
        let fragment = Owned(msg!(lib, c"newFunctionWithName:", Id => string(name); Id));
        msg!(pd.0, c"setVertexFunction:", Id => vertex.0; ());
        msg!(pd.0, c"setFragmentFunction:", Id => fragment.0; ());
        msg!(attachment0(pd.0), c"setPixelFormat:", usize => format; ());
        let pipeline = feo_m8_pipeline(pd.0, &mut error);
        if pipeline.is_null() {
            mlog!(
                "FATAL present pipeline %s for format %lu failed %s",
                name,
                format,
                error_text(error)
            );
            std::process::abort();
        }
        if (*HOST.pipelines).is_null() {
            let cache = msg!(class!(c"NSMutableDictionary"), c"dictionary"; Id);
            objc_storeStrong(HOST.pipelines, cache);
        }
        msg!(*HOST.pipelines, c"setObject:forKey:", Id => pipeline, Id => key; ());
        *HOST.made = (*HOST.made).wrapping_add(1);
        if (*HOST.sampler).is_null() {
            let sd = Owned(msg!(class!(c"MTLSamplerDescriptor"), c"new"; Id));
            msg!(sd.0, c"setMinFilter:", usize => 1; ());
            msg!(sd.0, c"setMagFilter:", usize => 1; ());
            msg!(sd.0, c"setSupportArgumentBuffers:", bool => true; ());
            let sampler =
                Owned(msg!(*HOST.device, c"newSamplerStateWithDescriptor:", Id => sd.0; Id));
            objc_storeStrong(HOST.sampler, sampler.0);
        }
        pipeline
    }
}

#[derive(Default)]
struct Views {
    slots: [Id; 4],
    next: usize,
}

// SAFETY: the cache owns its view references, each view retains its parent,
// and all replacement and lookup operations run under VIEWS.
unsafe impl Send for Views {}

// The display reads stored bytes. Decoding sRGB while sampling into a plain
// BGRA8 layer would darken the whole picture. Acquire a +1 under the lock so
// that eviction cannot race the caller taking ownership of the view.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn present_raw_src(src: Id) -> Id {
    static VIEWS: Mutex<Views> = Mutex::new(Views {
        slots: [NIL; 4],
        next: 0,
    });
    unsafe {
        let format = msg!(src, c"pixelFormat"; usize);
        let raw = feo_present_raw_pf(format);
        if raw == 0 {
            return objc_retain(src);
        }
        let mut cache = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
        for &view in &cache.slots {
            if !view.is_null() && msg!(view, c"parentTexture"; Id) == src {
                return objc_retain(view);
            }
        }
        let view = msg!(src, c"newTextureViewWithPixelFormat:", usize => raw; Id);
        if view.is_null() {
            drop(cache);
            feo_m8_raw_error(format);
            return objc_retain(src);
        }
        let slot = cache.next;
        let old = cache.slots[slot];
        if !old.is_null() {
            feo_m8_fx_defer(old, 1);
            objc_release(old);
        }
        cache.slots[slot] = view;
        cache.next = (slot + 1) % 4;
        objc_retain(view)
    }
}

#[derive(Clone, Copy)]
struct Extent {
    w: usize,
    h: usize,
    pf: usize,
}
impl Extent {
    unsafe fn read(t: Id) -> Self {
        unsafe {
            Self {
                w: msg!(t, c"width"; usize),
                h: msg!(t, c"height"; usize),
                pf: msg!(t, c"pixelFormat"; usize),
            }
        }
    }
    fn whole(self, [x, y, w, h]: Crop) -> bool {
        x == 0 && y == 0 && self.w == w && self.h == h
    }
}

unsafe fn texture(desc: Extent, usage: usize) -> Owned {
    unsafe {
        let d = msg!(class!(c"MTLTextureDescriptor"), c"texture2DDescriptorWithPixelFormat:width:height:mipmapped:",
            usize => desc.pf, usize => desc.w, usize => desc.h, bool => false; Id);
        msg!(d, c"setStorageMode:", usize => PRIVATE; ());
        msg!(d, c"setUsage:", usize => usage; ());
        Owned(msg!(*HOST.device, c"newTextureWithDescriptor:", Id => d; Id))
    }
}

unsafe fn register(t: Id, name: &CStr) {
    unsafe {
        msg!(t, c"setLabel:", Id => string(name.as_ptr()); ());
        feo_m8_fx_add(t);
    }
}

unsafe fn compiler() -> Id {
    // Both submit and display threads may request the first compiler.
    static INIT: Mutex<()> = Mutex::new(());
    unsafe {
        let _lock = INIT.lock().unwrap_or_else(|e| e.into_inner());
        if (*HOST.compiler).is_null() {
            let desc = Owned(msg!(class!(c"MTL4CompilerDescriptor"), c"new"; Id));
            let mut error = NIL;
            let compiler = Owned(
                msg!(*HOST.device, c"newCompilerWithDescriptor:error:", Id => desc.0, *mut Id => &mut error; Id),
            );
            objc_storeStrong(HOST.compiler, compiler.0);
        }
        *HOST.compiler
    }
}

unsafe fn scaler(
    compiler: Id,
    input: Extent,
    output: Extent,
    perceptual: bool,
    game: bool,
) -> Owned {
    unsafe {
        if compiler.is_null() {
            return Owned(NIL);
        }
        let d = Owned(msg!(class!(c"MTLFXSpatialScalerDescriptor"), c"new"; Id));
        msg!(d.0, c"setColorTextureFormat:", usize => input.pf; ());
        msg!(d.0, c"setOutputTextureFormat:", usize => output.pf; ());
        msg!(d.0, c"setInputWidth:", usize => input.w; ());
        msg!(d.0, c"setInputHeight:", usize => input.h; ());
        msg!(d.0, c"setOutputWidth:", usize => output.w; ());
        msg!(d.0, c"setOutputHeight:", usize => output.h; ());
        msg!(d.0, c"setColorProcessingMode:", isize => if perceptual { 0 } else { 2 }; ());
        Owned(if game {
            // Unsupported game formats can throw. Catch at the ObjC boundary.
            feo_m8_fx_try(d.0)
        } else {
            msg!(d.0, c"newSpatialScalerWithDevice:compiler:", Id => *HOST.device, Id => compiler; Id)
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m8_scale(
    sc: Id,
    cb: Id,
    input: Id,
    output: Id,
    w: usize,
    h: usize,
) {
    unsafe {
        msg!(sc, c"setColorTexture:", Id => input; ());
        msg!(sc, c"setInputContentWidth:", usize => w; ());
        msg!(sc, c"setInputContentHeight:", usize => h; ());
        msg!(sc, c"setOutputTexture:", Id => output; ());
        msg!(sc, c"encodeToCommandBuffer:", Id => cb; ());
    }
}

fn enabled(name: &str) -> bool {
    std::env::var_os(name).is_none_or(|v| v != "0")
}

impl PresentFx {
    unsafe fn ensure_scaler(&mut self, input: Extent, output: Extent, display: bool) -> bool {
        unsafe {
            let sc = self.scaler;
            if !sc.is_null()
                && msg!(sc, c"inputWidth"; usize) == input.w
                && msg!(sc, c"inputHeight"; usize) == input.h
                && msg!(sc, c"colorTextureFormat"; usize) == input.pf
                && msg!(sc, c"outputWidth"; usize) == output.w
                && msg!(sc, c"outputHeight"; usize) == output.h
                && msg!(sc, c"outputTextureFormat"; usize) == output.pf
            {
                return true;
            }
            let key = [input.w, input.h, input.pf, output.w, output.h, output.pf];
            if self.refused == key
                || (display && self.made != 0 && *HOST.present_n < self.made_at.wrapping_add(30))
            {
                return false;
            }
            // Resizing the drawable can change the target each frame. Reuse
            // bilinear scaling during the cooldown and drain before replacing
            // any textures still referenced by in-flight Metal 4 commands.
            if display {
                feo_m8_fx_drain();
            }
            feo_m8_fx_remove(self.input);
            feo_m8_fx_remove(self.output);
            objc_storeStrong(&mut self.scaler, NIL);
            objc_storeStrong(&mut self.output, NIL);
            objc_storeStrong(&mut self.input, NIL);
            let start = now_ns();
            let compiler = compiler();
            let sc = scaler(compiler, input, output, true, false);
            self.made_at = *HOST.present_n;
            self.made = self.made.wrapping_add(1);
            if sc.0.is_null() {
                self.refused = key;
                let why = if compiler.is_null() {
                    c" (no Metal 4 compiler)"
                } else {
                    c""
                };
                mlog!(
                    "present upscaling: MetalFX makes no spatial scaler for %lux%lu format %lu → %lux%lu format %lu%s; this size is scaled bilinearly",
                    input.w,
                    input.h,
                    input.pf,
                    output.w,
                    output.h,
                    output.pf,
                    why.as_ptr()
                );
                return false;
            }
            objc_storeStrong(&mut self.scaler, sc.0);
            mlog!(
                "present upscaling: MetalFX spatial scaler %lux%lu → %lux%lu (format %lu → %lu, scaler #%d, made in %.1f ms)",
                input.w,
                input.h,
                output.w,
                output.h,
                input.pf,
                output.pf,
                self.made,
                now_ns().wrapping_sub(start) as f64 / 1e6
            );
            true
        }
    }

    unsafe fn scratch(slot: &mut Id, desc: Extent, usage: usize, name: &CStr) -> Id {
        unsafe {
            if slot.is_null() {
                let t = texture(desc, usage | READ);
                if t.0.is_null() {
                    mlog!(
                        "[RED] present upscaling: cannot create the %s (%lux%lu format %lu)",
                        name.as_ptr(),
                        desc.w,
                        desc.h,
                        desc.pf
                    );
                    return NIL;
                }
                register(t.0, name);
                objc_storeStrong(slot, t.0);
            }
            *slot
        }
    }

    unsafe fn encode(&mut self, pass: &Present, raw: Id, canvas: Id) -> Option<Scaled> {
        static IN_PLACE: OnceLock<bool> = OnceLock::new();
        unsafe {
            let [x, y, w, h] = pass.rect;
            if feo_fx_mode(HOST.mode) != 1 || feo_fx_wanted(pass.vp, w, h) == 0 {
                return None;
            }
            let display = std::ptr::eq(self, HOST.present);
            let source = Extent::read(raw);
            let input = Extent {
                w,
                h,
                pf: source.pf,
            };
            // HDR routing acts on the already scaled picture. Preserve PQ
            // precision in a half-float intermediate until the route decodes it.
            let output = Extent {
                w: pass.vp.w as usize,
                h: pass.vp.h as usize,
                pf: if pass.route == 0 {
                    pass.dst.pf
                } else {
                    RGBA16F
                },
            };
            if !self.ensure_scaler(input, output, display) {
                return None;
            }
            let sc = self.scaler;
            let iu = msg!(sc, c"colorTextureUsage"; usize);
            let ou = msg!(sc, c"outputTextureUsage"; usize);
            let in_place = *IN_PLACE.get_or_init(|| enabled("DM_FX_INPLACE"))
                && source.whole(pass.rect)
                && msg!(raw, c"usage"; usize) & iu == iu
                && msg!(raw, c"storageMode"; usize) == PRIVATE;
            let direct = !canvas.is_null()
                && pass.dst.w == output.w
                && pass.dst.h == output.h
                && pass.dst.pf == output.pf
                && msg!(canvas, c"usage"; usize) & ou == ou;
            let color = if in_place {
                raw
            } else {
                Self::scratch(&mut self.input, input, iu, c"present upscale input")
            };
            let result = if direct {
                canvas
            } else {
                Self::scratch(&mut self.output, output, ou, c"present upscale output")
            };
            if color.is_null() || result.is_null() {
                self.refused = [w, h, input.pf, output.w, output.h, output.pf];
                return None;
            }
            // Even an in-place upscale needs mfx_order's word copy. A pair
            // of barriers around an otherwise empty encoder orders no work.
            feo_m8_order(
                pass.cb,
                raw,
                Triple(x, y, 0),
                Triple(w, h, 1),
                if in_place { NIL } else { color },
            );
            feo_m8_scale(sc, pass.cb, color, result, w, h);
            if in_place {
                if display && self.in_place == 0 {
                    mlog!(
                        "present upscaling: MetalFX reads the presented texture itself (%lux%lu), no copy (DM_FX_INPLACE=0 copies it)",
                        w,
                        h
                    );
                }
                self.in_place = self.in_place.wrapping_add(1);
            }
            if direct {
                if display && self.direct == 0 {
                    mlog!(
                        "present upscaling: MetalFX writes the drawable itself (%lux%lu), no present pass after it (DM_FX_DIRECT=0 keeps the pass)",
                        output.w,
                        output.h
                    );
                }
                self.direct = self.direct.wrapping_add(1);
            }
            Some(Scaled {
                result,
                direct,
                display,
            })
        }
    }
}

struct Scaled {
    result: Id,
    direct: bool,
    display: bool,
}

struct Present {
    cb: Id,
    dst: Extent,
    vp: Viewport,
    rect: Crop,
    route: i32,
    flipped: i32,
}
impl Present {
    fn full(&self) -> bool {
        self.vp.x == 0.0
            && self.vp.y == 0.0
            && self.vp.w == self.dst.w as f64
            && self.vp.h == self.dst.h as f64
    }

    fn direct_reason(&self, enabled: bool) -> Option<&'static CStr> {
        if !enabled {
            Some(c"DM_FX_DIRECT=0")
        } else if self.route != 0 {
            Some(c"the HDR route converts it")
        } else if !self.full() {
            Some(c"the picture does not fill it")
        } else if self.flipped != 0 {
            Some(c"the lower-left origin flips it")
        } else {
            None
        }
    }

    unsafe fn trace_crop(&self, source: Extent) {
        static LAST: Mutex<[usize; 8]> = Mutex::new([0; 8]);
        let [x, y, w, h] = self.rect;
        let meta = [source.w, source.h, x, y, w, h, self.dst.w, self.dst.h];
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if meta != *last {
            *last = meta;
            unsafe {
                mlog!(
                    "present crop: source texture %lux%lu, valid %lu,%lu %lux%lu → target %lux%lu",
                    source.w,
                    source.h,
                    x,
                    y,
                    w,
                    h,
                    self.dst.w,
                    self.dst.h
                );
            }
        }
    }

    unsafe fn trace_viewport(&self, source: Extent) {
        static LAST: Mutex<[u64; 4]> = Mutex::new([0; 4]);
        let vp = self.vp;
        let coords = [vp.x, vp.y, vp.w, vp.h].map(f64::to_bits);
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if coords != *last {
            *last = coords;
            unsafe {
                mlog!(
                    "present viewport %.0f,%.0f %.0fx%.0f / canvas %.0fx%.0f (game image %lux%lu)",
                    vp.x,
                    vp.y,
                    vp.w,
                    vp.h,
                    self.dst.w as f64,
                    self.dst.h as f64,
                    source.w,
                    source.h
                );
            }
        }
    }

    unsafe fn configure(&self, descriptor: Id, dst: Id) -> Id {
        unsafe {
            let color = attachment0(descriptor);
            msg!(color, c"setTexture:", Id => dst; ());
            msg!(color, c"setLoadAction:", usize => if self.full() { 0 } else { 2 }; ());
            msg!(color, c"setStoreAction:", usize => 1; ());
            msg!(color, c"setClearColor:", ClearColor => ClearColor(0., 0., 0., 1.); ());
            msg!(self.cb, c"renderCommandEncoderWithDescriptor:", Id => descriptor; Id)
        }
    }

    unsafe fn draw(&self, encoder: Id, pipeline: Id) {
        unsafe {
            msg!(encoder, c"setViewport:", Viewport => self.vp; ());
            msg!(encoder, c"setRenderPipelineState:", Id => pipeline; ());
            msg!(encoder, c"drawPrimitives:vertexStart:vertexCount:", usize => 3, usize => 0, usize => 3; ());
        }
    }

    unsafe fn classic(&self, src: Id, source: Extent, dst: Id) -> i32 {
        unsafe {
            self.trace_crop(source);
            let pipeline = present_pipeline(self.dst.pf, self.route);
            let desc = msg!(class!(c"MTLRenderPassDescriptor"), c"renderPassDescriptor"; Id);
            self.trace_viewport(source);
            let encoder = self.configure(desc, dst);
            let raw = Owned(present_raw_src(src));
            msg!(encoder, c"setFragmentTexture:atIndex:", Id => raw.0, usize => 0; ());
            msg!(encoder, c"setFragmentSamplerState:atIndex:", Id => *HOST.sampler, usize => 0; ());
            let mut uv = [0f32; 16];
            feo_hdr_uniforms(
                uv.as_mut_ptr(),
                source.w,
                source.h,
                &self.rect,
                self.flipped,
                self.route,
            );
            msg!(encoder, c"setFragmentBytes:length:atIndex:", *const f32 => uv.as_ptr(), usize => size_of_val(&uv), usize => 0; ());
            self.draw(encoder, pipeline);
            msg!(encoder, c"endEncoding"; ());
            BILINEAR
        }
    }

    unsafe fn metal4(
        &mut self,
        src: Id,
        source: Extent,
        dst: Id,
        uvb: Id,
        fx: *mut PresentFx,
    ) -> i32 {
        static DIRECT: OnceLock<bool> = OnceLock::new();
        static WARNED: AtomicBool = AtomicBool::new(false);
        unsafe {
            let pipeline = present_pipeline(self.dst.pf, self.route);
            let reason = self.direct_reason(*DIRECT.get_or_init(|| enabled("DM_FX_DIRECT")));
            let canvas = if reason.is_some() { NIL } else { dst };
            let raw = Owned(present_raw_src(src));
            let scaled = fx.as_mut().and_then(|fx| fx.encode(self, raw.0, canvas));
            let (texture, extent, kind) = if let Some(up) = scaled {
                if up.direct {
                    return METALFX;
                }
                let size = Extent::read(up.result);
                if up.display && !WARNED.swap(true, Relaxed) {
                    mlog!(
                        "present upscaling: the present pass draws MetalFX's output into the drawable: %s (drawable %lux%lu format %lu usage %#lx, picture %lux%lu)",
                        reason.unwrap_or(c"the scaler cannot write it").as_ptr(),
                        self.dst.w,
                        self.dst.h,
                        self.dst.pf,
                        msg!(dst, c"usage"; usize),
                        size.w,
                        size.h
                    );
                }
                self.rect = [0, 0, size.w, size.h];
                (up.result, size, METALFX)
            } else {
                (raw.0, source, BILINEAR)
            };
            let desc = Owned(msg!(class!(c"MTL4RenderPassDescriptor"), c"new"; Id));
            let encoder = self.configure(desc.0, dst);
            if encoder.is_null() {
                mlog!("[RED] failed to create the M4 present render encoder");
                return 0;
            }
            let all = isize::MAX as usize;
            msg!(encoder, c"barrierAfterQueueStages:beforeStages:visibilityOptions:", usize => all, usize => all, usize => feo_m8_visibility(); ());
            let table = *HOST.args;
            msg!(encoder, c"setArgumentTable:atStages:", Id => table, usize => 2; ());
            let color = msg!(texture, c"gpuResourceID"; Resource);
            let sampler = msg!(*HOST.sampler, c"gpuResourceID"; Resource);
            msg!(table, c"setTexture:atIndex:", Resource => color, usize => 0; ());
            msg!(table, c"setSamplerState:atIndex:", Resource => sampler, usize => 0; ());
            let uv = msg!(uvb, c"contents"; *mut f32);
            feo_hdr_uniforms(uv, extent.w, extent.h, &self.rect, self.flipped, self.route);
            feo_m8_uv(msg!(uvb, c"gpuAddress"; u64));
            self.draw(encoder, pipeline);
            // This command buffer belongs to presentation. The submit
            // thread's relaxed end and pending pass state must stay untouched.
            feo_m8_present_end(encoder);
            kind
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m8_present(
    cb: Id,
    src: Id,
    dst: Id,
    crop: *const i32,
    uvb: Id,
    fx: *mut PresentFx,
    m4: i32,
    vi: i32,
    flipped: i32,
) -> i32 {
    unsafe {
        let source = Extent::read(src);
        let mut rect = [0; 4];
        if feo_present_crop(source.w, source.h, crop, rect.as_mut_ptr()) == 0 {
            return 0;
        }
        let size = Extent::read(dst);
        let (mut w, mut h) = (0., 0.);
        feo_present_shape(&mut w, &mut h);
        let mut pass = Present {
            cb,
            dst: size,
            vp: feo_present_viewport(w, h, size.w as f64, size.h as f64),
            rect,
            route: feo_hdr_route(source.pf, size.pf, vi),
            flipped,
        };
        if m4 == 0 {
            pass.classic(src, source, dst)
        } else {
            pass.metal4(src, source, dst, uvb, fx)
        }
    }
}

// Only offscreen draws construct a Rust-owned PresentFx. The display
// thread always borrows the driver's ARC state. Clang takes an independent
// strong copy for the feedback block, even if a waiting caller times out.
impl Drop for PresentFx {
    fn drop(&mut self) {
        unsafe {
            objc_release(self.scaler);
            objc_release(self.input);
            objc_release(self.output);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m8_offscreen(
    src: Id,
    crop: *const i32,
    out: Id,
    use_fx: i32,
    done: Id,
    vi: i32,
    flipped: i32,
) -> i32 {
    unsafe {
        let device = *HOST.device;
        let al = Owned(msg!(device, c"newCommandAllocator"; Id));
        let cb = Owned(msg!(device, c"newCommandBuffer"; Id));
        let uvb = Owned(
            msg!(device, c"newBufferWithLength:options:", usize => size_of::<[f32; 16]>(), usize => 0; Id),
        );
        if al.0.is_null() || cb.0.is_null() || uvb.0.is_null() {
            mlog!("[RED] offscreen present: no command allocator or buffer");
            return 0;
        }
        let raw = Owned(present_raw_src(src));
        let mut fx = PresentFx::default();
        feo_m8_resident(out, uvb.0);
        msg!(cb.0, c"beginCommandBufferWithAllocator:", Id => al.0; ());
        let state = if use_fx != 0 { &mut fx } else { null_mut() };
        let kind = feo_m8_present(cb.0, raw.0, out, crop, uvb.0, state, 1, vi, flipped);
        feo_m8_cb_end(cb.0);
        if kind == 0 {
            for resource in [out, uvb.0, fx.input, fx.output] {
                feo_m8_fx_remove(resource);
            }
            return 0;
        }
        feo_m8_submit(cb.0, al.0, raw.0, out, uvb.0, &fx, kind, done);
        1
    }
}

// Profiles contain 16-byte names with optional comma separators. Live map
// names have Objective-C ownership and may duplicate entries in this list.
fn keys(mut list: &[u8]) -> impl Iterator<Item = &[u8]> {
    std::iter::from_fn(move || {
        let (key, tail) = list.split_at_checked(16)?;
        list = tail.strip_prefix(b",").unwrap_or(tail);
        Some(key)
    })
}

unsafe fn contains(map: Id, key: &[u8]) -> bool {
    if map.is_null() || key.is_empty() {
        return false;
    }
    unsafe {
        let k = msg!(class!(c"NSString"), c"alloc"; Id);
        let k = Owned(
            msg!(k, c"initWithBytes:length:encoding:", *const u8 => key.as_ptr(), usize => key.len(), usize => 4; Id),
        );
        msg!(map, c"containsObject:", Id => k.0; bool)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m8_key_count(list: Text, map: Id) -> i32 {
    unsafe {
        let count = msg!(map, c"count"; usize);
        (count
            + keys(CStr::from_ptr(list).to_bytes())
                .filter(|k| !contains(map, k))
                .count()) as i32
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m8_named(list: Text, map: Id, shader: Text) -> i32 {
    unsafe {
        let key = std::slice::from_raw_parts(shader.cast::<u8>(), strnlen(shader, 16));
        (keys(CStr::from_ptr(list).to_bytes()).any(|k| k == key) || contains(map, key)) as i32
    }
}

unsafe fn candidate(list: Text, count: i32, map: Id, shader: Text) -> bool {
    unsafe {
        (count != 0 || msg!(map, c"count"; usize) != 0)
            && feo_up_mfx_on(HOST.game_on, HOST.game_mode) != 0
            && feo_m8_named(list, map, shader) != 0
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m8_select(
    list: Text,
    count: i32,
    map: Id,
    shader: Text,
    state: *mut u8,
    color: u8,
) -> i32 {
    unsafe {
        *state = 2;
        if candidate(list, count, map, shader) && matches!(i32::from(color), 1 | SRGB | ROOT | SAME)
        {
            *state = 1;
            return 1;
        }
        0
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m8_classify(
    list: Text,
    count: i32,
    map: Id,
    shader: Text,
    bindings: *const [u8; 28],
    n: i32,
    program: *const c_void,
    stage: u32,
) -> u8 {
    unsafe {
        if !candidate(list, count, map, shader) {
            return 0;
        }
        if feo_up_mfx_bindings(bindings, n, null_mut(), null_mut()) == 0 {
            mlog!(
                "upscaler %s: not one texture and one image; the game's shader runs",
                shader
            );
            return KEEP as u8;
        }
        let mut code = std::ptr::null();
        let len = feo_m8_code(program, stage, &mut code);
        let color = if !code.is_null() && (1..1 << 24).contains(&len) {
            feo_up_mfx_color(code, len as usize)
        } else {
            KEEP
        };
        let why = match color {
            1 => c"linear input and output, MetalFX in HDR mode",
            SRGB => c"sRGB-encoded input, linear output, MetalFX in perceptual mode",
            ROOT => c"square-rooted input, linear output (the shader squares): squared into linear, then MetalFX in HDR mode",
            SAME => c"no colour conversion: with a display-encoded UNORM input or output, MetalFX in perceptual mode, output not decoded",
            _ => c"none of the colour shapes MetalFX draws; the game's shader runs",
        };
        mlog!("upscaler %s: %s", shader, why.as_ptr());
        color as u8
    }
}

fn slot(cache: &[GameFx; 8], key: [usize; 7]) -> usize {
    let mut cold = 0;
    for (i, entry) in cache.iter().enumerate() {
        if entry.key == key {
            return i;
        }
        if entry.used < cache[cold].used {
            cold = i;
        }
    }
    cold
}

impl GameFx {
    // The recorded buffer may be queued, encoding or already executing. Defer
    // both release and residency removal, including the scaler itself. A read
    // view aliases the output for every path except sRGB draw-back.
    unsafe fn retire(&mut self) {
        unsafe {
            if !self.read.is_null() && self.read != self.output {
                feo_m8_fx_defer(self.read, 1);
            }
            for o in [self.input, self.output, self.scaler] {
                if !o.is_null() {
                    feo_m8_fx_defer(o, 0);
                }
            }
            objc_storeStrong(&mut self.read, NIL);
            objc_storeStrong(&mut self.input, NIL);
            objc_storeStrong(&mut self.output, NIL);
            objc_storeStrong(&mut self.scaler, NIL);
        }
    }

    unsafe fn scratch(&mut self, output: bool) -> Id {
        let old = if output { self.read } else { self.input };
        if !old.is_null() {
            return old;
        }
        let [iw, ih, ow, oh, mode, cf, of] = self.key;
        let decode = output && mode == 1;
        unsafe {
            let (size, usage, name) = if output {
                (
                    Extent {
                        w: ow,
                        h: oh,
                        pf: of,
                    },
                    msg!(self.scaler, c"outputTextureUsage"; usize) | if decode { VIEW } else { 0 },
                    c"output",
                )
            } else {
                (
                    Extent {
                        w: iw,
                        h: ih,
                        pf: cf,
                    },
                    msg!(self.scaler, c"colorTextureUsage"; usize) | RENDER,
                    c"input",
                )
            };
            let t = texture(size, usage | READ);
            let srgb = Owned(if decode {
                msg!(t.0, c"newTextureViewWithPixelFormat:", usize => SRGB8; Id)
            } else {
                NIL
            });
            let view = if decode { srgb.0 } else { t.0 };
            if view.is_null() {
                mlog!(
                    "[RED] upscaler: cannot create MetalFX's %s (%lux%lu format %lu); the game's upscaler draws",
                    name.as_ptr(),
                    size.w,
                    size.h,
                    size.pf
                );
                return NIL;
            }
            register(
                t.0,
                if output {
                    c"upscaler output"
                } else {
                    c"upscaler input"
                },
            );
            if output {
                objc_storeStrong(&mut self.output, t.0);
                objc_storeStrong(&mut self.read, view);
            } else {
                objc_storeStrong(&mut self.input, t.0);
            }
            view
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn up_mfx_scaler_for(
    iw: usize,
    ih: usize,
    ow: usize,
    oh: usize,
    mode: i32,
    cf: usize,
    of: usize,
) -> *mut GameFx {
    let key = [iw, ih, ow, oh, mode as usize, cf, of];
    unsafe {
        let cache = &mut *HOST.cache;
        let slot = slot(cache, key);
        let entry = &mut cache[slot];
        *HOST.clock = (*HOST.clock).wrapping_add(1);
        entry.used = *HOST.clock;
        if entry.key == key {
            return if entry.refused != 0 {
                null_mut()
            } else {
                entry
            };
        }
        entry.retire();
        entry.key = key;
        entry.refused = 1;
        let start = now_ns();
        let made = scaler(
            compiler(),
            Extent {
                w: iw,
                h: ih,
                pf: cf,
            },
            Extent {
                w: ow,
                h: oh,
                pf: of,
            },
            mode != 0,
            true,
        );
        let own = cf == RGBA16F && (of == RGBA16F || (mode != 0 && of == RGBA8));
        let (tag, suffix) = if !made.0.is_null() {
            (c"", c"")
        } else if own {
            (
                c"[RED] ",
                c": MetalFX made none; the game's upscaler draws this size",
            )
        } else {
            (
                c"",
                c": MetalFX made none; the scaler's own format stands in",
            )
        };
        let space = if mode == 0 { c"HDR" } else { c"perceptual" };
        mlog!(
            "%supscaler: MetalFX spatial scaler (%s) %lux%lu format %lu → %lux%lu format %lu%s, %.1f ms",
            tag.as_ptr(),
            space.as_ptr(),
            iw,
            ih,
            cf,
            ow,
            oh,
            of,
            suffix.as_ptr(),
            now_ns().wrapping_sub(start) as f64 / 1e6
        );
        if made.0.is_null() {
            return null_mut();
        }
        objc_storeStrong(&mut entry.scaler, made.0);
        entry.refused = 0;
        entry
    }
}

#[derive(Clone, Copy)]
struct Image {
    tex: Id,
    size: Extent,
    rect: Region,
    usage: usize,
    srgb: bool,
    block: bool,
    private: bool,
}

impl Image {
    unsafe fn read(tex: Id, push: &[u32; 4]) -> Option<Self> {
        unsafe {
            if tex.is_null()
                || msg!(tex, c"textureType"; usize) != 2
                || msg!(tex, c"sampleCount"; usize) != 1
            {
                return None;
            }
            let size = Extent::read(tex);
            let mut rect = [0; 6];
            if feo_m8_int_ds(size.pf) != 0 || feo_up_mfx_rect(push, size.w, size.h, &mut rect) == 0
            {
                return None;
            }
            Some(Self {
                tex,
                size,
                rect,
                usage: msg!(tex, c"usage"; usize),
                srgb: pf_srgb_linear(size.pf) != 0,
                block: feo_m8_block(size.pf) != 0,
                private: msg!(tex, c"storageMode"; usize) == PRIVATE,
            })
        }
    }

    fn whole(self) -> bool {
        let [x, y, _, w, h, _] = self.rect;
        self.size
            .whole([x as usize, y as usize, w as usize, h as usize])
    }
}

#[derive(Debug, PartialEq)]
struct Plan {
    key: [usize; 7],
    whole_in: bool,
    whole_out: bool,
    copy_flags: i32,
}

fn plan(color: i32, input: Image, output: Image) -> Option<Plan> {
    let [_, _, _, iw, ih, _] = input.rect;
    let [_, _, _, ow, oh, _] = output.rect;
    if output.block || ow < iw || oh < ih || (ow == iw && oh == ih) {
        return None;
    }
    // The network can consume signed square roots. Squaring with sign
    // preservation must happen on the copy, before HDR scaling. A scaler
    // writing directly to packed R11G11B10F also loses mantissa precision,
    // so only the scaler's native output formats can bypass draw-back.
    let whole_in = color != ROOT && input.whole() && !input.srgb && !input.block;
    let cf = if whole_in { input.size.pf } else { RGBA16F };
    let of = if color == SRGB || (color == SAME && output.size.pf == RGBA8) {
        RGBA8
    } else {
        RGBA16F
    };
    let whole_out = color != SRGB && output.whole() && output.private && output.size.pf == of;
    let mode = match color {
        SRGB => 1,
        SAME => 2,
        _ => 0,
    };
    // Dynamic resolution changes the content each frame. Key the scaler
    // on the enclosing box instead, capped to the output's dimensions.
    let bw = input.size.w.min(ow as usize);
    let bh = input.size.h.min(oh as usize);
    Some(Plan {
        key: [bw, bh, ow as usize, oh as usize, mode, cf, of],
        whole_in,
        whole_out,
        copy_flags: COPY_EDGE | if color == ROOT { COPY_SQUARE } else { 0 },
    })
}

// MetalFX samples two texels beyond each content edge. The copy repeats
// the last column and row until the texture's clamp-to-edge takes over.
fn padded(region: Region, w: usize, h: usize) -> Region {
    [
        0,
        0,
        0,
        (region[3] as usize + 2).min(w) as i32,
        (region[4] as usize + 2).min(h) as i32,
        1,
    ]
}

impl Plan {
    unsafe fn find(&self, input: Image, output: Image) -> Option<(*mut GameFx, bool, bool)> {
        static WARNED: AtomicBool = AtomicBool::new(false);
        let [bw, bh, ow, oh, mode, preferred, of] = self.key;
        unsafe {
            for cf in [preferred, RGBA16F]
                .into_iter()
                .take(if preferred == RGBA16F { 1 } else { 2 })
            {
                let cache = up_mfx_scaler_for(bw, bh, ow, oh, mode as i32, cf, of);
                if cache.is_null() {
                    continue;
                }
                let sc = (*cache).scaler;
                let iu = msg!(sc, c"colorTextureUsage"; usize);
                let ou = msg!(sc, c"outputTextureUsage"; usize);
                let straight_in = self.whole_in && cf == input.size.pf && input.usage & iu == iu;
                let straight_out = self.whole_out && output.usage & ou == ou;
                if cf != RGBA16F && !straight_in {
                    if !WARNED.swap(true, Relaxed) {
                        mlog!(
                            "upscaler: MetalFX's colour usage %#lx is not the game's texture's (%#lx): the input goes through RGBA16F",
                            iu,
                            input.usage
                        );
                    }
                    continue;
                }
                if !straight_out && output.usage & RENDER == 0 {
                    return None;
                }
                return Some((cache, straight_in, straight_out));
            }
        }
        None
    }
}

unsafe fn dispatch(shader: Text, color: i32, input: Image, output: Image) -> Option<()> {
    static WARNED: AtomicBool = AtomicBool::new(false);
    let plan = plan(color, input, output)?;
    let (src, dst) = (input.size, output.size);
    unsafe {
        if color == SAME
            && (input.srgb || (feo_pf_unorm_color(src.pf) == 0 && feo_pf_unorm_color(dst.pf) == 0))
        {
            if !WARNED.swap(true, Relaxed) {
                mlog!(
                    "upscaler %s: input format %lu → output format %lu is not display-encoded UNORM colour; the game's shader runs",
                    shader,
                    src.pf,
                    dst.pf
                );
            }
            return None;
        }
        let (cache, sin, sout) = plan.find(input, output)?;
        let e = &mut *cache;
        let source = if sin { input.tex } else { e.scratch(false) };
        let drawn = if sout { output.tex } else { e.scratch(true) };
        let result = if sout { output.tex } else { e.output };
        if source.is_null() || drawn.is_null() {
            return None;
        }
        feo_m8_up_begin();
        if !sin {
            let region = padded(
                input.rect,
                msg!(source, c"width"; usize),
                msg!(source, c"height"; usize),
            );
            if feo_m8_up_copy(input.tex, source, &input.rect, &region, plan.copy_flags) == 0 {
                return None;
            }
        }
        let [ix, iy, _, iw, ih, _] = input.rect;
        let [ox, oy, _, ow, oh, _] = output.rect;
        feo_m8_record(
            e.scaler,
            source,
            result,
            output.tex,
            iw as usize,
            ih as usize,
        );
        let region = [0, 0, 0, ow, oh, 1];
        let success = sout || feo_m8_up_copy(drawn, output.tex, &region, &output.rect, 0) != 0;
        feo_m8_up_dirty();
        if !success {
            return None;
        }
        let straight = &mut *HOST.straight;
        straight[0] = straight[0].wrapping_add(sin as u64);
        straight[1] = straight[1].wrapping_add(sout as u64);
        let first = *HOST.drawn == 0;
        *HOST.drawn = (*HOST.drawn).wrapping_add(1);
        if first {
            let source_path = if sin { c"straight" } else { c"copied" };
            let result_path = if sout { c"straight" } else { c"drawn back" };
            let detail = match color {
                SRGB => c", decoded from sRGB",
                ROOT => c", squared from its square roots",
                SAME => c", same encoding",
                _ => c"",
            };
            mlog!(
                "upscaler: first dispatch of %s drawn by MetalFX, %dx%d at %d,%d of %lux%lu (format %lu, %s) → %dx%d at %d,%d of %lux%lu (format %lu, %s)%s",
                shader,
                iw,
                ih,
                ix,
                iy,
                src.w,
                src.h,
                src.pf,
                source_path.as_ptr(),
                ow,
                oh,
                ox,
                oy,
                dst.w,
                dst.h,
                dst.pf,
                result_path.as_ptr(),
                detail.as_ptr()
            );
        }
    }
    Some(())
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m8_upscale(
    shader: Text,
    color: i32,
    src: Id,
    dst: Id,
    push: *const [[u32; 4]; 2],
) -> i32 {
    unsafe {
        let [input, output] = push.read_unaligned();
        if src != dst
            && let Some(input) = Image::read(src, &input)
            && let Some(output) = Image::read(dst, &output)
            && dispatch(shader, color, input, output).is_some()
        {
            return 1;
        }
        *HOST.kept = (*HOST.kept).wrapping_add(1);
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(pf: usize, w: usize, h: usize) -> Image {
        Image {
            tex: NIL,
            size: Extent { w, h, pf },
            rect: [0, 0, 0, w as i32, h as i32, 1],
            usage: RENDER | READ,
            srgb: pf == SRGB8,
            block: false,
            private: true,
        }
    }

    #[test]
    fn dynamic_content_reuses_boxes_and_pads_both_edges() {
        for i in 0..512 {
            let mut input = image(RGBA16F, 1600, 900);
            let output = image(RGBA16F, 1280, 720);
            let w = 1280 - i % 131;
            let h = 720 - i % 137;
            input.rect = [i % 151, i % 149, 0, w, h, 1];
            if w == 1280 && h == 720 {
                assert!(plan(1, input, output).is_none());
                continue;
            }
            let p = plan(1, input, output).unwrap();
            assert_eq!(p.key, [1280, 720, 1280, 720, 0, RGBA16F, RGBA16F]);
            assert!(!p.whole_in && p.whole_out);
            assert_eq!(
                padded(input.rect, 1280, 720),
                [0, 0, 0, (w + 2).min(1280), (h + 2).min(720), 1]
            );
        }
    }

    #[test]
    fn colour_and_storage_decide_which_copies_are_required() {
        for color in [1, SRGB, ROOT, SAME] {
            for src in [RGBA8, SRGB8, RGBA16F, 92] {
                for dst in [RGBA8, RGBA16F, 92, 80] {
                    for i in 0..8 {
                        let mut input = image(src, 960, 540);
                        let mut output = image(dst, 1920, 1080);
                        if i & 1 != 0 {
                            input.rect[3] -= 1;
                        }
                        if i & 2 != 0 {
                            output.rect[4] -= 1;
                        }
                        output.private = i & 4 == 0;
                        let p = plan(color, input, output).unwrap();
                        assert_eq!(p.whole_in, color != ROOT && src != SRGB8 && i & 1 == 0);
                        assert_eq!(p.key[5], if p.whole_in { src } else { RGBA16F });
                        assert_eq!(p.copy_flags & COPY_SQUARE != 0, color == ROOT);
                        assert_eq!(
                            p.key[4],
                            match color {
                                SRGB => 1,
                                SAME => 2,
                                _ => 0,
                            }
                        );
                        let direct =
                            color != SRGB && (dst == RGBA16F || (color == SAME && dst == RGBA8));
                        assert_eq!(p.whole_out, direct && i & 6 == 0);
                        output.block = true;
                        assert!(plan(color, input, output).is_none());
                    }
                }
            }
        }
    }

    #[test]
    fn lru_matches_recency_including_refused_formats() {
        let mut cache: [GameFx; 8] = std::array::from_fn(|_| GameFx::default());
        let mut recent = Vec::new();
        for frame in 1..=2048 {
            let n = frame * 19 % (9 + (frame / 13) % 7);
            let key = [320 + n, 240, 640, 480, n % 3, RGBA16F, RGBA16F];
            let index = slot(&cache, key);
            if let Some(pos) = recent.iter().position(|&k| k == key) {
                assert_eq!(cache[index].key, key);
                recent.remove(pos);
            } else if recent.len() == 8 {
                assert_eq!(cache[index].key, recent.remove(0));
            } else {
                assert_eq!(cache[index].used, 0);
            }
            recent.push(key);
            cache[index].key = key;
            cache[index].used = frame as u64;
            cache[index].refused = (n % 4 == 0) as i32;
        }
    }

    #[test]
    fn direct_canvas_excludes_hdr_flips_and_letterboxing() {
        let mut pass = Present {
            cb: NIL,
            dst: Extent {
                w: 1920,
                h: 1080,
                pf: RGBA8,
            },
            vp: Viewport {
                x: 0.,
                y: 0.,
                w: 1920.,
                h: 1080.,
                near: 0.,
                far: 1.,
            },
            rect: [0, 0, 1280, 720],
            route: 0,
            flipped: 0,
        };
        for i in 0..512 {
            pass.route = i % 4;
            pass.flipped = (i / 4) & 1;
            pass.vp.x = ((i / 8) % 4) as f64;
            pass.vp.y = ((i / 32) % 2) as f64;
            pass.vp.w = 1920. - ((i / 64) % 2) as f64;
            pass.vp.h = 1080. - ((i / 128) % 2) as f64;
            assert_eq!(pass.direct_reason(i < 256).is_none(), i == 0);
        }
    }
}
