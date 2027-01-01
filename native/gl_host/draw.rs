// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! GL render passes, draw dispatch and visibility queries on Metal.
//!
//! The context guard serializes all access to the active context, caches
//! and encoder. A +1 object is either transferred to its owning slot, or
//! scoped to its use via Owned. Descriptor properties retain their inputs.
use super::*;

// Distinguish pending load actions from the currently open encoder. Generation
// includes attachment storage, so replacing the image behind a binding closes
// a pass even if neither the name nor the binding has changed.
#[derive(Clone, Copy)]
#[repr(C)]
pub(super) struct GlPass {
    pub(super) fb: u32,
    pub(super) r#gen: u64,
    pub(super) open: i32,
    pub(super) visibility: i32,
    pub(super) w: u32,
    pub(super) h: u32,
    pub(super) cpf: [usize; NGL_COLORS],
    pub(super) dpf: usize,
    pub(super) spf: usize,
}
#[derive(Clone, Copy)]
#[repr(C)]
pub(super) struct GlClear {
    pub(super) bits: i32,
    pub(super) colors: u8,
    pub(super) c: [[f32; 4]; NGL_COLORS],
    pub(super) d: f64,
    pub(super) s: i32,
    pub(super) fb: u32,
}
#[derive(Clone, Copy)]
#[repr(C)]
pub(super) struct GlEncoder {
    pub(super) pso: Id,
    pub(super) dss: Id,
    pub(super) cull: i32,
    pub(super) wind: i32,
    pub(super) fill: i32,
    pub(super) up: i32,
    pub(super) vp: [i32; 4],
    pub(super) sc: [i32; 4],
    pub(super) sref: [i32; 2],
    pub(super) pf: f32,
    pub(super) pu: f32,
    pub(super) dn: f32,
    pub(super) df: f32,
    pub(super) blend_c: [f32; 4],
}
pub(super) static mut P: GlPass = unsafe { zeroed() };
pub(super) static mut g_pend_clear: GlClear = unsafe { zeroed() };
pub(super) static mut E: GlEncoder = unsafe { zeroed() };
pub(super) static mut g_queries: *mut *mut gl_query_t = null_mut();
pub(super) static mut g_nqueries: u32 = 0;
pub(super) static mut g_capqueries: u32 = 0;
pub(super) static mut g_active_query: [*mut gl_query_t; 3] = [null_mut(); 3];

