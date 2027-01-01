// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// Classic Metal queue, three presentable images, and one retained event for
// interop with NVN. The graphics gate protects submission, never a GPU wait.
macro_rules! handles {
    ($($name:ident),*)=>{
        $(static mut $name:Id=null_mut();)*
        unsafe fn release_handles(){ $(take(&raw mut $name,null_mut());)* }
    }
}
handles!(
    g_dev,
    g_q,
    g_ev,
    g_tex0,
    g_cube0,
    g_tex3d0,
    g_arr0,
    g_uint0,
    g_tbuf0,
    g_samp0,
    g_lib,
    g_util,
    g_cb,
    g_cb_samplers,
    g_enc
);
macro_rules! counters {
    ($($name:ident),*)=>{ $(static $name:AtomicU64=AtomicU64::new(0);)* }
}
counters!(
    g_done, g_n_draw, g_n_pass, g_n_up, g_n_blit, g_n_pso, g_n_cb, g_sk_prog, g_sk_pass, g_sk_attr,
    g_sk_pso
);
static mut g_cb_smp_fast: [Id; 16] = [null_mut(); 16];
static mut g_cb_smp_n: usize = 0;
static mut g_log: i32 = 0;
static mut g_serial: u64 = 1;
static mut g_capture_dir: *const c_char = null();
static mut g_capture_compiler: *const c_char = null();

unsafe extern "C" {
    fn mtl_device_classic() -> Id;
    fn mtl_ext_tex(tex: Id) -> u64;
    fn mtl_ext_tex_release(serial: u64);
    fn mtl_present_ext(
        serial: u64,
        period: f64,
        event: Id,
        value: u64,
        crop: *const i32,
        origin_ll: i32,
    ) -> u64;
    fn mtl_present_wait(ticket: u64);
    fn mtl_link_active() -> i32;
    fn mtl_link_wait_tick(vsyncs: i32, timeout: u64) -> i32;
    fn dm_vi_layer_size(w: *mut i32, h: *mut i32);
    static _NSConcreteStackBlock: [Id; 32];
}

