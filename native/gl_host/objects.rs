// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// Each table owns one reference. Bindings and attachments own additional
// references, including when the name has already been deleted.
unsafe extern "C" fn name_new(tab: *mut *mut Id, n: *mut u32, cap: *mut u32, size: usize) -> u32 {
    let k = feo_gl_names_new(tab, n, cap, size);
    if k == 0 {
        die(c"[gl] cannot allocate a GL name".as_ptr())
    }
    k
}
unsafe extern "C" fn name_at(
    tab: *mut *mut Id,
    n: *mut u32,
    cap: *mut u32,
    k: u32,
    size: usize,
) -> Id {
    let p = feo_gl_names_at(tab, n, cap, k, size);
    if p.is_null() {
        die(c"[gl] cannot allocate a GL object".as_ptr())
    }
    p
}
macro_rules! table {
    ($ty:ty,$tab:ident,$n:ident,$cap:ident,$get:ident) => {
        static mut $tab: *mut *mut $ty = null_mut();
        static mut $n: u32 = 0;
        static mut $cap: u32 = 0;
        unsafe extern "C" fn $get(index: u32) -> *mut $ty {
            if index != 0 && index < $n {
                *$tab.add(index as usize)
            } else {
                null_mut()
            }
        }
    };
}
table!(buf_t, g_bufs, g_nbufs, g_capbufs, buf_of);
table!(tex_t, g_texs, g_ntexs, g_captexs, tex_of);
table!(rb_t, g_rbs, g_nrbs, g_caprbs, rb_of);
table!(so_t, g_sos, g_nsos, g_capsos, so_of);
table!(fb_t, g_fbs, g_nfbs, g_capfbs, fb_of);
table!(vao_t, g_vaos, g_nvaos, g_capvaos, vao_of);
table!(sp_t, g_sps, g_nsps, g_capsps, sp_of);

unsafe extern "C" fn buf_free(b: *mut buf_t) {
    objc_release((*b).mb);
    free(b.cast())
}
unsafe extern "C" fn buf_release(b: *mut buf_t) {
    if !b.is_null() {
        (*b).refs -= 1;
        if (*b).refs == 0 {
            buf_free(b)
        }
    }
}
unsafe extern "C" fn buf_bind_set(slot: *mut buf_bind_t, name: u32, obj: *mut buf_t) {
    feo_gl_names_replace(slot, name, obj, buf_free)
}
macro_rules! binding {
    ($set:ident,$slot:ty,$obj:ty,$release:ident) => {
        unsafe extern "C" fn $set(slot: *mut $slot, name: u32, obj: *mut $obj) {
            if !obj.is_null() {
                (*obj).refs += 1
            }
            $release((*slot).obj);
            (*slot).name = name;
            (*slot).obj = obj;
        }
    };
}
binding!(tex_bind_set, tex_bind_t, tex_t, tex_release);
binding!(so_bind_set, so_bind_t, so_t, so_release);
binding!(rb_bind_set, rb_bind_t, rb_t, rb_release);
const SAMP_P0: samp_p = samp_p {
    minf: GL_NEAREST_MIPMAP_LINEAR as i32,
    magf: GL_LINEAR as i32,
    ws: GL_REPEAT as i32,
    wt: GL_REPEAT as i32,
    wr: GL_REPEAT as i32,
    cmode: 0,
    cfunc: 0x203,
    aniso: 1.,
    lodbias: 0.,
    minlod: -1000.,
    maxlod: 1000.,
    border: [0.; 4],
};
unsafe extern "C" fn tex_new() -> u32 {
    let n = name_new(
        (&raw mut g_texs).cast(),
        &raw mut g_ntexs,
        &raw mut g_captexs,
        size_of::<tex_t>(),
    );
    (*tex_of(n)).refs = 1;
    n
}
unsafe extern "C" fn tex_at(name: u32) -> *mut tex_t {
    let t = name_at(
        (&raw mut g_texs).cast(),
        &raw mut g_ntexs,
        &raw mut g_captexs,
        name,
        size_of::<tex_t>(),
    )
    .cast::<tex_t>();
    if (*t).refs == 0 {
        (*t).refs = 1
    }
    t
}
unsafe extern "C" fn so_release(s: *mut so_t) {
    if !s.is_null() {
        (*s).refs -= 1;
        if (*s).refs == 0 {
            free(s.cast())
        }
    }
}
unsafe extern "C" fn so_new() -> u32 {
    let n = name_new(
        (&raw mut g_sos).cast(),
        &raw mut g_nsos,
        &raw mut g_capsos,
        size_of::<so_t>(),
    );
    let s = so_of(n);
    (*s).refs = 1;
    (*s).sp = SAMP_P0;
    n
}
unsafe fn vb_of(v: *mut vao_t, i: i32) -> *mut vbind_t {
    let ix = i as usize;
    let b = (*v).a[ix].bind;
    &raw mut (*v).b[if b == 0 { ix } else { b as usize - 1 }]
}
unsafe fn vao_release_buffers(v: *mut vao_t) {
    feo_gl_names_release_array(v, buf_free)
}
static mut g_vao0: vao_t = unsafe { zeroed() };
unsafe fn cur_vao() -> *mut vao_t {
    let v = vao_of(S.vao);
    if v.is_null() { &raw mut g_vao0 } else { v }
}
unsafe fn shader_of(n: u32) -> *mut shader_t {
    let s = sp_of(n);
    if s.is_null() || (*s).is_prog != 0 {
        null_mut()
    } else {
        &raw mut (*s).object.s
    }
}
unsafe fn prog_of(n: u32) -> *mut prog_t {
    let s = sp_of(n);
    if s.is_null() || (*s).is_prog == 0 {
        null_mut()
    } else {
        &raw mut (*s).object.p
    }
}