const _: () = {
    assert!(NGL_COLORS == 8 && NCLIP == 8 && NUNITS == 96 && NUBO == 72);
    assert!(size_of::<GlPass>() == 112 && offset_of!(GlPass, cpf) == 32);
    assert!(size_of::<GlEncoder>() == 104 && offset_of!(GlEncoder, pf) == 72);
    assert!(size_of::<GlClear>() == 152 && offset_of!(GlClear, d) == 136);
    assert!(size_of::<gl_state>() == 13216 && offset_of!(gl_state, fb) == 96);
    assert!(offset_of!(gl_state, ubo) == 120 && offset_of!(gl_state, units) == 2424);
    assert!(offset_of!(gl_state, clear_c) == 11640 && offset_of!(gl_state, blend_c) == 11656);
    assert!(offset_of!(gl_state, cmask) == 11684 && offset_of!(gl_state, dmask) == 11700);
    assert!(
        offset_of!(gl_state, clip_origin) == 11720 && offset_of!(gl_state, sample_mask) == 11768
    );
    assert!(offset_of!(gl_state, restart_index) == 11776 && offset_of!(gl_state, st) == 11780);
    assert!(offset_of!(gl_state, vp) == 11836 && offset_of!(gl_state, dnear) == 11880);
    assert!(offset_of!(gl_state, va) == 11888 && offset_of!(gl_state, transfer) == 12144);
    assert!(offset_of!(gl_state, swap_interval) == 13208);
    assert!(size_of::<feo_gl_fb_host>() == 192 && size_of::<fb_t>() == 344);
    assert!(offset_of!(fb_t, r#gen) == 320 && offset_of!(fb_t, bound) == 337);
    assert!(
        size_of::<rb_bind_t>() == 16 && size_of::<rb_t>() == 48 && offset_of!(rb_t, bound) == 40
    );
    assert!(size_of::<att_t>() == 32 && offset_of!(att_t, tex) == 16 && offset_of!(tex_t, w) == 20);
    assert!(size_of::<feo_gl_pipeline>() == 148 && size_of::<pkey_t>() == 168);
    assert!(offset_of!(pkey_t, cpf) == 112 && size_of::<shattr>() == 50);
    assert!(size_of::<vattr_t>() == 12 && size_of::<vbind_t>() == 32 && size_of::<vao_t>() == 728);
    assert!(
        offset_of!(vbind_t, stride) == 16
            && offset_of!(vbind_t, off) == 24
            && offset_of!(vao_t, b) == 192
    );
    assert!(size_of::<feo_gl_clear_quad>() == 48 && offset_of!(feo_gl_clear_quad, scissor) == 16);
    assert!(size_of::<dkey>() == 56 && offset_of!(dkey, df) == 4);
    assert!(size_of::<feo_gl_changes>() == 136 && offset_of!(feo_gl_changes, depth) == 80);
    assert!(
        size_of::<feo_gl_request>() == 56
            && size_of::<feo_gl_span>() == 72
            && size_of::<feo_gl_copy>() == 56
    );
    assert!(size_of::<feo_gl_clear>() == 8);
    assert!(
        offset_of!(gl_query_t, passes) == 24
            && size_of::<feo_query_ops>() == 72
            && size_of::<feo_query_table>() == 32
    );
};

// One result buffer per pass. Every active target holds a reference to it.
unsafe fn query_buffer() -> Owned {
    let active = g_active_query;
    if active.iter().all(|q| q.is_null()) {
        return Owned(null_mut());
    }
    let b = Owned(
        send!(g_dev,c"newBufferWithLength:options:",usize=>8,usize=>MTLResourceStorageModeShared;Id),
    );
    if b.0.is_null() {
        die(c"[gl] cannot allocate a visibility result".as_ptr())
    }
    send!(b.0,c"contents";*mut u64).write(0);
    for q in active {
        if !q.is_null() {
            send!((*q).passes,c"addObject:",Id=>b.0;());
            (*q).serial = g_serial;
        }
    }
    b
}
unsafe fn query_count(enabled: bool) {
    if P.visibility != 0 {
        let mode = if enabled {
            MTLVisibilityResultModeCounting
        } else {
            MTLVisibilityResultModeDisabled
        };
        send!(g_enc,c"setVisibilityResultMode:offset:",usize=>mode,usize=>0;());
    }
}

pub(super) unsafe extern "C" fn att_tex(a: *const att_t, g: *mut u64) -> Id {
    match (*a).kind {
        1 if !(*a).tex.is_null() => {
            let t = (*a).tex;
            if (*t).made == 0 {
                tex_make(t, 1);
            }
            *g = (*g).wrapping_add((*t).r#gen);
            (*t).r#use = g_serial;
            (*t).tex
        }
        2 if !(*a).rb.is_null() => {
            let r = (*a).rb;
            *g = (*g).wrapping_add((*r).r#gen);
            (*r).tex
        }
        _ => null_mut(),
    }
}
unsafe fn pixel_format(image: Id) -> usize {
    send!(image,c"pixelFormat";usize)
}

// Sampling keeps sRGB. Only framebuffer writes and destination blending
// switch between the two views of the same storage.
pub(super) unsafe fn color_attachment(a: *const att_t, image: Id) -> Id {
    if S.srgb != 0 || pixel_format(image) != MTLPixelFormatRGBA8Unorm_sRGB {
        return image;
    }
    let view = match (*a).kind {
        1 if !(*a).tex.is_null() => &raw mut (*(*a).tex).linear_rt,
        2 if !(*a).rb.is_null() => &raw mut (*(*a).rb).linear_rt,
        _ => return image,
    };
    if (*view).is_null() {
        *view = send!(image,c"newTextureViewWithPixelFormat:",usize=>MTLPixelFormatRGBA8Unorm;Id);
        if (*view).is_null() {
            die(c"[gl] cannot make the linear view of an sRGB colour attachment".as_ptr())
        }
    }
    *view
}
unsafe fn draw_attachment(f: *const fb_t, i: usize) -> *const att_t {
    if f.is_null() || (*f).draw[i] == 0 {
        return null();
    }
    &raw const (*f).col[(*f).draw[i] as usize - 1]
}
unsafe fn fb_gen(fb: u32) -> u64 {
    let f = fb_of(fb);
    if f.is_null() {
        return 0;
    }
    let mut generation = (*f).r#gen;
    for i in 0..NGL_COLORS {
        let a = draw_attachment(f, i);
        if !a.is_null() {
            att_tex(a, &mut generation);
        }
    }
    att_tex(&raw const (*f).depth, &mut generation);
    att_tex(&raw const (*f).stencil, &mut generation);
    generation
}
fn level_size(x: usize, level: i32) -> u32 {
    (x as u32).wrapping_shr(level as u32).max(1)
}
unsafe fn texture_size(t: Id, level: i32) -> (u32, u32) {
    (
        level_size(send!(t,c"width";usize), level),
        level_size(send!(t,c"height";usize), level),
    )
}
pub(super) unsafe extern "C" fn fb_size(fb: u32, w: *mut u32, h: *mut u32) {
    (*w, *h) = (0, 0);
    if fb == 0 {
        (*w, *h) = (g_win.w, g_win.h);
        return;
    }
    let f = fb_of(fb);
    if f.is_null() {
        return;
    }
    let mut a = if (*f).depth.kind != 0 {
        &raw const (*f).depth
    } else {
        &raw const (*f).stencil
    };
    for i in 0..NGL_COLORS {
        if (*f).col[i].kind != 0 {
            a = &raw const (*f).col[i];
            break;
        }
    }
    let t = att_tex(a, &mut 0);
    if !t.is_null() {
        (*w, *h) = texture_size(t, (*a).level)
    }
}
pub(super) unsafe extern "C" fn pass_end() {
    if !g_enc.is_null() {
        send!(g_enc,c"endEncoding";());
        take(&raw mut g_enc, null_mut());
    }
    P.open = 0;
    P.visibility = 0;
}

unsafe fn enc_reset() {
    E = GlEncoder {
        pso: null_mut(),
        dss: null_mut(),
        cull: -1,
        wind: -1,
        fill: -1,
        up: -1,
        vp: [0, 0, -1, 0],
        sc: [0, 0, -1, 0],
        sref: [-1, -1],
        pf: f32::NAN,
        pu: f32::NAN,
        dn: f32::NAN,
        df: f32::NAN,
        blend_c: [f32::NAN, 0., 0., 0.],
    };
}
unsafe fn depth_stencil(f: *mut fb_t, g: &mut u64) -> (Id, Id, i32, i32) {
    if S.fb == 0 {
        if g_win.made == 0 {
            let (mut w, mut h) = (0, 0);
            dm_vi_layer_size(&mut w, &mut h);
            win_make(
                if w > 0 { w as u32 } else { 1280 },
                if h > 0 { h as u32 } else { 720 },
            );
        }
        return (g_win.ds, g_win.ds, 0, 0);
    }
    if f.is_null() {
        return (null_mut(), null_mut(), 0, 0);
    }
    let mut d = att_tex(&raw const (*f).depth, g);
    let mut s = att_tex(&raw const (*f).stencil, g);
    let (mut dl, mut sl) = ((*f).depth.level, (*f).stencil.level);
    *g = g.wrapping_add((*f).r#gen);
    let (df, sf) = (pixel_format(d), pixel_format(s));
    if !matches!(
        df,
        MTLPixelFormatDepth32Float
            | MTLPixelFormatDepth16Unorm
            | MTLPixelFormatDepth32Float_Stencil8
    ) {
        d = null_mut()
    }
    if !matches!(
        sf,
        MTLPixelFormatDepth32Float_Stencil8 | MTLPixelFormatStencil8
    ) {
        s = null_mut()
    }
    // Metal requires both attachments for a combined depth/stencil format.
    if s.is_null() && df == MTLPixelFormatDepth32Float_Stencil8 {
        s = d;
        sl = dl
    } else if d.is_null() && sf == MTLPixelFormatDepth32Float_Stencil8 {
        d = s;
        dl = sl
    }
    (d, s, dl, sl)
}
unsafe fn attachment(desc: Id, image: Id, level: i32, clear: bool) {
    send!(desc,c"setTexture:",Id=>image;());
    send!(desc,c"setLevel:",usize=>level as usize;());
    send!(desc,c"setStoreAction:",usize=>MTLStoreActionStore;());
    send!(desc,c"setLoadAction:",usize=>if clear{MTLLoadActionClear}else{MTLLoadActionLoad};());
}
unsafe fn indexed(array: Id, i: usize) -> Id {
    send!(array,c"objectAtIndexedSubscript:",usize=>i;Id)
}

// A partial clear selects one draw buffer as output zero. Output locations
// are unchanged for a regular pass (only = -1).
unsafe fn pass_begin(only: i32) {
    let _pool = Pool::new();
    let cb = cb_get();
    let rp = send!(class(c"MTLRenderPassDescriptor"),c"renderPassDescriptor";Id);
    let mut generation = 0;
    let f = fb_of(S.fb);
    let (d, s, dl, sl) = depth_stencil(f, &mut generation);
    let pending = if g_pend_clear.fb == S.fb {
        g_pend_clear.bits as u32
    } else {
        0
    };
    let mut first: Option<(Id, i32)> = None;
    P.cpf = [0; NGL_COLORS];
    for (i, clear_color) in g_pend_clear.c.into_iter().enumerate() {
        if only >= 0 && only != i as i32 {
            continue;
        }
        let att = draw_attachment(f, i);
        let (c, level, slice) = if !att.is_null() {
            (
                color_attachment(att, att_tex(att, &mut generation)),
                (*att).level,
                (*att).face as usize,
            )
        } else if S.fb == 0 && i == 0 && S.default_draw != 0 {
            (win_color_attachment(), 0, 0)
        } else {
            continue;
        };
        if c.is_null() {
            continue;
        }
        let loc = if only < 0 { i } else { 0 };
        let desc = indexed(send!(rp,c"colorAttachments";Id), loc);
        let clear = pending & GL_COLOR_BUFFER_BIT != 0 && g_pend_clear.colors & (1 << i) != 0;
        attachment(desc, c, level, clear);
        if send!(c,c"textureType";usize) == MTLTextureType3D {
            send!(desc,c"setDepthPlane:",usize=>slice;());
        } else {
            send!(desc,c"setSlice:",usize=>slice;());
        }
        if clear {
            send!(desc,c"setClearColor:",[f64;4]=>clear_color.map(f64::from);());
        }
        P.cpf[loc] = pixel_format(c);
        first.get_or_insert((c, level));
    }
    if !d.is_null() {
        let depth = send!(rp,c"depthAttachment";Id);
        let clear = pending & GL_DEPTH_BUFFER_BIT != 0;
        attachment(depth, d, dl, clear);
        if clear {
            send!(depth,c"setClearDepth:",f64=>g_pend_clear.d;());
        }
    }
    if !s.is_null() {
        let stencil = send!(rp,c"stencilAttachment";Id);
        let clear = pending & GL_STENCIL_BUFFER_BIT != 0;
        attachment(stencil, s, sl, clear);
        if clear {
            send!(stencil,c"setClearStencil:",u32=>g_pend_clear.s as u32;());
        }
    }
    if g_pend_clear.fb == S.fb {
        g_pend_clear.bits = 0;
        g_pend_clear.colors = 0
    }
    let (any, lv) = first.unwrap_or(if !d.is_null() { (d, dl) } else { (s, sl) });
    if any.is_null() {
        red!("framebuffer %u has no usable attachment", S.fb);
        return;
    }
    (P.w, P.h) = texture_size(any, lv);
    if first.is_none() {
        send!(rp,c"setRenderTargetWidth:",usize=>P.w as usize;());
        send!(rp,c"setRenderTargetHeight:",usize=>P.h as usize;());
    }
    P.dpf = pixel_format(d);
    P.spf = pixel_format(s);
    let visibility = query_buffer();
    if !visibility.0.is_null() {
        send!(rp,c"setVisibilityResultBuffer:",Id=>visibility.0;());
    }
    store(
        &raw mut g_enc,
        send!(cb,c"renderCommandEncoderWithDescriptor:",Id=>rp;Id),
    );
    P.fb = S.fb;
    P.r#gen = generation;
    P.open = 1;
    g_n_pass.fetch_add(1, Ordering::Relaxed);
    P.visibility = i32::from(!visibility.0.is_null());
    query_count(true);
    enc_reset();
}
unsafe fn pass_ensure() -> bool {
    if P.open != 0 && P.fb == S.fb && (S.fb == 0 || fb_gen(S.fb) == P.r#gen) {
        return true;
    }
    pass_end();
    pass_begin(-1);
    P.open != 0
}
pub(super) unsafe extern "C" fn clears_flush() {
    if g_pend_clear.bits == 0 {
        return;
    }
    let keep = S.fb;
    S.fb = g_pend_clear.fb;
    pass_end();
    pass_begin(-1);
    pass_end();
    S.fb = keep;
}
// Flush only pending clears of this texture before an upload or generation
// of mipmaps. Delaying unrelated clears saves a separate render pass.
pub(super) unsafe extern "C" fn tex_clear_flush(t: *const tex_t) {
    if g_pend_clear.bits == 0 {
        return;
    }
    let f = fb_of(g_pend_clear.fb);
    if f.is_null() {
        return;
    }
    let mut hit = g_pend_clear.bits as u32 & (GL_DEPTH_BUFFER_BIT | GL_STENCIL_BUFFER_BIT) != 0
        && ((*f).depth.tex.cast_const() == t || (*f).stencil.tex.cast_const() == t);
    for i in 0..NGL_COLORS {
        if g_pend_clear.colors & (1 << i) != 0 {
            let a = draw_attachment(f, i);
            hit |= !a.is_null() && (*a).tex.cast_const() == t;
        }
    }
    if hit {
        clears_flush()
    }
}
unsafe extern "C" fn fb_trace(f: u32) {
    static mut ON: Option<bool> = None;
    let on = ON.unwrap_or_else(|| std::env::var_os("DM_GL_FBLOG").is_some());
    ON = Some(on);
    if on {
        let (mut w, mut h) = (0, 0);
        fb_size(f, &mut w, &mut h);
        log!(
            "bind framebuffer %u %ux%u (was %u) after %llu draws",
            f,
            w,
            h,
            S.fb,
            g_n_draw.load(Ordering::Relaxed)
        );
    }
}
unsafe extern "C" fn fb_destroy(f: *mut fb_t) {
    fb_release_attachments(f);
    free(f.cast());
}
pub(super) static mut fb_host: feo_gl_fb_host = unsafe {
    feo_gl_fb_host {
        frames: &raw mut g_fbs,
        nf: &raw mut g_nfbs,
        cf: &raw mut g_capfbs,
        buffers: &raw mut g_rbs,
        nr: &raw mut g_nrbs,
        cr: &raw mut g_caprbs,
        draw: &raw mut S.fb,
        read: &raw mut S.read_fb,
        render: &raw mut S.rb,
        pending: &raw const g_pend_clear.bits,
        pending_frame: &raw const g_pend_clear.fb,
        open: &raw const P.open,
        pass_frame: &raw const P.fb,
        create: name_new,
        ensure: name_at,
        texture: tex_of,
        init_texture: tex_init_params,
        assign: rb_bind_set,
        release: rb_release,
        set: att_set,
        destroy: fb_destroy,
        flush: clears_flush,
        end: pass_end,
        trace: fb_trace,
    }
};
pub(super) unsafe extern "C" fn fb_detach_obj(fb: u32, kind: i32, object: *const c_void) {
    feo_gl_fb_detach(&raw const fb_host, fb, kind, object);
}

// Descriptor keys cover all shader inputs and render targets. The program
// owns both successful pipeline states and negative cache entries.
unsafe fn new_pipeline(pd: Id, depth: usize, stencil: usize, err: &mut Id) -> Id {
    send!(pd,c"setDepthAttachmentPixelFormat:",usize=>depth;());
    send!(pd,c"setStencilAttachmentPixelFormat:",usize=>stencil;());
    send!(g_dev,c"newRenderPipelineStateWithDescriptor:error:",Id=>pd,*mut Id=>err;Id)
}
unsafe fn vertex_descriptor(vs: *const shinfo, plan: &feo_gl_pipeline) -> Id {
    let vd = send!(class(c"MTLVertexDescriptor"),c"vertexDescriptor";Id);
    let attributes = send!(vd,c"attributes";Id);
    let layouts = send!(vd,c"layouts";Id);
    for i in 0..(*vs).na as usize {
        let slot = (*(*vs).a.add(i)).slot as usize;
        let layout = &plan.layout[slot];
        let a = indexed(attributes, slot);
        let l = indexed(layouts, 30 - slot);
        send!(a,c"setFormat:",usize=>layout.format as usize;());
        send!(a,c"setOffset:",usize=>0;());
        send!(a,c"setBufferIndex:",usize=>30-slot;());
        send!(l,c"setStride:",usize=>layout.stride as usize;());
        send!(l,c"setStepFunction:",usize=>layout.step as usize;());
        if layout.step as usize != MTLVertexStepFunctionPerVertex {
            send!(l,c"setStepRate:",usize=>layout.rate as usize;());
        }
    }
    vd
}
unsafe fn make_pipeline(p: *mut prog_t, k: &pkey_t) -> Id {
    let _pool = Pool::new();
    let pd = Owned(send!(class(c"MTLRenderPipelineDescriptor"),c"new";Id));
    let fragment = if k.dpf == 0 && !(*p).no_depth.is_null() {
        (*p).no_depth
    } else {
        (*p).r#fn[1]
    };
    send!(pd.0,c"setVertexFunction:",Id=>(*p).r#fn[0];());
    send!(pd.0,c"setFragmentFunction:",Id=>fragment;());
    let mut plan: feo_gl_pipeline = zeroed();
    feo_gl_encoder_pipeline(k, i32::from(!(*p).r#fn[1].is_null()), &mut plan);
    send!(pd.0,c"setVertexDescriptor:",Id=>vertex_descriptor((*p).si[0],&plan);());
    let colors = send!(pd.0,c"colorAttachments";Id);
    for i in 0..NGL_COLORS {
        if k.cpf[i] == 0 {
            continue;
        }
        let ca = indexed(colors, i);
        send!(ca,c"setPixelFormat:",usize=>k.cpf[i] as usize;());
        send!(ca,c"setWriteMask:",usize=>plan.masks[i] as usize;());
        if plan.blend[i] != 0 {
            let [src, dst, sa, da] = plan.factors.map(usize::from);
            send!(ca,c"setBlendingEnabled:",bool=>true;());
            send!(ca,c"setSourceRGBBlendFactor:",usize=>src;());
            send!(ca,c"setDestinationRGBBlendFactor:",usize=>dst;());
            send!(ca,c"setSourceAlphaBlendFactor:",usize=>sa;());
            send!(ca,c"setDestinationAlphaBlendFactor:",usize=>da;());
            send!(ca,c"setRgbBlendOperation:",usize=>k.eqc as usize;());
            send!(ca,c"setAlphaBlendOperation:",usize=>k.eqa as usize;());
        }
    }
    let mut err = null_mut();
    let pso = new_pipeline(pd.0, k.dpf as usize, k.spf as usize, &mut err);
    if pso.is_null() {
        static mut FAILURES: u32 = 0;
        if FAILURES < 20 {
            FAILURES += 1;
            log!(
                "[RED] cannot build the pipeline (vs %s, fs %s): %s",
                (*(*p).si[0]).key.as_ptr(),
                (*(*p).si[1]).key.as_ptr(),
                error_text(err)
            );
        }
    } else {
        g_n_pso.fetch_add(1, Ordering::Relaxed);
    }
    pso
}
unsafe fn pso_get(p: *mut prog_t, k: &pkey_t) -> Id {
    for i in 0..(*p).npc as usize {
        let entry = &*(*p).pc.add(i);
        if entry.k == *k {
            return entry.pso;
        }
    }
    let pso = make_pipeline(p, k);
    if (*p).npc == (*p).cappc {
        let capacity = if (*p).cappc == 0 {
            4
        } else {
            (*p).cappc.saturating_mul(2)
        };
        let pc = realloc((*p).pc.cast(), capacity as usize * size_of::<pent_t>());
        if pc.is_null() || capacity == (*p).npc {
            die(c"[gl] cannot grow pipeline cache".as_ptr())
        }
        (*p).pc = pc.cast();
        (*p).cappc = capacity;
    }
    (*p).pc.add((*p).npc as usize).write(pent_t { k: *k, pso });
    (*p).npc += 1;
    pso
}

// These three small caches borrow their hits and adopt +1 objects. A miss
// beyond capacity still returns a usable object through the draw's pool.
struct Cache<K, const N: usize> {
    keys: [K; N],
    values: [Id; N],
    count: usize,
}
impl<K: Copy + Eq, const N: usize> Cache<K, N> {
    fn get(&self, k: K) -> Id {
        self.keys[..self.count]
            .iter()
            .position(|x| *x == k)
            .map_or(null_mut(), |i| self.values[i])
    }
    unsafe fn insert(&mut self, k: K, value: Id) -> Id {
        if self.count >= N {
            return autorelease(value);
        }
        self.keys[self.count] = k;
        self.values[self.count] = value;
        self.count += 1;
        value
    }
    unsafe fn clear(&mut self) {
        for value in &mut self.values[..self.count] {
            take(value, null_mut());
        }
        self.count = 0;
    }
}
static mut DEPTH: Cache<dkey, 128> = unsafe { zeroed() };
static mut CLEAR_PIPELINE: Cache<u64, 16> = unsafe { zeroed() };
static mut CLEAR_DEPTH: Cache<u32, 32> = unsafe { zeroed() };

unsafe fn dss_get(key: dkey) -> Id {
    let cache = &raw mut DEPTH;
    let hit = (*cache).get(key);
    if !hit.is_null() {
        return hit;
    }
    let mut metal = key;
    feo_gl_encoder_depth(&mut metal);
    let d = Owned(send!(class(c"MTLDepthStencilDescriptor"),c"new";Id));
    if metal.dt != 0 {
        send!(d.0,c"setDepthCompareFunction:",usize=>metal.df as usize;());
        send!(d.0,c"setDepthWriteEnabled:",bool=>metal.dm!=0;());
    }
    if metal.st != 0 {
        for (i, f) in metal.f.iter().enumerate() {
            let s = Owned(send!(class(c"MTLStencilDescriptor"),c"new";Id));
            send!(s.0,c"setStencilCompareFunction:",usize=>f.sf as usize;());
            send!(s.0,c"setStencilFailureOperation:",usize=>f.s1 as usize;());
            send!(s.0,c"setDepthFailureOperation:",usize=>f.s2 as usize;());
            send!(s.0,c"setDepthStencilPassOperation:",usize=>f.s3 as usize;());
            send!(s.0,c"setReadMask:",u32=>f.rm;());
            send!(s.0,c"setWriteMask:",u32=>f.wm;());
            if i == 0 {
                send!(d.0,c"setFrontFaceStencil:",Id=>s.0;());
            } else {
                send!(d.0,c"setBackFaceStencil:",Id=>s.0;());
            }
        }
    }
    let st = send!(g_dev,c"newDepthStencilStateWithDescriptor:",Id=>d.0;Id);
    if (*cache).count == 128 {
        red!("more than 128 depth / stencil states");
    }
    (*cache).insert(key, st)
}

// Compatibility profile draws use the GL 1.x matrix stacks and texture
// environment. The aliased inputs are vertex 0, color 3 and coordinates 8.
#[derive(Clone, Copy)]
#[repr(C)]
pub(super) struct feo_fixed {
    pub(super) modelview: ff_stack,
    pub(super) projection: ff_stack,
    pub(super) texture: [ff_stack; FF_UNITS],
    pub(super) mode: u32,
    pub(super) color: [f32; 4],
    pub(super) client_unit: i32,
    pub(super) tex2d: u32,
    pub(super) env: [u32; FF_UNITS],
    pub(super) envc: [[f32; 4]; FF_UNITS],
    pub(super) atest: u8,
    pub(super) afunc: u32,
    pub(super) aref: f32,
}
const _: () = {
    assert!(size_of::<ff_stack>() == 2052 && size_of::<feo_fixed>() == 20720);
    assert!(offset_of!(feo_fixed, mode) == 20520 && offset_of!(feo_fixed, tex2d) == 20544);
    assert!(offset_of!(feo_fixed, envc) == 20580 && offset_of!(feo_fixed, afunc) == 20712);
    assert!(
        size_of::<feo_fixed_image>() == 36 && size_of::<ff_vu>() == 144 && size_of::<ff_fu>() == 48
    );
};
pub(super) static mut F: feo_fixed = unsafe { zeroed() };
static mut g_ffp: prog_t = unsafe { zeroed() };
static mut g_ffsi: [shinfo; 2] = unsafe { zeroed() };
static mut g_ffa: [shattr; 3] = unsafe { zeroed() };
static mut g_ff_failed: bool = false;
pub(super) static mut g_ctx_fixed: i32 = 0;
pub(super) static mut g_ctx_profile: i32 = 1;
pub(super) static mut g_ctx_es: *const gl_es_version = null();

const fn es_version(
    major: i32,
    minor: i32,
    ver: &'static CStr,
    glsl: Option<&'static CStr>,
) -> gl_es_version {
    gl_es_version {
        major,
        minor,
        version: ver.as_ptr(),
        glsl: match glsl {
            Some(s) => s.as_ptr(),
            None => null(),
        },
    }
}
pub(super) static mut g_es_versions: [gl_es_version; 6] = [
    es_version(1, 0, c"OpenGL ES-CM 1.0", None),
    es_version(1, 1, c"OpenGL ES-CM 1.1", None),
    es_version(2, 0, c"OpenGL ES 2.0", Some(c"OpenGL ES GLSL ES 1.00")),
    es_version(3, 0, c"OpenGL ES 3.0", Some(c"OpenGL ES GLSL ES 3.00")),
    es_version(3, 1, c"OpenGL ES 3.1", Some(c"OpenGL ES GLSL ES 3.10")),
    es_version(3, 2, c"OpenGL ES 3.2", Some(c"OpenGL ES GLSL ES 3.20")),
];
pub(super) unsafe extern "C" fn ff_init(f: *mut feo_fixed) {
    feo_gl_fixed_init(f)
}
unsafe fn ff_current(index: usize) -> *const f32 {
    static DEFAULT: [f32; 4] = [0., 0., 0., 1.];
    if index == 3 {
        (&raw const F.color).cast()
    } else {
        DEFAULT.as_ptr()
    }
}

unsafe fn fixed_texture() -> Option<(*mut tex_t, *mut so_t)> {
    let t = S.units[0].t2d.obj;
    if F.tex2d & 1 == 0 || t.is_null() {
        return None;
    }
    let so = S.units[0].samp.obj;
    let minf = if so.is_null() {
        (*t).sp.minf
    } else {
        (*so).sp.minf
    };
    let image = feo_fixed_image {
        fmt: (*t).fmt,
        w: (*t).w,
        h: (*t).h,
        defined: (*t).defined as u32,
        slevels: (*t).slevels,
        made: (*t).made,
        levels: (*t).levels,
        maxlv: (*t).maxlv,
        minf,
    };
    (feo_gl_fixed_complete(image) != 0).then_some((t, so))
}
unsafe fn ff_bind() {
    let e = g_enc;
    let (texture, sampler, fmt, ifmt) = match fixed_texture() {
        Some((t, so)) if !(*t).tex.is_null() => {
            (*t).r#use = g_serial;
            ((*t).tex, tex_sampler(t, so), (*t).fmt, (*t).ifmt)
        }
        _ => (g_tex0, g_samp0, -1, 0),
    };
    let mut v: ff_vu = zeroed();
    let mut f: ff_fu = zeroed();
    feo_gl_fixed_bind(&raw const F, S.psize, fmt, ifmt, &mut v, &mut f);
    if F.tex2d & !1 != 0 {
        red!(
            "GL_TEXTURE_2D enabled on texture unit %d: the fixed pipeline textures from unit 0 only",
            (F.tex2d & !1).trailing_zeros()
        );
    }
    send!(e,c"setVertexBytes:length:atIndex:",*const ff_vu=>&v,usize=>size_of::<ff_vu>(),usize=>0;());
    send!(e,c"setFragmentBytes:length:atIndex:",*const ff_fu=>&f,usize=>size_of::<ff_fu>(),usize=>0;());
    send!(e,c"setFragmentTexture:atIndex:",Id=>texture,usize=>0;());
    send!(e,c"setFragmentSamplerState:atIndex:",Id=>sampler,usize=>0;());
}
unsafe fn ff_prog() -> *mut prog_t {
    if g_ffp.linked == 0 {
        if g_ff_failed {
            return null_mut();
        }
        let mut err = null_mut();
        let lib = host_msl_lib(g_dev, null_mut(), c"gl_ff".as_ptr(), &mut err);
        let vs = send!(lib,c"newFunctionWithName:",Id=>ns(c"ff_vs");Id);
        let fs = send!(lib,c"newFunctionWithName:",Id=>ns(c"ff_fs");Id);
        if vs.is_null() || fs.is_null() {
            objc_release(vs);
            objc_release(fs);
            g_ff_failed = true;
            log!(
                "[RED] the fixed pipeline's shaders (gl_ff) do not load: %s",
                error_text(err)
            );
            return null_mut();
        }
        for (i, (name, slot)) in [
            (c"gl_Vertex", 0),
            (c"gl_Color", 3),
            (c"gl_MultiTexCoord0", 8),
        ]
        .into_iter()
        .enumerate()
        {
            let a = &raw mut g_ffa[i];
            ptr::copy_nonoverlapping(
                name.as_ptr(),
                (&raw mut (*a).name).cast(),
                name.to_bytes_with_nul().len(),
            );
            (*a).slot = slot;
            (*a).r#type = T_VEC4;
        }
        for st in [0, 1] {
            let s = &raw mut g_ffsi[st];
            let key = c"fixed-function";
            ptr::copy_nonoverlapping(
                key.as_ptr(),
                (&raw mut (*s).key).cast(),
                key.to_bytes_with_nul().len(),
            );
            (*s).frag = st as i32;
            (*s).ub_slot = 0;
            g_ffp.si[st] = s;
        }
        g_ffsi[0].na = 3;
        g_ffsi[0].a = (&raw mut g_ffa).cast();
        g_ffp.r#fn = [vs, fs];
        g_ffp.amap = std::array::from_fn(|i| i as i8);
        g_ffp.serial = u32::MAX;
        g_ffp.linked = 1;
        log!("fixed pipeline: the first draw with no program current");
    }
    if let Some((t, _)) = fixed_texture()
        && (*t).made == 0
    {
        tex_make(t, 0);
    }
    &raw mut g_ffp
}

unsafe fn enc_state() {
    let e = g_enc;
    let mut changes: feo_gl_changes = zeroed();
    let dirty = feo_gl_encoder_changes(&raw const S, &raw const P, &raw mut E, &mut changes);
    if dirty & FEO_VIEWPORT != 0 {
        send!(e,c"setViewport:",MTLViewport=>changes.viewport;());
    }
    if dirty & FEO_SCISSOR != 0 {
        send!(e,c"setScissorRect:",MTLScissorRect=>changes.scissor;());
    }
    if dirty & FEO_BOTH_FACES != 0 {
        red!("culling front and back faces not implemented");
    }
    if dirty & FEO_CULL != 0 {
        send!(e,c"setCullMode:",usize=>E.cull as usize;());
    }
    if dirty & FEO_WIND != 0 {
        send!(e,c"setFrontFacingWinding:",usize=>E.wind as usize;());
    }
    if dirty & FEO_FILL != 0 {
        send!(e,c"setTriangleFillMode:",usize=>if E.fill!=0{MTLTriangleFillModeLines}else{MTLTriangleFillModeFill};());
    }
    if dirty & FEO_BIAS != 0 {
        send!(e,c"setDepthBias:slopeScale:clamp:",f32=>E.pu,f32=>E.pf,f32=>0.;());
    }
    if dirty & FEO_STENCIL != 0 {
        send!(e,c"setStencilFrontReferenceValue:backReferenceValue:",u32=>E.sref[0] as u32,u32=>E.sref[1] as u32;());
    }
    if dirty & FEO_BLEND != 0 {
        let [r, g, b, a] = E.blend_c;
        send!(e,c"setBlendColorRed:green:blue:alpha:",f32=>r,f32=>g,f32=>b,f32=>a;());
    }
    let ds = dss_get(changes.depth);
    if ds != E.dss {
        E.dss = ds;
        send!(e,c"setDepthStencilState:",Id=>ds;());
    }
}

// A short uniform binding can represent only the live part of a large
// matrix array. Pad the rest with zeroes in the current transient arena.
fn block_range(size: usize, offset: usize, binding_size: usize) -> usize {
    let remaining = size.saturating_sub(offset);
    if binding_size == 0 {
        remaining
    } else {
        remaining.min(binding_size)
    }
}
unsafe fn buffer_bytes(buffer: Id) -> *mut u8 {
    send!(buffer,c"contents";*mut u8)
}
unsafe fn blk_buffer(b: &pblk_t) -> (Id, usize) {
    let point = S.ubo[b.binding as usize];
    let x = point.buf.obj;
    let off = point.off as usize;
    let mut len = 0;
    if !x.is_null() {
        (*x).r#use = g_serial;
    }
    if !x.is_null() && !(*x).mb.is_null() {
        len = block_range((*x).size, off, point.size as usize);
        if len >= b.size as usize {
            return ((*x).mb, off);
        }
    } else {
        red!(
            "uniform block %s: no buffer at binding point %d (zeros)",
            b.name.as_ptr(),
            b.binding
        );
    }
    let mut mo = 0;
    let mb = arena_alloc(b.size as usize, &mut mo);
    let dst = buffer_bytes(mb).add(mo);
    if len > 0 {
        ptr::copy_nonoverlapping(buffer_bytes((*x).mb).add(off), dst, len)
    }
    ptr::write_bytes(dst.add(len), 0, b.size as usize - len);
    (mb, mo)
}

// Metal argument buffers do not retain samplers. Retain them as a set up
// to completion, skipping most Objective-C calls with the small fast list.
unsafe fn cb_keep_sampler(sm: Id) {
    let fast = (&raw const g_cb_smp_fast).cast::<Id>();
    if std::slice::from_raw_parts(fast, g_cb_smp_n).contains(&sm) {
        return;
    }
    if g_cb_smp_n < 16 {
        g_cb_smp_fast[g_cb_smp_n] = sm;
        g_cb_smp_n += 1;
    }
    if g_cb_samplers.is_null() {
        g_cb_samplers = send!(class(c"NSMutableSet"),c"new";Id);
    }
    send!(g_cb_samplers,c"addObject:",Id=>sm;());
}
struct ResourceBatch {
    stage: usize,
    resources: [Id; 64],
    n: usize,
}
impl ResourceBatch {
    fn new(stage: usize) -> Self {
        Self {
            stage,
            resources: [null_mut(); 64],
            n: 0,
        }
    }
    unsafe fn flush(&mut self, e: Id) {
        if self.n != 0 {
            send!(e,c"useResources:count:usage:stages:",*const Id=>self.resources.as_ptr(),usize=>self.n,usize=>MTLResourceUsageRead,usize=>self.stage;());
            self.n = 0;
        }
    }
    unsafe fn push(&mut self, e: Id, resource: Id) {
        if self.resources[..self.n].contains(&resource) {
            return;
        }
        if self.n == self.resources.len() {
            self.flush(e)
        }
        self.resources[self.n] = resource;
        self.n += 1;
    }
}

unsafe fn bind_stage(p: *mut prog_t, e: Id, st: usize, batch: &mut ResourceBatch) {
    let ae = (*p).ae[st];
    if ae.is_null() {
        return;
    }
    let si = &*(*p).si[st];
    let length = send!(ae,c"encodedLength";usize);
    let mut offset = 0;
    let ab = arena_alloc(length, &mut offset);
    ptr::write_bytes(buffer_bytes(ab).add(offset), 0, length);
    send!(ae,c"setArgumentBuffer:offset:",Id=>ab,usize=>offset;());
    if st == 0 {
        send!(e,c"setVertexBuffer:offset:atIndex:",Id=>ab,usize=>offset,usize=>si.arg_slot as usize;());
    } else {
        send!(e,c"setFragmentBuffer:offset:atIndex:",Id=>ab,usize=>offset,usize=>si.arg_slot as usize;());
    }
    if si.ub_slot < 0 || si.ub_size <= 0 {
        return;
    }
    if (*p).ub_serial[st] != g_serial || (*p).ub_written_gen[st] != (*p).ub_gen[st] {
        let len = si.ub_size as usize;
        let mb = arena_alloc(len, &raw mut (*p).ub_off[st]);
        store(&raw mut (*p).ub_buf[st], mb);
        ptr::copy_nonoverlapping((*p).ub[st], buffer_bytes(mb).add((*p).ub_off[st]), len);
        (*p).ub_serial[st] = g_serial;
        (*p).ub_written_gen[st] = (*p).ub_gen[st];
    }
    let mb = (*p).ub_buf[st];
    send!(ae,c"setBuffer:offset:atIndex:",Id=>mb,usize=>(*p).ub_off[st],usize=>si.ub_slot as usize;());
    batch.push(e, mb);
}

fn sampler_target(ty: u8) -> u32 {
    match ty {
        T_SAMPCUBE => GL_TEXTURE_CUBE_MAP,
        T_SAMP3D => GL_TEXTURE_3D,
        T_SAMP2DARR => GL_TEXTURE_2D_ARRAY,
        T_SAMPBUF => GL_TEXTURE_BUFFER,
        _ => GL_TEXTURE_2D,
    }
}

unsafe fn resolve_sampler(serial: u32, u: &puni_t, k: usize) -> (Id, Id) {
    let unit = if u.count == 0 {
        u.unit
    } else {
        *u.array_units.add(k)
    };
    let unit = if (0..NUNITS as i32).contains(&unit) {
        unit
    } else {
        0
    };
    let target = sampler_target(u.r#type);
    let slot = unit_slot(unit, target);
    let t = if slot.is_null() {
        null_mut()
    } else {
        (*slot).obj
    };
    let mut sm = g_samp0;
    let mut tx = if target == GL_TEXTURE_BUFFER {
        texture_buffer(t)
    } else if !t.is_null() && ((*t).made != 0 || tex_make(t, 0) != 0) && !(*t).tex.is_null() {
        sm = tex_sampler(t, S.units[unit as usize].samp.obj);
        (*t).r#use = g_serial;
        (*t).tex
    } else {
        null_mut()
    };
    if tx.is_null() {
        tx = match u.r#type {
            T_SAMPCUBE => g_cube0,
            T_SAMP3D => g_tex3d0,
            T_SAMP2DARR => g_arr0,
            T_USAMP2D => g_uint0,
            _ => g_tex0,
        };
    }
    if tx == g_tex0 && t.is_null() {
        static mut ENABLED: Option<bool> = None;
        let enabled = ENABLED.unwrap_or_else(|| std::env::var_os("DM_GL_DRAWLOG").is_some());
        ENABLED = Some(enabled);
        if enabled {
            static mut MISSING: Seen<(u32, i32), 64> = unsafe { zeroed() };
            let seen = &raw mut MISSING;
            if (*seen).insert((serial, unit)) {
                log!(
                    "program %u sampler %s (unit %d) has no texture: drawing the 1x1 black placeholder",
                    serial,
                    u.name.as_ptr(),
                    unit
                );
            }
        }
    }
    (tx, sm)
}
unsafe fn bind_uniforms_textures(p: *mut prog_t) {
    let e = g_enc;
    let mut batches = [
        ResourceBatch::new(MTLRenderStageVertex),
        ResourceBatch::new(MTLRenderStageFragment),
    ];
    for (st, batch) in batches.iter_mut().enumerate() {
        bind_stage(p, e, st, batch)
    }
    for i in 0..(*p).nblk as usize {
        let b = &*(*p).blk.add(i);
        let (mb, mo) = blk_buffer(b);
        for (st, batch) in batches.iter_mut().enumerate() {
            if b.slot[st] < 0 {
                continue;
            }
            send!((*p).ae[st],c"setBuffer:offset:atIndex:",Id=>mb,usize=>mo,usize=>b.slot[st] as usize;());
            batch.push(e, mb);
        }
    }
    for i in 0..(*p).nu as usize {
        let u = &*(*p).u.add(i);
        if is_samp(u.r#type as i32) == 0 {
            continue;
        }
        for k in 0..u.count.max(1) as usize {
            let (tx, sm) = resolve_sampler((*p).serial, u, k);
            for (st, batch) in batches.iter_mut().enumerate() {
                if k >= u.samp_count[st] as usize {
                    continue;
                }
                let ae = (*p).ae[st];
                send!(ae,c"setTexture:atIndex:",Id=>tx,usize=>u.slot[st] as usize+k;());
                if u.sampler[st] >= 0 && !sm.is_null() {
                    send!(ae,c"setSamplerState:atIndex:",Id=>sm,usize=>u.sampler[st] as usize+k;());
                    cb_keep_sampler(sm);
                }
                batch.push(e, tx);
            }
        }
    }
    for batch in &mut batches {
        batch.flush(e)
    }
}

// Small bounded sets for one-time diagnostics, all protected by the context
// lock. No object names or host pointers are allocated for draw logging.
struct Seen<T, const N: usize> {
    entries: [T; N],
    n: usize,
}
impl<T: PartialEq, const N: usize> Seen<T, N> {
    fn insert(&mut self, item: T) -> bool {
        if self.n == N || self.entries[..self.n].contains(&item) {
            return false;
        }
        self.entries[self.n] = item;
        self.n += 1;
        true
    }
}
fn destination(base: *mut u8, capacity: usize, offset: usize, len: usize) -> Option<*mut u8> {
    let address = base.wrapping_add(offset);
    (!base.is_null()
        && offset <= capacity
        && len <= capacity - offset
        && address.cast::<u32>().is_aligned())
    .then_some(address)
}
unsafe fn gl_draw_destination(buffer: Id, offset: usize, len: usize) -> Option<*mut u8> {
    let dst = destination(
        buffer_bytes(buffer),
        send!(buffer,c"length";usize),
        offset,
        len,
    );
    if dst.is_none() {
        red!("draw: transient buffer allocation failed (%zu bytes)", len);
    }
    dst
}

#[derive(Clone, Copy, Default)]
struct VertexSource {
    buffer: Id,
    offset: usize,
}
unsafe fn vertex_sources(
    draw: *mut feo_gl_span,
    v: *mut vao_t,
    p: *mut prog_t,
    vs: &shinfo,
    key: &pkey_t,
) -> Option<[VertexSource; 16]> {
    let mut staging = [VertexSource::default(); 16];
    for i in 0..vs.na as usize {
        let s = (*vs.a.add(i)).slot as usize;
        let gi = (*p).amap[s] as usize;
        let a = &(*v).a[gi];
        if a.on == 0 {
            continue;
        }
        let vb = &*vb_of(v, gi as i32);
        if key.vf[s] == 0 || key.stride[s] & 3 != 0 {
            red!(
                "vertex attribute %d: type %#x size %d stride %d not mapped",
                gi as i32,
                a.r#type,
                a.size as i32,
                vb.stride
            );
            return None;
        }
        let b = vb.buf.obj;
        if !b.is_null() && !(*b).mb.is_null() {
            continue;
        }
        if vb.buf.name != 0 {
            g_sk_attr.fetch_add(1, Ordering::Relaxed);
            red!(
                "vertex attribute %d reads a buffer with no data (%u)",
                gi as i32,
                vb.buf.name
            );
            return None;
        }
        if vb.client == 0 {
            g_sk_attr.fetch_add(1, Ordering::Relaxed);
            red!(
                "vertex attribute %d reads a binding with no buffer",
                gi as i32
            );
            return None;
        }
        let mut copy: feo_gl_copy = zeroed();
        if feo_gl_draw_layout(draw, a, vb, key.stride[s], &mut copy) == 0 {
            g_sk_attr.fetch_add(1, Ordering::Relaxed);
            red!(
                "vertex attribute %d: client array vertices %lld..%lld (%zu bytes) out of range",
                gi as i32,
                copy.lo,
                copy.hi,
                copy.len
            );
            return None;
        }
        let offset = &mut staging[s].offset;
        let mb = arena_alloc(copy.len, offset);
        let Some(dst) = gl_draw_destination(mb, *offset, copy.len) else {
            g_sk_attr.fetch_add(1, Ordering::Relaxed);
            return None;
        };
        feo_gl_draw_copy(&copy, dst);
        staging[s].buffer = mb;
    }
    Some(staging)
}
unsafe fn bind_vertices(p: *mut prog_t, v: *mut vao_t, vs: &shinfo, staging: &[VertexSource; 16]) {
    let e = g_enc;
    if vs.clip != 0 {
        let mut mask = 0u32;
        for (i, enabled) in S.clip.into_iter().enumerate() {
            mask |= (enabled as u32) << i
        }
        send!(e,c"setVertexBytes:length:atIndex:",*const u32=>&mask,usize=>4,usize=>1;());
    }
    for i in 0..vs.na as usize {
        let slot = (*vs.a.add(i)).slot as usize;
        let gi = (*p).amap[slot] as usize;
        let a = &(*v).a[gi];
        if a.on == 0 {
            let value = if p == &raw mut g_ffp {
                ff_current(gi)
            } else {
                (&raw const S.va[gi]).cast()
            };
            send!(e,c"setVertexBytes:length:atIndex:",*const f32=>value,usize=>16,usize=>30-slot;());
            continue;
        }
        let mut src = staging[slot];
        if src.buffer.is_null() {
            let vb = &*vb_of(v, gi as i32);
            let b = vb.buf.obj;
            (*b).r#use = g_serial;
            src.buffer = (*b).mb;
            src.offset = vb.off.wrapping_add(a.rel as u64) as usize;
        }
        send!(e,c"setVertexBuffer:offset:atIndex:",Id=>src.buffer,usize=>src.offset,usize=>30-slot;());
    }
}
unsafe fn draw_setup(draw: *mut feo_gl_span) -> bool {
    let p = if S.prog != 0 {
        prog_of(S.prog)
    } else if g_ctx_fixed != 0 {
        ff_prog()
    } else {
        null_mut()
    };
    if p.is_null() || (*p).linked == 0 {
        g_sk_prog.fetch_add(1, Ordering::Relaxed);
        red!("draw with no usable program (%u)", S.prog);
        return false;
    }
    if !pass_ensure() {
        g_sk_pass.fetch_add(1, Ordering::Relaxed);
        return false;
    }
    let mut k: pkey_t = zeroed();
    let v = cur_vao();
    let vs = &*(*p).si[0];
    let fixed = p == &raw mut g_ffp;
    if feo_gl_encoder_key(
        &mut k,
        &raw const S,
        &raw const P,
        v,
        (*p).amap.as_ptr(),
        vs.a,
        vs.na,
        i32::from(fixed),
    ) == 0
    {
        return false;
    }
    let Some(staging) = vertex_sources(draw, v, p, vs, &k) else {
        return false;
    };
    let pso = pso_get(p, &k);
    if pso.is_null() {
        g_sk_pso.fetch_add(1, Ordering::Relaxed);
        return false;
    }
    if pso != E.pso {
        E.pso = pso;
        send!(g_enc,c"setRenderPipelineState:",Id=>pso;());
    }
    enc_state();
    bind_vertices(p, v, vs, &staging);
    if fixed {
        ff_bind()
    } else {
        bind_uniforms_textures(p)
    }
    g_n_draw.fetch_add(1, Ordering::Relaxed);
    if let Some(n) = next_draw_log() {
        trace_draw(n, p, draw);
    }
    true
}

// DM_GL_DRAWLOG=<count>[:<seconds>] logs the first draws after the delay.
unsafe fn next_draw_log() -> Option<i64> {
    static mut LIMIT: Option<i64> = None;
    static mut START: f64 = 0.;
    static mut LOGGED: i64 = 0;
    let max = match LIMIT {
        Some(n) => n,
        None => {
            let s = std::env::var("DM_GL_DRAWLOG").unwrap_or_default();
            let (count, delay) = s.split_once(':').unwrap_or((&s, "0"));
            let n = count.trim().parse::<i64>().unwrap_or(0);
            LIMIT = Some(n);
            START = now_ns() as f64 * 1e-9 + delay.trim().parse::<i64>().unwrap_or(0) as f64;
            n
        }
    };
    if LOGGED < max && now_ns() as f64 * 1e-9 >= START {
        LOGGED += 1;
        Some(LOGGED)
    } else {
        None
    }
}
unsafe fn trace_draw(n: i64, p: *mut prog_t, draw: *const feo_gl_span) {
    use std::fmt::Write as _;
    let t = fb_color(S.fb, 0, &mut 0, &mut 0);
    let att = draw_attachment(fb_of(S.fb), 0);
    let name = if att.is_null() { 0 } else { (*att).name };
    let kind = if (*draw).width == 0 {
        c"array"
    } else {
        c"indexed"
    };
    log!(
        "draw %ld: framebuffer %u (colour tex %u) target %ux%u viewport %d,%d %dx%d scissor %d,%d %dx%d program %u blend %d mode %#x %s %d x%d",
        n,
        S.fb,
        name,
        send!(t,c"width";usize) as u32,
        send!(t,c"height";usize) as u32,
        S.vp[0],
        S.vp[1],
        S.vp[2],
        S.vp[3],
        S.sc[0],
        S.sc[1],
        S.sc[2],
        S.sc[3],
        S.prog,
        S.blend as i32,
        (*draw).mode,
        kind.as_ptr(),
        (*draw).count,
        (*draw).instances
    );
    let (vs, fs) = (&*(*p).si[0], &*(*p).si[1]);
    static mut DUMPED: Seen<u32, 32> = unsafe { zeroed() };
    let seen = &raw mut DUMPED;
    if (*seen).insert((*p).serial) {
        log!(
            "program %u blocks: vertex slot %d size %u, fragment slot %d size %u; %d uniforms:",
            (*p).serial,
            vs.ub_slot,
            vs.ub_size,
            fs.ub_slot,
            fs.ub_size,
            (*p).nu
        );
        for i in 0..(*p).nu as usize {
            let u = &*(*p).u.add(i);
            log!(
                "   uniform %s type %u count %u unit %d (offset vertex %d fragment %d)",
                u.name.as_ptr(),
                u.r#type as u32,
                u.count as u32,
                u.unit,
                u.off[0],
                u.off[1]
            );
        }
    }
    let mut samplers = String::new();
    let units = std::slice::from_raw_parts((&raw const S.units).cast::<feo_gl_texture_unit>(), 16);
    for (i, unit) in units.iter().enumerate() {
        let slot = unit.t2d;
        if slot.obj.is_null() || (*slot.obj).tex.is_null() {
            continue;
        }
        let t = (*slot.obj).tex;
        if !samplers.is_empty() {
            samplers.push_str(", ")
        }
        let _ = write!(
            samplers,
            "{i}: tex {} {}x{} fmt {}",
            slot.name,
            send!(t,c"width";usize),
            send!(t,c"height";usize),
            pixel_format(t)
        );
    }
    samplers.push('\0');
    log!("   samplers %s", samplers.as_ptr());
    let va = cur_vao();
    for i in 0..vs.na.clamp(0, 8) as usize {
        let s = (*vs.a.add(i)).slot as usize;
        let gi = (*p).amap[s] as usize;
        let a = &(*va).a[gi];
        let vb = &*vb_of(va, gi as i32);
        if a.on == 0 || !(1..=4).contains(&a.size) {
            continue;
        }
        let b = vb.buf.obj;
        let at = vb.off.wrapping_add(a.rel as u64) as usize;
        let (base, available) = if !b.is_null() && !(*b).mb.is_null() {
            (
                buffer_bytes((*b).mb).wrapping_add(at),
                (*b).size.saturating_sub(at),
            )
        } else if vb.client != 0 {
            (at as *mut u8, usize::MAX)
        } else {
            (null_mut(), 0)
        };
        if base.is_null() {
            log!("   attribute %d: no data", gi as i32);
            continue;
        }
        let stride = vb.stride as usize;
        let mut vertices = String::new();
        for k in 0..(*draw).count.min(3) as usize {
            let pos = k.saturating_mul(stride);
            // Inspect whole floats only within the element or its padding.
            let bytes = available.saturating_sub(pos).min(if stride > 0 {
                stride
            } else {
                a.size as usize * 4
            });
            if bytes < 4 {
                break;
            }
            vertices.push_str(" (");
            for j in 0..(a.size as usize).min(bytes / 4) {
                if j > 0 {
                    vertices.push(' ')
                }
                let f = base.add(pos + j * 4).cast::<f32>().read_unaligned();
                let _ = write!(vertices, "{f:.4}");
            }
            vertices.push(')');
        }
        vertices.push('\0');
        let kind = if vb.buf.name != 0 {
            c"buffer"
        } else {
            c"client memory"
        };
        log!(
            "   attribute %d: size %d type %#x stride %zu %s, first 3 vertices%s",
            gi as i32,
            a.size as i32,
            a.r#type,
            stride,
            kind.as_ptr(),
            vertices.as_ptr()
        );
    }
}

unsafe extern "C" fn gl_encode_span(buffer: Id, draw: *mut feo_gl_span) {
    let _pool = Pool::new();
    if !draw_setup(draw) {
        return;
    }
    let d = &*draw;
    let pt = d.primitive as usize;
    let inst = d.instances as usize;
    if d.allocation == 0 && d.width == 0 {
        send!(g_enc,c"drawPrimitives:vertexStart:vertexCount:instanceCount:",
            usize=>pt,usize=>d.base as usize,usize=>d.count as usize,usize=>inst;());
        return;
    }
    let mut off = d.offset;
    let (b, n, index_type) = if d.allocation != 0 {
        let b = arena_alloc(d.allocation, &mut off);
        let Some(dst) = gl_draw_destination(b, off, d.allocation) else {
            return;
        };
        let n = feo_gl_draw_write(draw, dst.cast());
        if n == 0 {
            return;
        }
        (b, n, MTLIndexTypeUInt32)
    } else {
        let eb = buffer.cast::<buf_t>();
        (*eb).r#use = g_serial;
        (
            (*eb).mb,
            d.count,
            if d.width == 2 {
                MTLIndexTypeUInt16
            } else {
                MTLIndexTypeUInt32
            },
        )
    };
    if d.width != 0 {
        send!(g_enc,c"drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:instanceCount:baseVertex:baseInstance:",
            usize=>pt,usize=>n as usize,usize=>index_type,Id=>b,usize=>off,usize=>inst,isize=>d.base as isize,usize=>0;());
    } else {
        send!(g_enc,c"drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:instanceCount:",
            usize=>pt,usize=>n as usize,usize=>index_type,Id=>b,usize=>off,usize=>inst;());
    }
}
unsafe fn gl_submit(r: &feo_gl_request, eb: *mut buf_t) {
    match feo_gl_draw_submit(r, eb.cast(), gl_encode_span) {
        1 => red!("glDrawElements: indices outside their buffer"),
        2 => red!("glDrawElements: indices outside their buffer"),
        3 => red!("primitive mode %#x not implemented", r.mode),
        4 => red!("draw: transient allocation exceeds arena size"),
        _ => (),
    }
}
unsafe fn draw_arrays(mode: u32, first: i32, count: i32, instances: i32) {
    let r = feo_gl_request {
        mode,
        base: first,
        count,
        instances,
        ..zeroed()
    };
    gl_submit(&r, null_mut());
}
unsafe fn draw_elements(
    mode: u32,
    count: i32,
    ty: u32,
    indices: *const c_void,
    base: i32,
    instances: i32,
) {
    if count <= 0 || instances <= 0 {
        return;
    }
    let eb = (*cur_vao()).ebo.obj;
    let (contents, length) = if eb.is_null() {
        (null(), 0)
    } else {
        (buffer_bytes((*eb).mb).cast_const(), (*eb).size)
    };
    gl_submit(
        &feo_gl_request {
            indices: indices.cast(),
            contents,
            length,
            mode,
            base,
            count,
            instances,
            r#type: ty,
            restart_index: S.restart_index,
            indexed: 1,
            buffered: u8::from(!eb.is_null()),
            restart: S.restart,
            fixed: S.restart_fixed,
        },
        eb,
    );
}

pub(super) unsafe extern "C" fn h_glDrawArrays(mode: u32, first: i32, count: i32) {
    draw_arrays(mode, first, count, 1)
}
pub(super) unsafe extern "C" fn h_glDrawArraysInstanced(
    mode: u32,
    first: i32,
    count: i32,
    inst: i32,
) {
    draw_arrays(mode, first, count, inst)
}
pub(super) unsafe extern "C" fn h_glDrawElements(
    mode: u32,
    count: i32,
    ty: u32,
    indices: *const c_void,
) {
    draw_elements(mode, count, ty, indices, 0, 1)
}
pub(super) unsafe extern "C" fn h_glDrawRangeElements(
    mode: u32,
    start: u32,
    end: u32,
    count: i32,
    ty: u32,
    indices: *const c_void,
) {
    if end < start || count < 0 {
        gl_error_at(GL_INVALID_VALUE, c"h_glDrawRangeElements".as_ptr());
        return;
    }
    draw_elements(mode, count, ty, indices, 0, 1)
}
pub(super) unsafe extern "C" fn h_glDrawRangeElementsBaseVertex(
    mode: u32,
    start: u32,
    end: u32,
    count: i32,
    ty: u32,
    indices: *const c_void,
    base: i32,
) {
    if end < start || count < 0 {
        gl_error_at(
            GL_INVALID_VALUE,
            c"h_glDrawRangeElementsBaseVertex".as_ptr(),
        );
        return;
    }
    draw_elements(mode, count, ty, indices, base, 1)
}
pub(super) unsafe extern "C" fn h_glDrawElementsBaseVertex(
    mode: u32,
    count: i32,
    ty: u32,
    indices: *const c_void,
    base: i32,
) {
    draw_elements(mode, count, ty, indices, base, 1)
}
pub(super) unsafe extern "C" fn h_glDrawElementsInstanced(
    mode: u32,
    count: i32,
    ty: u32,
    indices: *const c_void,
    inst: i32,
) {
    draw_elements(mode, count, ty, indices, 0, inst)
}
pub(super) unsafe extern "C" fn h_glDrawElementsInstancedBaseVertex(
    mode: u32,
    count: i32,
    ty: u32,
    indices: *const c_void,
    inst: i32,
    base: i32,
) {
    draw_elements(mode, count, ty, indices, base, inst)
}

// Unmasked clears use render-pass load actions. A scissor or a partial
// write mask uses a clear quad whose pipeline and depth keys are independent.
unsafe fn clear_pipeline(key: u64, pf: usize, mask: u32) -> Id {
    let cache = &raw mut CLEAR_PIPELINE;
    let hit = (*cache).get(key);
    if !hit.is_null() || g_util.is_null() {
        return hit;
    }
    let pd = Owned(send!(class(c"MTLRenderPipelineDescriptor"),c"new";Id));
    let name = if pf == 0 {
        c"clr_fs_none"
    } else if feo_gl_encoder_uint(pf) != 0 {
        c"clr_fs_uint"
    } else {
        c"clr_fs"
    };
    let vs = Owned(send!(g_util,c"newFunctionWithName:",Id=>ns(c"clr_vs");Id));
    let fs = Owned(send!(g_util,c"newFunctionWithName:",Id=>ns(name);Id));
    send!(pd.0,c"setVertexFunction:",Id=>vs.0;());
    send!(pd.0,c"setFragmentFunction:",Id=>fs.0;());
    let color = indexed(send!(pd.0,c"colorAttachments";Id), 0);
    send!(color,c"setPixelFormat:",usize=>pf;());
    send!(color,c"setWriteMask:",usize=>feo_gl_encoder_mask(mask);());
    let mut err = null_mut();
    let pso = new_pipeline(pd.0, P.dpf, P.spf, &mut err);
    if pso.is_null() {
        red!("clear pipeline: %s", error_text(err));
        return null_mut();
    }
    (*cache).insert(key, pso)
}
unsafe fn clear_depth(quad: &feo_gl_clear_quad) -> Id {
    let cache = &raw mut CLEAR_DEPTH;
    let hit = (*cache).get(quad.depth_key);
    if !hit.is_null() {
        return hit;
    }
    let dd = Owned(send!(class(c"MTLDepthStencilDescriptor"),c"new";Id));
    if quad.depth != 0 {
        send!(dd.0,c"setDepthCompareFunction:",usize=>MTLCompareFunctionAlways;());
        send!(dd.0,c"setDepthWriteEnabled:",bool=>true;());
    }
    if quad.stencil != 0 {
        let s = Owned(send!(class(c"MTLStencilDescriptor"),c"new";Id));
        send!(s.0,c"setStencilCompareFunction:",usize=>MTLCompareFunctionAlways;());
        send!(s.0,c"setDepthStencilPassOperation:",usize=>MTLStencilOperationReplace;());
        send!(s.0,c"setWriteMask:",u32=>S.st[0].wmask & 255;());
        send!(dd.0,c"setFrontFaceStencil:",Id=>s.0;());
        send!(dd.0,c"setBackFaceStencil:",Id=>s.0;());
    }
    let dss = send!(g_dev,c"newDepthStencilStateWithDescriptor:",Id=>dd.0;Id);
    (*cache).insert(quad.depth_key, dss)
}
fn uint_color(values: [f32; 4]) -> [u32; 4] {
    // Match fmin(UINT32_MAX, NaN) as well as saturating finite components.
    values.map(|v| v.min(u32::MAX as f32) as u32)
}
unsafe fn clear_quad(bits: u32, color: *const f32, mask: u32) {
    let _pool = Pool::new();
    let pf = P.cpf[0];
    let quad = feo_gl_encoder_quad(&raw const S, &raw const P, bits, mask);
    let pso = clear_pipeline(quad.pipeline, pf, mask);
    if pso.is_null() {
        return;
    }
    let dss = clear_depth(&quad);
    let e = g_enc;
    send!(e,c"setRenderPipelineState:",Id=>pso;());
    send!(e,c"setDepthStencilState:",Id=>dss;());
    send!(e,c"setCullMode:",usize=>MTLCullModeNone;());
    send!(e,c"setTriangleFillMode:",usize=>MTLTriangleFillModeFill;());
    send!(e,c"setStencilReferenceValue:",u32=>S.clear_s as u32&255;());
    send!(e,c"setViewport:",MTLViewport=>[0.,0.,P.w as f64,P.h as f64,0.,1.];());
    send!(e,c"setScissorRect:",MTLScissorRect=>quad.scissor;());
    let z = S.clear_d as f32;
    send!(e,c"setVertexBytes:length:atIndex:",*const f32=>&z,usize=>4,usize=>0;());
    if feo_gl_encoder_uint(pf) != 0 {
        let rgba = uint_color(color.cast::<[f32; 4]>().read_unaligned());
        send!(e,c"setFragmentBytes:length:atIndex:",*const u32=>rgba.as_ptr(),usize=>16,usize=>0;());
    } else if pf != 0 {
        send!(e,c"setFragmentBytes:length:atIndex:",*const f32=>color,usize=>16,usize=>0;());
    }
    // Internal clear geometry does not contribute samples to a query.
    query_count(false);
    send!(e,c"drawPrimitives:vertexStart:vertexCount:",usize=>MTLPrimitiveTypeTriangle,usize=>0,usize=>3;());
    // A visibility result offset may only be enabled once per encoder.
    // The next draw opens a pass with a fresh result buffer. Active GL
    // queries retain and sum both results, excluding the clear itself.
    if P.visibility != 0 {
        pass_end();
    }
    enc_reset();
}
unsafe fn clear_buffers(mask: u32, colors: u8, color: *const f32) {
    let (mut w, mut h) = (0, 0);
    fb_size(S.fb, &mut w, &mut h);
    let active = feo_gl_fb_active(&raw const fb_host, S.default_draw);
    let plan = feo_gl_encoder_clear(&raw const S, w, h, mask, colors, active);
    match plan.action {
        0 => (),
        1 => {
            if g_pend_clear.bits != 0 && g_pend_clear.fb != S.fb {
                clears_flush()
            }
            if P.open != 0 {
                pass_end()
            }
            feo_gl_encoder_merge(&raw mut g_pend_clear, &raw const S, S.fb, plan, color);
        }
        2 => {
            if pass_ensure() {
                clear_quad(
                    plan.bits,
                    color,
                    if plan.colors != 0 {
                        S.cmask[0] as u32
                    } else {
                        0
                    },
                )
            }
        }
        _ => {
            let mut bits = plan.bits;
            clears_flush();
            pass_end();
            for (i, mask) in S.cmask.into_iter().enumerate() {
                if plan.colors & (1 << i) == 0 {
                    continue;
                }
                pass_begin(i as i32);
                if P.open != 0 {
                    clear_quad(bits, color, mask as u32);
                    bits = 0
                }
                pass_end();
            }
            if bits != 0 {
                pass_begin(NGL_COLORS as i32);
                if P.open != 0 {
                    clear_quad(bits, color, 0)
                }
                pass_end();
            }
        }
    }
}

pub(super) unsafe extern "C" fn h_glClear(mask: u32) {
    clear_buffers(
        mask,
        if mask & GL_COLOR_BUFFER_BIT != 0 {
            u8::MAX
        } else {
            0
        },
        (&raw const S.clear_c).cast(),
    )
}
pub(super) unsafe extern "C" fn h_glClearColor(r: f32, g: f32, b: f32, a: f32) {
    feo_gl_raster_clear_color(&raw mut S, r, g, b, a)
}
pub(super) unsafe extern "C" fn h_glClearDepth(d: f64) {
    feo_gl_raster_clear_depth(&raw mut S, d)
}
pub(super) unsafe extern "C" fn h_glClearDepthf(d: f32) {
    h_glClearDepth(d as f64)
}
pub(super) unsafe extern "C" fn h_glClearStencil(s: i32) {
    feo_gl_raster_clear_stencil(&raw mut S, s)
}
pub(super) unsafe extern "C" fn h_glDepthRange(n: f64, f: f64) {
    feo_gl_raster_range(&raw mut S, n, f)
}
pub(super) unsafe extern "C" fn h_glDepthRangef(n: f32, f: f32) {
    h_glDepthRange(n as f64, f as f64)
}
pub(super) unsafe extern "C" fn h_glClearBufferfv(buffer: u32, drawbuffer: i32, v: *const f32) {
    match buffer {
        GL_COLOR if (0..NGL_COLORS as i32).contains(&drawbuffer) => {
            clear_buffers(0, 1 << drawbuffer, v)
        }
        GL_DEPTH => {
            let keep = S.clear_d;
            S.clear_d = v.read_unaligned().clamp(0., 1.) as f64;
            h_glClear(GL_DEPTH_BUFFER_BIT);
            S.clear_d = keep;
        }
        _ => red!(
            "glClearBufferfv(%#x, %d) not implemented",
            buffer,
            drawbuffer
        ),
    }
}

// The Rust raster and pixel-store modules own parameter validation. Actions
// that break an encoder are handled here, while the old state is active.
unsafe fn cap_set(cap: u32, on: i32) {
    match feo_gl_raster_enable(&raw mut S, cap, on, &raw mut F.tex2d, &raw mut F.atest) {
        0 => (),
        2 => {
            clears_flush();
            pass_end();
            S.srgb = on as u8;
        }
        _ => {
            static mut UNSUPPORTED: Seen<u32, 32> = unsafe { zeroed() };
            let seen = &raw mut UNSUPPORTED;
            if (*seen).insert(cap) {
                let action = if on != 0 { c"Enable" } else { c"Disable" };
                log!("[RED] gl%s(%#x) not implemented", action.as_ptr(), cap);
            }
        }
    }
}
pub(super) unsafe extern "C" fn h_glEnable(cap: u32) {
    cap_set(cap, 1)
}
pub(super) unsafe extern "C" fn h_glDisable(cap: u32) {
    cap_set(cap, 0)
}
pub(super) unsafe extern "C" fn h_glPrimitiveRestartIndex(index: u32) {
    feo_gl_raster_restart(&raw mut S, index)
}
pub(super) unsafe extern "C" fn h_glColorMask(r: u32, g: u32, b: u32, a: u32) {
    feo_gl_raster_mask(&raw mut S, 0, 0, r, g, b, a);
}
pub(super) unsafe extern "C" fn h_glColorMaski(buf: u32, r: u32, g: u32, b: u32, a: u32) {
    let error = feo_gl_raster_mask(&raw mut S, 1, buf, r, g, b, a);
    if error != 0 {
        gl_error_at(error, c"h_glColorMaski".as_ptr())
    }
}
pub(super) unsafe extern "C" fn h_glDepthMask(m: u32) {
    feo_gl_raster_depth_mask(&raw mut S, m)
}
pub(super) unsafe extern "C" fn h_glDepthFunc(f: u32) {
    feo_gl_raster_depth_function(&raw mut S, f)
}
pub(super) unsafe extern "C" fn h_glBlendFunc(s: u32, d: u32) {
    h_glBlendFuncSeparate(s, d, s, d)
}
pub(super) unsafe extern "C" fn h_glBlendFuncSeparate(sc: u32, dc: u32, sa: u32, da: u32) {
    feo_gl_raster_blend(&raw mut S, sc, dc, sa, da)
}
pub(super) unsafe extern "C" fn h_glBlendEquation(e: u32) {
    h_glBlendEquationSeparate(e, e)
}
pub(super) unsafe extern "C" fn h_glBlendEquationSeparate(c: u32, a: u32) {
    feo_gl_raster_equation(&raw mut S, c, a)
}
pub(super) unsafe extern "C" fn h_glBlendColor(r: f32, g: f32, b: f32, a: f32) {
    feo_gl_raster_color(&raw mut S, r, g, b, a)
}
pub(super) unsafe extern "C" fn h_glSampleMaski(index: u32, mask: u32) {
    let error = feo_gl_raster_sample_mask(&raw mut S, index, mask);
    if error != 0 {
        gl_error_at(error, c"h_glSampleMaski".as_ptr())
    }
}
pub(super) unsafe extern "C" fn h_glCullFace(m: u32) {
    feo_gl_raster_cull(&raw mut S, m)
}
pub(super) unsafe extern "C" fn h_glFrontFace(m: u32) {
    feo_gl_raster_front(&raw mut S, m)
}
pub(super) unsafe extern "C" fn h_glClipControl(origin: u32, depth: u32) {
    let error = feo_gl_raster_clip(&raw mut S, origin, depth);
    if error != 0 {
        gl_error_at(error, c"h_glClipControl".as_ptr());
        return;
    }
    if depth == GL_ZERO_TO_ONE {
        red!(
            "glClipControl(%#x, GL_ZERO_TO_ONE): the depth mode is not implemented, depths take the far half of the range",
            origin
        );
    }
}
pub(super) unsafe extern "C" fn h_glPointSize(size: f32) {
    feo_gl_raster_point(&raw mut S, size)
}
pub(super) unsafe extern "C" fn h_glLineWidth(w: f32) {
    if w != 1. {
        red!("glLineWidth(%g): lines are drawn one pixel wide", w as f64);
    }
}
pub(super) unsafe extern "C" fn h_glPolygonMode(face: u32, mode: u32) {
    if feo_gl_raster_polygon(&raw mut S, mode) == 0 {
        red!("glPolygonMode(%#x) not implemented (filled)", mode);
        return;
    }
    if face != GL_FRONT_AND_BACK {
        red!("glPolygonMode of one face (%#x): both faces take it", face);
    }
}
pub(super) unsafe extern "C" fn h_glHint(_target: u32, _mode: u32) {}
pub(super) unsafe extern "C" fn h_glShadeModel(mode: u32) {
    if mode != 0x1d01 {
        red!("glShadeModel(%#x): only GL_SMOOTH is implemented", mode);
    }
}
unsafe fn stencil_errors(errors: i32, caller: &CStr) {
    if errors & 1 != 0 {
        gl_error_at(GL_INVALID_ENUM, caller.as_ptr())
    }
    if errors & 2 != 0 {
        gl_error_at(GL_INVALID_ENUM, c"glStencilFunc".as_ptr())
    }
}
pub(super) unsafe extern "C" fn h_glStencilFunc(f: u32, reference: i32, mask: u32) {
    stencil_errors(
        feo_gl_raster_stencil_func(&raw mut S, GL_FRONT_AND_BACK, f, reference, mask),
        c"h_glStencilFunc",
    );
}
pub(super) unsafe extern "C" fn h_glStencilMask(mask: u32) {
    feo_gl_raster_stencil_mask(&raw mut S, GL_FRONT_AND_BACK, mask);
}
pub(super) unsafe extern "C" fn h_glStencilOp(sf: u32, zf: u32, zp: u32) {
    feo_gl_raster_stencil_op(&raw mut S, GL_FRONT_AND_BACK, sf, zf, zp);
}
pub(super) unsafe extern "C" fn h_glStencilFuncSeparate(
    face: u32,
    f: u32,
    reference: i32,
    mask: u32,
) {
    stencil_errors(
        feo_gl_raster_stencil_func(&raw mut S, face, f, reference, mask),
        c"h_glStencilFuncSeparate",
    )
}
pub(super) unsafe extern "C" fn h_glStencilOpSeparate(face: u32, sf: u32, zf: u32, zp: u32) {
    stencil_errors(
        feo_gl_raster_stencil_op(&raw mut S, face, sf, zf, zp),
        c"h_glStencilOpSeparate",
    )
}
pub(super) unsafe extern "C" fn h_glStencilMaskSeparate(face: u32, mask: u32) {
    stencil_errors(
        feo_gl_raster_stencil_mask(&raw mut S, face, mask),
        c"h_glStencilMaskSeparate",
    )
}
pub(super) unsafe extern "C" fn h_glStencilOpSeparateATI(face: u32, sf: u32, zf: u32, zp: u32) {
    stencil_errors(
        feo_gl_raster_stencil_op(&raw mut S, face, sf, zf, zp),
        c"h_glStencilOpSeparateATI",
    )
}
pub(super) unsafe extern "C" fn h_glStencilFuncSeparateATI(
    ff: u32,
    bf: u32,
    reference: i32,
    mask: u32,
) {
    stencil_errors(
        feo_gl_raster_stencil_func(&raw mut S, GL_FRONT, ff, reference, mask),
        c"h_glStencilFuncSeparateATI",
    );
    stencil_errors(
        feo_gl_raster_stencil_func(&raw mut S, GL_BACK, bf, reference, mask),
        c"h_glStencilFuncSeparateATI",
    )
}
pub(super) unsafe extern "C" fn h_glPolygonOffset(f: f32, u: f32) {
    feo_gl_raster_offset(&raw mut S, f, u)
}
pub(super) unsafe extern "C" fn h_glViewport(x: i32, y: i32, w: i32, h: i32) {
    feo_gl_raster_viewport(&raw mut S, x, y, w, h)
}
pub(super) unsafe extern "C" fn h_glScissor(x: i32, y: i32, w: i32, h: i32) {
    feo_gl_raster_scissor(&raw mut S, x, y, w, h)
}
pub(super) unsafe extern "C" fn h_glPixelStorei(p: u32, v: i32) {
    match feo_gl_store_param(&raw mut S.transfer, p, v) {
        rc if rc < 0 => gl_error_at(GL_INVALID_VALUE, c"h_glPixelStorei".as_ptr()),
        0 => red!("glPixelStorei(%#x, %d) not implemented", p, v),
        _ => (),
    }
}
pub(super) unsafe extern "C" fn h_glPixelTransferi(p: u32, v: i32) {
    if feo_gl_transfer_param(&raw mut S.transfer, p, v) == 0 {
        red!("glPixelTransferi(%#x) not implemented", p);
    }
}
pub(super) unsafe extern "C" fn h_glColorTable(
    target: u32,
    ifmt: u32,
    w: i32,
    format: u32,
    ty: u32,
    table: *const c_void,
) {
    if feo_gl_color_table(&raw mut S.transfer, target, w, format, ty, table) == 0 {
        red!(
            "glColorTable(%#x, %#x, %d, %#x, %#x) not implemented",
            target,
            ifmt,
            w,
            format,
            ty
        );
        return;
    }
    red!(
        "paletted texture (glColorTable, %d entries): palette lookup at upload, the index shift is %d",
        w,
        S.transfer.index_shift
    );
}
pub(super) unsafe extern "C" fn h_glGetError() -> u32 {
    (&raw mut g_gl_error).replace(GL_NO_ERROR)
}
pub(super) unsafe extern "C" fn h_glFlush() {
    clears_flush();
    query_submit();
}
pub(super) unsafe extern "C" fn h_glFinish() {
    clears_flush();
    dm_gfx_enter();
    let cb = Owned(objc_retain(cb_get()));
    cb_commit();
    send!(cb.0,c"waitUntilCompleted";());
    dm_gfx_leave();
}

pub(super) unsafe extern "C" fn query_free(q: *mut gl_query_t) {
    objc_release((*q).passes);
    objc_release((*q).timestamp);
    free(q.cast());
}
unsafe extern "C" fn query_new() -> u32 {
    name_new(
        (&raw mut g_queries).cast(),
        &raw mut g_nqueries,
        &raw mut g_capqueries,
        size_of::<gl_query_t>(),
    )
}
unsafe extern "C" fn query_reset(q: *mut gl_query_t) {
    take(
        &raw mut (*q).passes,
        send!(class(c"NSMutableArray"),c"new";Id),
    )
}
unsafe extern "C" fn query_stamp(q: *mut gl_query_t) -> u64 {
    dm_gfx_enter();
    clears_flush();
    store(&raw mut (*q).timestamp, cb_get());
    let serial = cb_commit();
    dm_gfx_leave();
    serial
}
unsafe extern "C" fn query_wait(q: *mut gl_query_t, seconds: *mut f64) -> i32 {
    let cb = (*q).timestamp;
    if cb.is_null() {
        return 0;
    }
    send!(cb,c"waitUntilCompleted";());
    *seconds = send!(cb,c"GPUEndTime";f64);
    take(&raw mut (*q).timestamp, null_mut());
    1
}
unsafe extern "C" fn query_submit() {
    dm_gfx_enter();
    cb_commit();
    dm_gfx_leave();
}
unsafe extern "C" fn query_samples(q: *mut gl_query_t) -> u64 {
    let _pool = Pool::new();
    let passes = (*q).passes;
    let mut samples = 0u64;
    for i in 0..send!(passes,c"count";usize) {
        let b = indexed(passes, i);
        samples = samples.wrapping_add(buffer_bytes(b).cast::<u64>().read());
    }
    take(&raw mut (*q).passes, null_mut());
    samples
}
unsafe fn query_table() -> feo_query_table {
    // Keep the immutable callbacks separate from mutable GPU pipeline state.
    static OPS: feo_query_ops = feo_query_ops {
        destroy: query_free,
        end: pass_end,
        reset: query_reset,
        stamp: query_stamp,
        wait: query_wait,
        submit: query_submit,
        drain: dm_gl_drain,
        samples: query_samples,
        done: &g_done,
    };
    feo_query_table {
        slots: g_queries,
        active: (&raw mut g_active_query).cast(),
        ops: &OPS,
        count: g_nqueries,
    }
}
unsafe fn query_error(err: u32, target: u32, caller: &CStr) {
    if err == 1 {
        red!(
            "query target %#x: only occlusion queries are implemented",
            target
        );
    } else if err != 0 {
        gl_error_at(err, caller.as_ptr())
    }
}
pub(super) unsafe extern "C" fn h_glGenQueries(n: i32, ids: *mut u32) {
    query_error(
        feo_gl_query_generate(n, ids, query_new),
        0,
        c"h_glGenQueries",
    )
}
pub(super) unsafe extern "C" fn h_glDeleteQueries(n: i32, ids: *const u32) {
    query_error(
        feo_gl_query_delete(query_table(), n, ids),
        0,
        c"h_glDeleteQueries",
    )
}
pub(super) unsafe extern "C" fn h_glBeginQuery(target: u32, name: u32) {
    query_error(
        feo_gl_query_boundary(query_table(), target, name, 1),
        target,
        c"h_glBeginQuery",
    )
}
pub(super) unsafe extern "C" fn h_glEndQuery(target: u32) {
    query_error(
        feo_gl_query_boundary(query_table(), target, 0, 0),
        target,
        c"h_glEndQuery",
    )
}
pub(super) unsafe extern "C" fn h_glQueryCounter(name: u32, target: u32) {
    query_error(
        feo_gl_query_counter(query_table(), name, target),
        0,
        c"h_glQueryCounter",
    )
}
pub(super) unsafe extern "C" fn h_glGetQueryObjectuiv(name: u32, p: u32, v: *mut u32) {
    query_error(
        feo_gl_query_get(query_table(), g_serial, name, p, v.cast(), 0),
        0,
        c"query_result",
    )
}
pub(super) unsafe extern "C" fn h_glGetQueryObjecti64v(name: u32, p: u32, v: *mut i64) {
    query_error(
        feo_gl_query_get(query_table(), g_serial, name, p, v.cast(), 1),
        0,
        c"query_result",
    )
}

// The host accepts debug callbacks and markers for loader compatibility.
// No debug stream is advertised or delivered to the guest.
pub(super) unsafe extern "C" fn h_glDebugMessageCallback(_cb: Id, _user: *const c_void) {}
pub(super) unsafe extern "C" fn h_glDebugMessageControl(
    _src: u32,
    _ty: u32,
    _sev: u32,
    _n: i32,
    _ids: *const u32,
    _on: u32,
) {
}
pub(super) unsafe extern "C" fn h_glPushDebugGroup(
    _src: u32,
    _id: u32,
    _len: i32,
    _msg: *const c_char,
) {
}
pub(super) unsafe extern "C" fn h_glPopDebugGroup() {}
pub(super) unsafe extern "C" fn h_glPushGroupMarkerEXT(_len: i32, _msg: *const c_char) {}
pub(super) unsafe extern "C" fn h_glPopGroupMarkerEXT() {}
pub(super) unsafe extern "C" fn h_glObjectLabel(
    _id: u32,
    _name: u32,
    _len: i32,
    _label: *const c_char,
) {
}

pub(super) unsafe fn release_queries() {
    // A query deleted while active has already lost its name table slot.
    for q in g_active_query {
        if !q.is_null() && (*q).deleted != 0 {
            query_free(q)
        }
    }
    g_active_query = [null_mut(); 3];
    for i in 0..g_nqueries as usize {
        let q = *g_queries.add(i);
        if !q.is_null() {
            query_free(q)
        }
    }
    free(g_queries.cast());
    g_queries = null_mut();
    g_nqueries = 0;
    g_capqueries = 0;
}
pub(super) unsafe fn draw_teardown() {
    let cache = &raw mut DEPTH;
    (*cache).clear();
    let cache = &raw mut CLEAR_PIPELINE;
    (*cache).clear();
    let cache = &raw mut CLEAR_DEPTH;
    (*cache).clear();
    release_queries();
    prog_clear(&raw mut g_ffp);
    g_ffp = zeroed();
    g_ffsi = zeroed();
    g_ff_failed = false;
    g_ctx_fixed = 0;
    g_ctx_profile = 1;
    g_ctx_es = null();
    F = zeroed();
    P = zeroed();
    g_pend_clear = zeroed();
    enc_reset();
}

#[cfg(test)]
include!("draw_tests.rs");
