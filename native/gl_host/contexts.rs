// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// EGL contexts, per-pthread ownership, presentation and teardown. GL entry
// and exit are separate calls because the guest may leave during teardown.
#[repr(C)]
struct Current {
    display: Id,
    ctx: *mut gl_context,
    draw: Id,
    read: Id,
}
struct ThreadState {
    current: Current,
    api: u32,
    error: i32,
    depth: u32,
}
thread_local! {
    static TLS:std::cell::UnsafeCell<ThreadState>=const{
        std::cell::UnsafeCell::new(ThreadState{current:unsafe{zeroed()},api:0,error:0x3000,depth:0})
    };
}
fn thread_state() -> *mut ThreadState {
    TLS.with(std::cell::UnsafeCell::get)
}
struct Display {
    initialized: bool,
    surface: bool,
}
static mut DISPLAY: Display = Display {
    initialized: false,
    surface: false,
};
static mut g_contexts: *mut gl_context = null_mut();
static mut g_surfaces: *mut egl_surface = null_mut();
static mut g_default_share: gl_share = unsafe { zeroed() };
const fn default_context() -> gl_context {
    gl_context {
        state: GL_STATE_DEFAULT,
        profile: 1,
        share: &raw mut g_default_share,
        ..unsafe { zeroed() }
    }
}
static mut g_default_context: gl_context = default_context();
static mut g_loaded_context: *mut gl_context = &raw mut g_default_context;
static mut g_next_handle: usize = 2;
static mut g_next_surface: usize = 3;

// macOS arm64 PTHREAD_MUTEX_INITIALIZER. The mutex and pthread key survive
// shell resets, just like the big stack key. No Rust lock guard can remain
// on the guest stack when a parked worker is torn down.
#[unsafe(link_section = "__DATA,__dm_keep")]
static mut GL_MUTEX: [u64; 8] = [0x32aaaba7, 0, 0, 0, 0, 0, 0, 0];
#[unsafe(link_section = "__DATA,__dm_keep")]
static CURRENT_KEY: OnceLock<Option<usize>> = OnceLock::new();
unsafe extern "C" {
    fn pthread_mutex_lock(mu: Id) -> i32;
    fn pthread_mutex_unlock(mu: Id) -> i32;
    fn pthread_key_create(out: *mut usize, destructor: Option<unsafe extern "C" fn(Id)>) -> i32;
    fn pthread_setspecific(key: usize, value: *const c_void) -> i32;
    fn pthread_self() -> Id;
    fn dm_guest_frame_tick();
    fn nanosleep(ts: *const [i64; 2], rem: *mut [i64; 2]) -> i32;
}
unsafe fn lock_gl() {
    pthread_mutex_lock((&raw mut GL_MUTEX).cast());
}
unsafe fn unlock_gl() {
    pthread_mutex_unlock((&raw mut GL_MUTEX).cast());
}
unsafe extern "C" fn program_current(name: u32) -> i32 {
    if S.prog == name {
        return 1;
    }
    let mut c = g_contexts;
    while !c.is_null() {
        if c != g_loaded_context
            && (*c).share == (*g_loaded_context).share
            && (*c).state.prog == name
        {
            return 1;
        }
        c = (*c).next;
    }
    0
}