unsafe fn descriptor_2d(format: usize, w: u32, h: u32) -> Id {
    send!(class(c"MTLTextureDescriptor"),c"texture2DDescriptorWithPixelFormat:width:height:mipmapped:",
        usize=>format,usize=>w as usize,usize=>h as usize,bool=>false;Id)
}
unsafe fn default_image(kind: usize, format: usize) -> Id {
    let cube = kind == MTLTextureTypeCube;
    let td = if cube {
        send!(class(c"MTLTextureDescriptor"),c"textureCubeDescriptorWithPixelFormat:size:mipmapped:",
            usize=>format,usize=>1,bool=>false;Id)
    } else {
        let td = descriptor_2d(format, 1, 1);
        send!(td,c"setTextureType:",usize=>kind;());
        td
    };
    let tex = send!(g_dev,c"newTextureWithDescriptor:",Id=>td;Id);
    let region = MTLRegion {
        origin: MTLOrigin { x: 0, y: 0, z: 0 },
        size: MTLSize {
            width: 1,
            height: 1,
            depth: 1,
        },
    };
    let (black, pitch) = if format == MTLPixelFormatRGBA32Uint {
        ([0u32, 0, 0, 1], 16)
    } else {
        ([0xff000000, 0, 0, 0], 4)
    };
    for face in 0..if cube { 6 } else { 1 } {
        send!(tex,c"replaceRegion:mipmapLevel:slice:withBytes:bytesPerRow:bytesPerImage:",
            MTLRegion=>region,usize=>0,usize=>face,*const u32=>black.as_ptr(),usize=>pitch,usize=>if kind==MTLTextureType2DArray{0}else{pitch};());
    }
    tex
}
unsafe fn dev_init() {
    static INIT: Mutex<()> = Mutex::new(());
    let _lock = INIT.lock().unwrap_or_else(|e| e.into_inner());
    if !g_dev.is_null() {
        return;
    }
    let _pool = Pool::new();
    let log = getenv(c"DM_GL_LOG".as_ptr());
    g_log = i32::from(!log.is_null() && atoi(log) != 0);
    g_capture_dir = getenv(c"DM_GL_CAPTURE".as_ptr());
    if !g_capture_dir.is_null() {
        g_capture_compiler = getenv(c"DM_GL_CAPTURE_COMPILER".as_ptr());
        log!("shader capture → %s", g_capture_dir)
    }
    g_dev = objc_retain(mtl_device_classic());
    g_q = send!(g_dev,c"newCommandQueueWithMaxCommandBufferCount:",usize=>64;Id);
    send!(g_q,c"setLabel:",Id=>ns(c"gl");());
    g_ev = send!(g_dev,c"newSharedEvent";Id);
    g_tex0 = default_image(MTLTextureType2D, MTLPixelFormatRGBA8Unorm);
    g_cube0 = default_image(MTLTextureTypeCube, MTLPixelFormatRGBA8Unorm);
    g_tex3d0 = default_image(MTLTextureType3D, MTLPixelFormatRGBA8Unorm);
    g_arr0 = default_image(MTLTextureType2DArray, MTLPixelFormatRGBA8Unorm);
    g_uint0 = default_image(MTLTextureType2D, MTLPixelFormatRGBA32Uint);
    let sd = Owned(send!(class(c"MTLSamplerDescriptor"),c"new";Id));
    send!(sd.0,c"setSupportArgumentBuffers:",bool=>true;());
    g_samp0 = send!(g_dev,c"newSamplerStateWithDescriptor:",Id=>sd.0;Id);
    let mut err = null_mut();
    g_util = objc_retain(host_msl_lib(
        g_dev,
        null_mut(),
        c"gl_util".as_ptr(),
        &mut err,
    ));
    if g_util.is_null() {
        log!(
            "[RED] the layer's own shaders do not compile: %s",
            error_text(err)
        )
    }
    sh_load();
    let name = send!(g_dev,c"name";Id);
    log!(
        "Metal device %s; %d shader table entries",
        send!(name,c"UTF8String";*const c_char),
        g_nsh
    );
}

// The arena only reuses command-buffer-owned memory once the completion
// handler publishes the corresponding serial.
static mut g_arena: [arena_t; 64] = unsafe { zeroed() };
static mut g_narena: usize = 0;
static mut g_cur_arena: usize = usize::MAX;
unsafe fn arena_alloc(n: usize, off: *mut usize) -> Id {
    let n = n.saturating_add(255) & !255;
    if g_cur_arena < 64 {
        let a = &mut g_arena[g_cur_arena];
        if a.used.saturating_add(n) <= send!(a.buf,c"length";usize) {
            *off = a.used;
            a.used += n;
            a.serial = g_serial;
            return a.buf;
        }
    }
    *off = 0;
    let length = (4 << 20).max(n);
    let done = g_done.load(Ordering::Acquire);
    let mut reusable = None;
    let arena = &raw mut g_arena;
    for (i, a) in (*arena).iter_mut().take(g_narena).enumerate() {
        if a.serial > done {
            continue;
        }
        reusable.get_or_insert(i);
        if i != g_cur_arena && send!(a.buf,c"length";usize) >= length {
            g_cur_arena = i;
            a.used = n;
            a.serial = g_serial;
            return a.buf;
        }
    }
    let k = if g_narena < 64 {
        g_narena += 1;
        g_narena - 1
    } else {
        reusable.unwrap_or_else(|| {
            red!("transient memory: all 64 blocks in flight");
            g_cur_arena.wrapping_add(1) % 64
        })
    };
    let buf = send!(g_dev,c"newBufferWithLength:options:",usize=>length,usize=>MTLResourceStorageModeShared;Id);
    objc_release(g_arena[k].buf);
    g_arena[k] = arena_t {
        buf,
        used: n,
        serial: g_serial,
    };
    g_cur_arena = k;
    buf
}