static mut g_gl_error: u32 = 0;
unsafe fn gl_error_at(e: u32, caller: *const c_char) {
    static mut LOGGED: u8 = 0;
    if g_gl_error == 0 {
        g_gl_error = e
    }
    if LOGGED < 8 {
        LOGGED += 1;
        log!(
            "GL error %#x recorded by %s (glGetError returns it once)%s",
            e,
            caller,
            if LOGGED == 8 {
                c"; no more of these lines"
            } else {
                c""
            }
            .as_ptr()
        );
    }
}
#[track_caller]
unsafe fn gl_error(e: u32) {
    let caller = std::panic::Location::caller();
    let text = std::ffi::CString::new(format!("{}:{}", caller.file(), caller.line())).unwrap();
    gl_error_at(e, text.as_ptr())
}
unsafe fn sp_check(n: u32, prog: bool) -> bool {
    let s = sp_of(n);
    if s.is_null() {
        gl_error(GL_INVALID_VALUE);
        false
    } else if ((*s).is_prog != 0) != prog {
        gl_error(GL_INVALID_OPERATION);
        false
    } else {
        true
    }
}

const STFACE0: stface_t = stface_t {
    func: 0x207,
    fail: GL_KEEP,
    zfail: GL_KEEP,
    pass: GL_KEEP,
    r#ref: 0,
    mask: u32::MAX,
    wmask: u32::MAX,
};
const GL_STATE_DEFAULT: gl_state = gl_state {
    cmask: [15; 8],
    default_draw: GL_BACK,
    default_read: 1,
    clip_origin: GL_LOWER_LEFT,
    clip_depth: GL_NEGATIVE_ONE_TO_ONE,
    dmask: 1,
    dfunc: 0x201,
    cull_face: GL_BACK,
    front: GL_CCW,
    bsrc: 1,
    bsa: 1,
    eqc: GL_FUNC_ADD,
    eqa: GL_FUNC_ADD,
    st: [STFACE0; 2],
    clear_d: 1.,
    transfer: feo_gl_store {
        unpack_align: 4,
        pack_align: 4,
        ..unsafe { zeroed() }
    },
    swap_interval: 1,
    psize: 1.,
    dfar: 1.,
    sample_mask: u32::MAX,
    va: [[0., 0., 0., 1.]; 16],
    ..unsafe { zeroed() }
};
static mut S: gl_state = GL_STATE_DEFAULT;
unsafe fn state_release_objects(s: *mut gl_state) {
    for b in [
        &raw mut (*s).array_buf,
        &raw mut (*s).uniform_buf,
        &raw mut (*s).texture_buf,
        &raw mut (*s).pack_buf,
        &raw mut (*s).unpack_buf,
    ] {
        buf_bind_set(b, 0, null_mut());
    }
    for u in &mut (*s).ubo {
        buf_bind_set(&raw mut u.buf, 0, null_mut());
        u.off = 0;
        u.size = 0;
    }
    rb_bind_set(&raw mut (*s).rb, 0, null_mut());
    for u in &mut (*s).units {
        for t in [
            &raw mut u.t2d,
            &raw mut u.tcube,
            &raw mut u.t3d,
            &raw mut u.t2da,
            &raw mut u.tbuf,
        ] {
            tex_bind_set(t, 0, null_mut());
        }
        so_bind_set(&raw mut u.samp, 0, null_mut());
    }
}
unsafe extern "C" fn unit_slot(unit: i32, target: u32) -> *mut tex_bind_t {
    if unit as usize >= NUNITS {
        return null_mut();
    }
    let u = &raw mut S.units[unit as usize];
    match target {
        GL_TEXTURE_2D => &raw mut (*u).t2d,
        GL_TEXTURE_CUBE_MAP | GL_TEXTURE_CUBE_MAP_POSITIVE_X..=GL_TEXTURE_CUBE_MAP_NEGATIVE_Z => {
            &raw mut (*u).tcube
        }
        GL_TEXTURE_3D => &raw mut (*u).t3d,
        GL_TEXTURE_2D_ARRAY => &raw mut (*u).t2da,
        GL_TEXTURE_BUFFER => &raw mut (*u).tbuf,
        _ => null_mut(),
    }
}
unsafe extern "C" fn bound_tex(target: u32) -> *mut tex_t {
    let slot = unit_slot(S.unit, target);
    if slot.is_null() {
        null_mut()
    } else {
        (*slot).obj
    }
}