bigstack!(flush_on_host, context_flush_impl);
unsafe extern "C" fn context_flush_impl() {
    if g_pend_clear.bits != 0 {
        clears_flush()
    }
    dm_gfx_enter();
    cb_commit();
    dm_gfx_leave();
}
unsafe extern "C" fn context_flush() {
    if g_pend_clear.bits != 0 || !g_cb.is_null() {
        flush_on_host()
    }
}
unsafe extern "C" fn context_activate(next: *mut gl_context) {
    let old = g_loaded_context;
    if old == next {
        return;
    }
    context_flush();
    macro_rules! swap {
        ($a:expr,$b:expr,$local:ident,$field:ident) => {
            ptr::copy_nonoverlapping(&raw const $local, &raw mut (*$a).$field, 1);
            ptr::copy_nonoverlapping(&raw const (*$b).$field, &raw mut $local, 1);
        };
    }
    swap!(old, next, S, state);
    swap!(old, next, F, fixed);
    swap!(old, next, g_vao0, vao0);
    swap!(old, next, g_gl_error, error);
    swap!(old, next, g_active_query, active_query);
    macro_rules! tables{
        ($a:expr,$b:expr,$($name:ident),*)=>{$(swap!($a,$b,$name,$name);)*}
    }
    tables!(
        old,
        next,
        g_fbs,
        g_nfbs,
        g_capfbs,
        g_vaos,
        g_nvaos,
        g_capvaos,
        g_queries,
        g_nqueries,
        g_capqueries
    );
    if (*old).share != (*next).share {
        tables!(
            (*old).share,
            (*next).share,
            g_texs,
            g_ntexs,
            g_captexs,
            g_bufs,
            g_nbufs,
            g_capbufs,
            g_sos,
            g_nsos,
            g_capsos,
            g_rbs,
            g_nrbs,
            g_caprbs,
            g_sps,
            g_nsps,
            g_capsps,
            g_syncs
        );
    }
    g_ctx_fixed = (*next).use_fixed;
    g_ctx_profile = (*next).profile;
    g_ctx_es = (*next).es;
    g_loaded_context = next;
}
unsafe extern "C" fn gl_enter() {
    let t = thread_state();
    (*t).depth += 1;
    if (*t).depth != 1 {
        return;
    }
    if dm_teardown_is_parking() != 0 {
        (*t).depth = 0;
        dm_teardown_check_current_thread();
        return;
    }
    gl_wait_end()
}
unsafe extern "C" fn gl_leave() {
    let t = thread_state();
    if (*t).depth == 0 {
        return;
    }
    (*t).depth -= 1;
    if (*t).depth == 0 {
        unlock_gl()
    }
}
unsafe fn gl_wait_begin() {
    if (*thread_state()).depth == 1 {
        unlock_gl()
    }
}
unsafe fn gl_wait_end() {
    let t = thread_state();
    if (*t).depth != 1 {
        return;
    }
    lock_gl();
    if dm_teardown_is_parking() != 0 {
        (*t).depth = 0;
        unlock_gl();
        dm_teardown_check_current_thread();
        return;
    }
    let current = (*t).current.ctx;
    context_activate(if current.is_null() {
        &raw mut g_default_context
    } else {
        current
    })
}