// Metal copies this block synchronously. Capture the +1 sampler set until
// callback delivery because argument buffers do not retain their samplers.
#[repr(C)]
struct Completion {
    isa: *const c_void,
    flags: i32,
    reserved: i32,
    invoke: unsafe extern "C" fn(*const Completion, Id),
    descriptor: *const [usize; 2],
    serial: u64,
    samplers: Id,
    event: Id,
}
unsafe extern "C" fn completed(block: *const Completion, cb: Id) {
    let s = (*block).serial;
    let event = (*block).event;
    if send!(cb,c"status";usize) == MTLCommandBufferStatusError {
        static ERRORS: AtomicU64 = AtomicU64::new(0);
        if ERRORS.fetch_add(1, Ordering::Relaxed) < 10 {
            log!(
                "[RED] command buffer %llu failed: %s",
                s,
                error_text(send!(cb,c"error";Id))
            );
        }
        if send!(event,c"signaledValue";u64) < s {
            send!(event,c"setSignaledValue:",u64=>s;());
        }
    }
    objc_release((*block).samplers);
    objc_release(event);
    g_done.fetch_max(s, Ordering::Release);
}
static LAST: Mutex<usize> = Mutex::new(0);
unsafe fn cb_commit_one(cb: Id) {
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    send!(cb,c"commit";());
    objc_release(std::mem::replace(&mut *last, objc_retain(cb) as usize) as Id);
    g_n_cb.fetch_add(1, Ordering::Relaxed);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_gl_drain() {
    let cb = Owned(objc_retain(
        *LAST.lock().unwrap_or_else(|e| e.into_inner()) as Id
    ));
    send!(cb.0,c"waitUntilCompleted";());
}
unsafe fn cb_get() -> Id {
    if g_cb.is_null() {
        g_cb = objc_retain(send!(g_q,c"commandBuffer";Id));
        send!(g_cb,c"setLabel:",Id=>ns(c"gl frame");());
    }
    g_cb
}
unsafe fn cb_commit() -> u64 {
    pass_end();
    let cb = cb_get();
    let serial = g_serial;
    g_serial += 1;
    send!(cb,c"encodeSignalEvent:value:",Id=>g_ev,u64=>serial;());
    if !cb.is_null() {
        static DESC: [usize; 2] = [0, size_of::<Completion>()];
        let block = Completion {
            isa: (&raw const _NSConcreteStackBlock).cast(),
            flags: 0,
            reserved: 0,
            invoke: completed,
            descriptor: &DESC,
            serial,
            samplers: g_cb_samplers,
            event: objc_retain(g_ev),
        };
        g_cb_samplers = null_mut();
        g_cb_smp_n = 0;
        send!(cb,c"addCompletedHandler:",*const Completion=>&block;());
    }
    cb_commit_one(cb);
    take(&raw mut g_cb, null_mut());
    serial
}

struct Window {
    made: i32,
    w: u32,
    h: u32,
    col: [Id; NWIN],
    srgb_rt: [Id; NWIN],
    ds: Id,
    serial: [u64; NWIN],
    ticket: [u64; NWIN],
    cur: usize,
}
static mut g_win: Window = unsafe { zeroed() };
unsafe fn surface_descriptor(format: usize, w: u32, h: u32, usage: usize) -> Id {
    let td = descriptor_2d(format, w, h);
    send!(td,c"setUsage:",usize=>usage;());
    send!(td,c"setStorageMode:",usize=>MTLStorageModePrivate;());
    td
}
unsafe fn initial_clear(attachment: Id, texture: Id) {
    send!(attachment,c"setTexture:",Id=>texture;());
    send!(attachment,c"setLoadAction:",usize=>MTLLoadActionClear;());
    send!(attachment,c"setStoreAction:",usize=>MTLStoreActionStore;());
}
unsafe fn win_make(w: u32, h: u32) {
    let _pool = Pool::new();
    pass_end();
    for ticket in g_win.ticket {
        if ticket != 0 {
            mtl_present_wait(ticket)
        }
    }
    for serial in g_win.serial {
        if serial != 0 {
            mtl_ext_tex_release(serial)
        }
    }
    let td = surface_descriptor(
        MTLPixelFormatRGBA8Unorm,
        w,
        h,
        MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead,
    );
    for i in 0..NWIN {
        take(&raw mut g_win.srgb_rt[i], null_mut());
        take(
            &raw mut g_win.col[i],
            send!(g_dev,c"newTextureWithDescriptor:",Id=>td;Id),
        );
        g_win.serial[i] = mtl_ext_tex(g_win.col[i]);
        g_win.ticket[i] = 0;
    }
    let td = surface_descriptor(
        MTLPixelFormatDepth32Float_Stencil8,
        w,
        h,
        MTLTextureUsageRenderTarget,
    );
    take(
        &raw mut g_win.ds,
        send!(g_dev,c"newTextureWithDescriptor:",Id=>td;Id),
    );
    // Initialize compression metadata before the first sample, even if
    // nothing rendered into a private backbuffer before it was presented.
    let cb = cb_get();
    for (i, tex) in g_win.col.into_iter().enumerate() {
        if tex.is_null() {
            continue;
        }
        let rp = send!(class(c"MTLRenderPassDescriptor"),c"renderPassDescriptor";Id);
        let colors = send!(rp,c"colorAttachments";Id);
        let color = send!(colors,c"objectAtIndexedSubscript:",usize=>0;Id);
        initial_clear(color, tex);
        send!(color,c"setClearColor:",[f64;4]=>[0.;4];());
        if i == 0 && !g_win.ds.is_null() {
            let depth = send!(rp,c"depthAttachment";Id);
            initial_clear(depth, g_win.ds);
            send!(depth,c"setClearDepth:",f64=>1.;());
            let stencil = send!(rp,c"stencilAttachment";Id);
            initial_clear(stencil, g_win.ds);
            send!(stencil,c"setClearStencil:",u32=>0;());
        }
        let enc = send!(cb,c"renderCommandEncoderWithDescriptor:",Id=>rp;Id);
        send!(enc,c"endEncoding";());
    }
    g_win.w = w;
    g_win.h = h;
    g_win.cur = 0;
    g_win.made = 1;
    log!(
        "window surface %ux%u (RGBA8, depth 32F + stencil 8, %d images)",
        w,
        h,
        NWIN as i32
    )
}
unsafe fn win_color_attachment() -> Id {
    let i = g_win.cur;
    if S.srgb == 0 {
        return g_win.col[i];
    }
    if g_win.srgb_rt[i].is_null() {
        g_win.srgb_rt[i] = send!(g_win.col[i],c"newTextureViewWithPixelFormat:",usize=>MTLPixelFormatRGBA8Unorm_sRGB;Id);
        if g_win.srgb_rt[i].is_null() {
            die(c"[gl] cannot make the sRGB view of the window colour attachment".as_ptr())
        }
    }
    g_win.srgb_rt[i]
}
unsafe fn device_teardown() {
    objc_release(std::mem::take(&mut *LAST.lock().unwrap_or_else(|e| e.into_inner())) as Id);
    for a in g_arena.into_iter().take(g_narena) {
        objc_release(a.buf)
    }
    g_arena = zeroed();
    g_narena = 0;
    g_cur_arena = usize::MAX;
    for i in 0..NWIN {
        objc_release(g_win.col[i]);
        objc_release(g_win.srgb_rt[i])
    }
    objc_release(g_win.ds);
    g_win = zeroed();
    g_cb_smp_fast = [null_mut(); 16];
    g_cb_smp_n = 0;
    release_handles();
}