unsafe fn clear_local_tables() {
    h_glUseProgram(0);
    state_release_objects(&raw mut S);
    vao_release_buffers(&raw mut g_vao0);
    for i in 1..g_nfbs {
        let f = fb_of(i);
        if !f.is_null() {
            fb_release_attachments(f);
            free(f.cast())
        }
    }
    for i in 1..g_nvaos {
        let v = vao_of(i);
        if !v.is_null() {
            vao_release_buffers(v);
            free(v.cast())
        }
    }
    release_queries();
    free(g_fbs.cast());
    g_fbs = null_mut();
    g_nfbs = 0;
    g_capfbs = 0;
    free(g_vaos.cast());
    g_vaos = null_mut();
    g_nvaos = 0;
    g_capvaos = 0;
    g_vao0 = zeroed();
}
unsafe fn clear_shared_tables() {
    for i in 1..g_nsps {
        if !prog_of(i).is_null() {
            prog_free(i)
        }
    }
    for i in 1..g_nsps {
        if !shader_of(i).is_null() {
            shader_free(i)
        }
    }
    for i in 1..g_ntexs {
        h_glDeleteTextures(1, &i)
    }
    for i in 1..g_nrbs {
        h_glDeleteRenderbuffers(1, &i)
    }
    for i in 1..g_nbufs {
        h_glDeleteBuffers(1, &i)
    }
    for i in 1..g_nsos {
        h_glDeleteSamplers(1, &i)
    }
    free(g_sps.cast());
    g_sps = null_mut();
    g_nsps = 0;
    g_capsps = 0;
    free(g_texs.cast());
    g_texs = null_mut();
    g_ntexs = 0;
    g_captexs = 0;
    free(g_rbs.cast());
    g_rbs = null_mut();
    g_nrbs = 0;
    g_caprbs = 0;
    free(g_bufs.cast());
    g_bufs = null_mut();
    g_nbufs = 0;
    g_capbufs = 0;
    free(g_sos.cast());
    g_sos = null_mut();
    g_nsos = 0;
    g_capsos = 0;
    sync_clear();
}
unsafe extern "C" fn context_free(c: *mut gl_context) {
    let keep = if g_loaded_context == c {
        &raw mut g_default_context
    } else {
        g_loaded_context
    };
    context_activate(c);
    clear_local_tables();
    let share = (*c).share;
    (*share).users -= 1;
    let last = (*share).users == 0;
    if last {
        clear_shared_tables()
    }
    context_activate(keep);
    let mut link = &raw mut g_contexts;
    while *link != c {
        link = &raw mut (**link).next
    }
    *link = (*c).next;
    if last {
        free(share.cast())
    }
    free(c.cast());
}
unsafe fn egl_state() -> feo_egl_state {
    let t = thread_state();
    feo_egl_state {
        contexts: &raw mut g_contexts,
        surfaces: &raw mut g_surfaces,
        current: &raw mut (*t).current,
        next_handle: &raw mut g_next_handle,
        next_surface: &raw mut g_next_surface,
        error: &raw mut (*t).error,
        api: (*t).api,
        made: g_win.made,
        width: g_win.w,
        height: g_win.h,
    }
}
unsafe extern "C" fn egl_set_thread(c: *mut gl_context) -> i32 {
    match CURRENT_KEY.get().copied().flatten() {
        Some(key) => pthread_setspecific(key, c.cast()),
        None => -1,
    }
}
unsafe fn egl_binding() -> feo_egl_binding {
    feo_egl_binding {
        key_ok: i32::from(CURRENT_KEY.get().copied().flatten().is_some()),
        owner: pthread_self(),
        loaded: g_loaded_context,
        fallback: &raw mut g_default_context,
        viewport: (&raw mut S.vp).cast(),
        scissor: (&raw mut S.sc).cast(),
        set_thread: egl_set_thread,
        activate: context_activate,
        flush: context_flush,
        destroy: context_free,
    }
}
unsafe extern "C" fn egl_allocate(
    parent: *mut gl_context,
    major: i32,
    minor: i32,
    fixed: i32,
    es: *const gl_es_version,
) -> *mut gl_context {
    let c = zalloc(size_of::<gl_context>()).cast::<gl_context>();
    (*c).share = if parent.is_null() {
        zalloc(size_of::<gl_share>()).cast()
    } else {
        (*parent).share
    };
    (*(*c).share).users += 1;
    (*c).state = GL_STATE_DEFAULT;
    if fixed != 0 {
        ff_init(&raw mut (*c).fixed)
    }
    log!(
        "EGL context: OpenGL%s %d.%d%s%s",
        if es.is_null() { c"" } else { c" ES" }.as_ptr(),
        major,
        minor,
        if fixed != 0 {
            c" (with fixed function)"
        } else {
            c""
        }
        .as_ptr(),
        if parent.is_null() { c"" } else { c", shared" }.as_ptr()
    );
    c
}
unsafe extern "C" fn cur_release(binding: Id) {
    if binding.is_null() || dm_teardown_is_parking() != 0 || (*thread_state()).depth > 0 {
        return;
    }
    lock_gl();
    (*thread_state()).depth += 1;
    feo_gl_egl_release(egl_state(), egl_binding(), binding.cast());
    (*thread_state()).depth -= 1;
    unlock_gl()
}

unsafe extern "C" fn h_eglGetDisplay(_: Id) -> Id {
    dev_init();
    (&raw mut DISPLAY).cast()
}
unsafe extern "C" fn h_eglInitialize(_: Id, major: *mut i32, minor: *mut i32) -> u32 {
    dev_init();
    DISPLAY.initialized = true;
    if !major.is_null() {
        *major = 1
    }
    if !minor.is_null() {
        *minor = 5
    }
    EGL_TRUE
}
// The display and queue are process-wide. Their lifetime ends in dm_gl_teardown.
unsafe extern "C" fn h_eglTerminate(_: Id) -> u32 {
    EGL_TRUE
}
unsafe extern "C" fn h_eglBindAPI(api: u32) -> u32 {
    let t = thread_state();
    feo_gl_egl_api(api, &raw mut (*t).api, &raw mut (*t).error)
}
unsafe extern "C" fn h_eglChooseConfig(
    _: Id,
    attr: *const i32,
    cfg: *mut Id,
    n: i32,
    num: *mut i32,
) -> u32 {
    feo_gl_egl_choose((*thread_state()).api, attr, cfg, n, num)
}
unsafe extern "C" fn h_eglGetConfigs(_: Id, cfg: *mut Id, n: i32, num: *mut i32) -> u32 {
    feo_gl_egl_configs(cfg, n, num, &raw mut (*thread_state()).error)
}
unsafe extern "C" fn h_eglGetConfigAttrib(_: Id, cfg: Id, attr: i32, v: *mut i32) -> u32 {
    if feo_gl_egl_config(cfg, attr, v) == 0 {
        red!("eglGetConfigAttrib(%#x) not implemented (0)", attr)
    }
    EGL_TRUE
}
unsafe extern "C" fn h_eglQueryString(_: Id, name: i32) -> *const c_char {
    feo_gl_egl_string(name)
}
unsafe extern "C" fn h_eglGetError() -> i32 {
    ptr::replace(&raw mut (*thread_state()).error, 0x3000)
}
unsafe extern "C" fn h_eglQueryAPI() -> u32 {
    match (*thread_state()).api {
        0 => 0x30a0,
        api => api,
    }
}
unsafe extern "C" fn h_eglWaitNative(_: i32) -> u32 {
    EGL_TRUE
}
unsafe extern "C" fn h_eglWaitGL() -> u32 {
    EGL_TRUE
}
unsafe extern "C" fn h_eglDestroyContext(_: Id, handle: Id) -> u32 {
    feo_gl_egl_destroy_context(egl_state(), handle, context_free)
}
unsafe extern "C" fn h_eglCreatePbufferSurface(_: Id, cfg: Id, attr: *const i32) -> Id {
    let s = feo_gl_egl_surface(egl_state(), EGL_SURF_PBUFFER, cfg, attr, 0, 0, zalloc);
    if !s.is_null() {
        red!("eglCreatePbufferSurface: drawing into it is not implemented")
    }
    s
}
unsafe extern "C" fn h_eglCreateContext(_: Id, cfg: Id, share: Id, attr: *const i32) -> Id {
    feo_gl_egl_context(
        egl_state(),
        cfg,
        share,
        attr,
        (&raw const g_es_versions).cast(),
        6,
        egl_allocate,
    )
}
unsafe extern "C" fn h_eglCreateWindowSurface(_: Id, cfg: Id, _: Id, _: *const i32) -> Id {
    dev_init();
    let (mut w, mut h) = (0, 0);
    dm_vi_layer_size(&mut w, &mut h);
    if w <= 0 || h <= 0 {
        (w, h) = (1280, 720)
    }
    if P.open != 0 {
        pass_end()
    }
    if g_win.made == 0 || g_win.w != w as u32 || g_win.h != h as u32 {
        win_make(w as u32, h as u32)
    }
    DISPLAY.surface = true;
    feo_gl_egl_surface(egl_state(), EGL_SURF_WINDOW, cfg, null(), w, h, zalloc)
}
unsafe extern "C" fn h_eglQuerySurface(_: Id, handle: Id, attr: i32, v: *mut i32) -> u32 {
    let ok = feo_gl_egl_query(egl_state(), handle, attr, v);
    if ok == 0 && (*thread_state()).error == 0x3004 {
        red!("eglQuerySurface(%#x) not implemented", attr)
    }
    ok
}
unsafe extern "C" fn h_eglDestroySurface(_: Id, handle: Id) -> u32 {
    feo_gl_egl_destroy_surface(egl_state(), handle)
}
unsafe extern "C" fn h_eglMakeCurrent(d: Id, dr: Id, rd: Id, ctx: Id) -> u32 {
    CURRENT_KEY.get_or_init(|| {
        let mut key = 0;
        (pthread_key_create(&mut key, Some(cur_release)) == 0).then_some(key)
    });
    feo_gl_egl_make(egl_state(), egl_binding(), d, dr, rd, ctx)
}
unsafe extern "C" fn h_eglReleaseThread() -> u32 {
    let t = thread_state();
    if !(*t).current.ctx.is_null() {
        h_eglMakeCurrent(null_mut(), null_mut(), null_mut(), null_mut());
    }
    (*t).api = 0;
    (*t).error = 0x3000;
    EGL_TRUE
}
unsafe extern "C" fn h_eglGetCurrentContext() -> Id {
    let c = (*thread_state()).current.ctx;
    if c.is_null() { null_mut() } else { (*c).handle }
}
unsafe extern "C" fn h_eglGetCurrentDisplay() -> Id {
    (*thread_state()).current.display
}
unsafe extern "C" fn h_eglGetCurrentSurface(which: i32) -> Id {
    let t = thread_state();
    match which {
        0x3059 => (*t).current.draw,
        0x305a => (*t).current.read,
        _ => null_mut(),
    }
}
unsafe extern "C" fn h_eglSwapInterval(_: Id, n: i32) -> u32 {
    if S.swap_interval != n {
        S.swap_interval = n;
        log!("swap interval %d", n)
    }
    EGL_TRUE
}

static mut g_frames: u64 = 0;
static mut g_next_swap: u64 = 0;
static mut g_renderprogs_done: bool = false;
unsafe extern "C" fn h_eglSwapBuffers(_: Id, _: Id) -> u32 {
    dm_teardown_check_current_thread();
    dm_gfx_enter();
    let vsync = {
        let _pool = Pool::new();
        if g_win.made == 0 {
            let (mut w, mut h) = (0, 0);
            dm_vi_layer_size(&mut w, &mut h);
            win_make(
                if w > 0 { w as u32 } else { 1280 },
                if h > 0 { h as u32 } else { 720 },
            );
        }
        if g_pend_clear.bits != 0 {
            clears_flush()
        }
        let serial = cb_commit();
        let vsync = S.swap_interval.clamp(1, 4);
        let i = g_win.cur;
        g_win.ticket[i] = mtl_present_ext(
            g_win.serial[i],
            f64::from(vsync) / 60.,
            g_ev,
            serial,
            null(),
            1,
        );
        g_win.cur = (i + 1) % NWIN;
        vsync
    };
    // Release the suspend gate before waiting on the next surface.
    dm_gfx_leave();
    dm_teardown_check_current_thread();
    let ticket = g_win.ticket[g_win.cur];
    if ticket != 0 {
        mtl_present_wait(ticket)
    }
    dm_teardown_check_current_thread();
    if S.swap_interval > 0 {
        let period = 1_000_000_000 * vsync as u64 / 60;
        let now = now_ns();
        if mtl_link_active() != 0 && mtl_link_wait_tick(vsync, period * 2) != 0 {
            g_next_swap = now_ns() + period;
        } else {
            if g_next_swap > now {
                let wait = g_next_swap - now;
                nanosleep(
                    &[(wait / 1_000_000_000) as i64, (wait % 1_000_000_000) as i64],
                    null_mut(),
                );
            }
            let now = now_ns();
            g_next_swap = if g_next_swap != 0 && now < g_next_swap + period {
                g_next_swap + period
            } else {
                now + period
            };
        }
    }
    dm_teardown_check_current_thread();
    frame_end();
    renderprogs_job();
    EGL_TRUE
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_gl_thread_teardown_unlock() {
    egl_set_thread(null_mut());
    let t = thread_state();
    (*t).current = zeroed();
    if (*t).depth > 0 {
        (*t).depth = 0;
        unlock_gl()
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_gl_teardown() {
    let _pool = Pool::new();
    egl_set_thread(null_mut());
    let t = thread_state();
    (*t).error = 0x3000;
    (*t).api = 0;
    if g_dev.is_null() {
        dm_msl_trailer_teardown();
        return;
    }
    dm_gl_drain();
    lock_gl();
    (*t).depth = 1;
    pass_end();
    take(&raw mut g_cb, null_mut());
    g_pend_clear = zeroed();
    (*t).current = zeroed();
    while !g_contexts.is_null() {
        let c = g_contexts;
        (*c).destroyed = 1;
        (*c).owner = null_mut();
        (*c).draw = null_mut();
        (*c).read = null_mut();
        context_free(c);
    }
    context_activate(&raw mut g_default_context);
    clear_local_tables();
    clear_shared_tables();
    textures_teardown();
    draw_teardown();
    shaders_teardown();
    while !g_surfaces.is_null() {
        let s = g_surfaces;
        g_surfaces = (*s).next;
        free(s.cast())
    }
    DISPLAY = zeroed();
    g_default_share = zeroed();
    g_default_context = default_context();
    g_loaded_context = &raw mut g_default_context;
    S = GL_STATE_DEFAULT;
    g_next_handle = 2;
    g_next_surface = 3;
    g_next_swap = 0;
    g_frames = 0;
    g_renderprogs_done = false;
    g_gl_error = 0;
    dm_msl_trailer_teardown();
    device_teardown();
    (*t).depth = 0;
    unlock_gl()
}

// This module only reads the prefix of loader_abi::Module. The stride
// matches the allocation in the host's module registry.
#[repr(C)]
struct ModuleRecord {
    name: [c_char; 16],
    dir: *const c_char,
    base: *mut u8,
    size: usize,
    tail: [u8; 2576],
}
unsafe extern "C" {
    static mut g_nmod: i32;
    static mut g_mod: *const ModuleRecord;
    fn fgets(line: *mut c_char, size: i32, file: Id) -> *mut c_char;
    fn sscanf(s: *const c_char, fmt: *const c_char, ...) -> i32;

}
// In shader capture mode the renderer's own conversion jobs run at the
// first frame boundary after it has compiled a shader.
unsafe fn renderprogs_job() {
    if g_renderprogs_done || g_compiles == 0 {
        return;
    }
    let path = getenv(c"DM_GL_RENDERPROGS".as_ptr());
    if path.is_null() {
        return;
    }
    g_renderprogs_done = true;
    let main = (0..g_nmod)
        .rev()
        .map(|i| &*g_mod.add(i as usize))
        .find(|m| CStr::from_ptr(m.name.as_ptr()) == c"main");
    let f = fopen(path, c"r".as_ptr());
    let mut line = [0; 512];
    let (mut vertex, mut fragment, mut slot) = (0usize, 0usize, 0usize);
    let valid = !f.is_null()
        && !fgets(line.as_mut_ptr(), 512, f).is_null()
        && sscanf(
            line.as_ptr(),
            c"renderprogs %llx %llx %llx".as_ptr(),
            &raw mut vertex,
            &raw mut fragment,
            &raw mut slot,
        ) == 3;
    let Some(m) = main.filter(|m| {
        valid
            && slot.checked_add(8).is_some_and(|end| end <= m.size)
            && vertex < m.size
            && fragment < m.size
    }) else {
        log!(
            "[RED] DM_GL_RENDERPROGS %s: no job (main %s)",
            path,
            if main.is_some() { c"found" } else { c"missing" }.as_ptr()
        );
        if !f.is_null() {
            fclose(f);
        }
        return;
    };
    let manager = m.base.add(slot).cast::<Id>().read_unaligned();
    type Convert = unsafe extern "C" fn(Id, *const c_char) -> i32;
    let vs: Convert = std::mem::transmute(m.base.add(vertex));
    let fs: Convert = std::mem::transmute(m.base.add(fragment));
    let (mut nv, mut nf) = (0, 0);
    while !manager.is_null() && !fgets(line.as_mut_ptr(), 512, f).is_null() {
        if let Some(end) = line.iter_mut().find(|&&mut b| b == 0 || b == 10 || b == 13) {
            *end = 0
        }
        if line[1] != 32 {
            continue;
        }
        match line[0] {
            118 => {
                vs(manager, line.as_ptr().add(2));
                nv += 1
            }
            102 => {
                fs(manager, line.as_ptr().add(2));
                nf += 1
            }
            _ => {}
        }
    }
    fclose(f);
    log!(
        "render programs: the game converted %d vertex and %d fragment programs (DM_GL_RENDERPROGS, manager %p)",
        nv,
        nf,
        manager
    )
}
unsafe fn frame_end() {
    static mut PRIOR: [u64; 9] = [0; 9];
    g_frames += 1;
    let n = g_frames;
    if n <= 3 || n.is_multiple_of(300) {
        let counters = [
            &g_n_draw, &g_n_pass, &g_n_up, &g_n_blit, &g_n_cb, &g_sk_prog, &g_sk_pass, &g_sk_attr,
            &g_sk_pso,
        ];
        let now = counters.map(|x| x.load(Ordering::Relaxed));
        let diff = std::array::from_fn::<_, 9, _>(|i| now[i].wrapping_sub(PRIOR[i]));
        PRIOR = now;
        log!(
            "frame %llu: draws %llu, passes %llu, uploads %llu (%llu by blit), command buffers %llu (since the last record, %llu frames); pipelines so far %llu",
            n,
            diff[0],
            diff[1],
            diff[2],
            diff[3],
            diff[4],
            if n <= 3 { 1u64 } else { 300u64 },
            g_n_pso.load(Ordering::Relaxed)
        );
        if now[5..].iter().any(|&x| x != 0) {
            log!(
                "frame %llu: dropped draws since the last record: %llu no program, %llu no pass, %llu no attribute buffer, %llu no pipeline",
                n,
                diff[5],
                diff[6],
                diff[7],
                diff[8]
            )
        }
    }
    if n.is_multiple_of(1800) {
        let foot = crate::memstat::guest_file_vm()[0];
        let mut textures = 0u32;
        for i in 1..g_ntexs {
            let t = tex_of(i);
            if !t.is_null() && !(*t).tex.is_null() {
                textures += 1
            }
        }
        let mut buffers = 0u32;
        let mut bytes = 0usize;
        for i in 1..g_nbufs {
            let b = buf_of(i);
            if !b.is_null() && !(*b).mb.is_null() {
                buffers += 1;
                bytes += send!((*b).mb,c"length";usize)
            }
        }
        log!(
            "memory at frame %llu: footprint %.0f MB, Metal allocated %.0f MB; %u textures, %u buffers (%.0f MB), %d transient blocks",
            n,
            foot as f64 / 1048576.,
            send!(g_dev,c"currentAllocatedSize";usize) as f64 / 1048576.,
            textures,
            buffers,
            bytes as f64 / 1048576.,
            g_narena as i32
        )
    }
    dm_guest_frame_tick()
}
