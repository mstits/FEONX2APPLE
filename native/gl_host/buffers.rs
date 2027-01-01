// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// State queries not handled entirely by the raster and object modules.
unsafe extern "C" fn h_glGetString(n: u32) -> *const c_char {
    let (version, glsl) = if g_ctx_es.is_null() {
        (null(), null())
    } else {
        ((*g_ctx_es).version, (*g_ctx_es).glsl)
    };
    let s = feo_gl_query_string(n, version, glsl);
    if s.is_null() {
        gl_error(GL_INVALID_ENUM)
    } else if *s == 0 {
        red!("glGetString(%#x) not implemented", n)
    }
    s
}
unsafe extern "C" fn h_glGetStringi(n: u32, i: u32) -> *const c_char {
    feo_gl_query_extension(n, i)
}
// The GLSL compiler runs offline.
unsafe extern "C" fn h_glMaxShaderCompilerThreadsARB(_: u32) {}
unsafe extern "C" fn h_glIsEnabled(cap: u32) -> u32 {
    let v = feo_gl_raster_enabled(&raw const S, cap, F.tex2d, F.atest);
    if v >= 0 {
        return v as u32;
    }
    red!("glIsEnabled(%#x) not implemented (false)", cap);
    0
}
unsafe extern "C" fn h_glGetIntegerv(p: u32, v: *mut i32) {
    if feo_gl_raster_integer(&raw const S, p, v) != 0 {
        return;
    }
    *v = match p {
        GL_NUM_EXTENSIONS => feo_gl_query_count(),
        0xd52..=0xd57 => feo_gl_fb_bits(&raw const fb_host, p - 0xd52),
        GL_MAJOR_VERSION => {
            if g_ctx_es.is_null() {
                4
            } else {
                (*g_ctx_es).major
            }
        }
        GL_MINOR_VERSION => {
            if g_ctx_es.is_null() {
                5
            } else {
                (*g_ctx_es).minor
            }
        }
        GL_CONTEXT_PROFILE_MASK => g_ctx_profile,
        GL_MAX_TEXTURE_BUFFER_SIZE => texture_buffer_limit() as i32,
        0xc01 | 0x8825 => {
            let f = fb_of(S.fb);
            if f.is_null() {
                S.default_draw as i32
            } else if (*f).draw[0] == 0 {
                0
            } else {
                (GL_COLOR_ATTACHMENT0 + u32::from((*f).draw[0]) - 1) as i32
            }
        }
        0xb97 | 0x8ca3 => {
            let max = (1 << feo_gl_fb_bits(&raw const fb_host, 5)) - 1;
            S.st[usize::from(p != 0xb97)].r#ref.clamp(0, max)
        }
        0x8895 => (*cur_vao()).ebo.name as i32,
        _ => {
            static mut SEEN: [u32; 32] = [0; 32];
            static mut N: usize = 0;
            if N < 32 && !SEEN[..N].contains(&p) {
                SEEN[N] = p;
                N += 1;
                log!("[RED] glGetIntegerv(%#x) not implemented (0)", p);
            }
            0
        }
    };
}
unsafe extern "C" fn h_glGetIntegeri_v(t: u32, i: u32, v: *mut i32) {
    let e = feo_gl_raster_indexed(&raw const S, t, i, v);
    if e == GL_INVALID_ENUM {
        red!("glGetIntegeri_v(%#x, %u) not implemented", t, i)
    }
    check_status(e)
}
unsafe extern "C" fn h_glGetBooleanv(p: u32, v: *mut u8) {
    if feo_gl_raster_boolean(&raw const S, p, v) != 0 {
        return;
    }
    let mut iv = [0; 4];
    h_glGetIntegerv(p, iv.as_mut_ptr());
    *v = u8::from(iv[0] != 0)
}
unsafe extern "C" fn h_glGetFloatv(p: u32, v: *mut f32) {
    if feo_gl_raster_float(&raw const S, p, v) == 0 {
        red!("glGetFloatv(%#x) not implemented (0)", p);
        *v = 0.;
    }
}

unsafe extern "C" fn names_error(e: u32, caller: *const c_char, tag: u32, size: isize) {
    match e {
        0 => {}
        1 => red!("glBindBuffer target %#x not implemented", tag),
        2 => red!("%s target %#x not implemented", caller, tag),
        3 => red!("glGetBufferParameteriv(%#x) not implemented", tag),
        4 => red!("glBufferData with no buffer bound to %#x", tag),
        5 => red!("glBufferStorage(%#x, %ld) with no buffer bound", tag, size),
        _ => gl_error_at(e, caller),
    }
}
static mut NAMES: feo_names = unsafe {
    feo_names {
        state: &raw mut S,
        buffers: &raw mut g_bufs,
        nb: &raw mut g_nbufs,
        cb: &raw mut g_capbufs,
        arrays: &raw mut g_vaos,
        nv: &raw mut g_nvaos,
        cv: &raw mut g_capvaos,
        zero: &raw mut g_vao0,
        texture_objects: (&raw const S.units[0].tbuf.obj).cast(),
        unit_stride: size_of::<feo_gl_texture_unit>(),
        buffer_field: offset_of!(tex_t, buffer),
        detach: texture_buffer_attach,
        destroy: buf_free,
        error: names_error,
        transfer: buf_run,
    }
};
unsafe fn bound_buf(target: u32) -> *mut buf_t {
    feo_gl_names_bound(&raw const NAMES, target)
}
unsafe extern "C" fn h_glGenBuffers(n: i32, out: *mut u32) {
    names_error(
        feo_gl_names_generate(&raw const NAMES, FEO_BUFFER, n, out),
        c"h_glGenBuffers".as_ptr(),
        0,
        0,
    )
}
unsafe extern "C" fn h_glCreateBuffers(n: i32, out: *mut u32) {
    names_error(
        feo_gl_names_generate(&raw const NAMES, FEO_CREATED_BUFFER, n, out),
        c"h_glCreateBuffers".as_ptr(),
        0,
        0,
    )
}
unsafe extern "C" fn h_glDeleteBuffers(n: i32, v: *const u32) {
    feo_gl_names_delete(&raw const NAMES, FEO_BUFFER, n, v)
}
unsafe extern "C" fn h_glIsBuffer(b: u32) -> u32 {
    feo_gl_names_is(&raw const NAMES, FEO_BUFFER, b)
}
unsafe extern "C" fn h_glBindBuffer(t: u32, b: u32) {
    names_error(
        feo_gl_names_bind(&raw const NAMES, t, b),
        c"h_glBindBuffer".as_ptr(),
        t,
        0,
    )
}
unsafe extern "C" fn h_glBindBufferRange(t: u32, i: u32, b: u32, off: isize, len: isize) {
    names_error(
        feo_gl_names_range(&raw const NAMES, t, i, b, off, len),
        c"h_glBindBufferRange".as_ptr(),
        t,
        0,
    )
}
unsafe extern "C" fn h_glBindBufferBase(t: u32, i: u32, b: u32) {
    names_error(
        feo_gl_names_range(&raw const NAMES, t, i, b, 0, 0),
        c"h_glBindBufferBase".as_ptr(),
        t,
        0,
    )
}
unsafe extern "C" fn h_glGetBufferParameteriv(t: u32, p: u32, v: *mut i32) {
    names_error(
        feo_gl_names_query(bound_buf(t), p, v.cast(), 0),
        c"h_glGetBufferParameteriv".as_ptr(),
        p,
        0,
    )
}
unsafe extern "C" fn h_glGetBufferPointerv(t: u32, p: u32, v: *mut Id) {
    names_error(
        feo_gl_names_query(bound_buf(t), p, v.cast(), 1),
        c"h_glGetBufferPointerv".as_ptr(),
        p,
        0,
    )
}

unsafe extern "C" fn buf_allocate_shared(pending: Id, capacity: usize) -> Id {
    let _pool = Pool::new();
    let next = send!(g_dev,c"newBufferWithLength:options:",usize=>capacity,usize=>MTLResourceStorageModeShared;Id);
    let contents = send!(next,c"contents";Id);
    if contents.is_null() || send!(next,c"length";usize) < capacity {
        objc_release(next);
        return null_mut();
    }
    take(pending.cast(), next);
    contents
}
unsafe extern "C" fn buf_wait_serial(serial: u64, submit: i32) -> i32 {
    if submit != 0 {
        dm_gfx_enter();
        if !g_cb.is_null() {
            cb_commit();
        }
        dm_gfx_leave();
    }
    sync_wait(g_ev, serial, 10_000_000_000)
}
unsafe extern "C" fn buf_run(
    b: *mut buf_t,
    op: u32,
    off: isize,
    len: isize,
    flags: u32,
    data: *const c_void,
    caller: *const c_char,
    tag: u32,
) -> i32 {
    let mut next: Id = null_mut();
    let mb = if b.is_null() { null_mut() } else { (*b).mb };
    let mut host = feo_buffer_host {
        contents: send!(mb,c"contents";Id),
        capacity: send!(mb,c"length";usize),
        done: g_done.load(Ordering::Acquire),
        current: g_serial,
        wait_serial: 0,
        pending: (&raw mut next).cast(),
        allocate: buf_allocate_shared,
        wait: buf_wait_serial,
    };
    let status = feo_gl_buffer_run(b, &mut host, op, off, len, flags, data.cast_mut());
    if status == 0 {
        if !next.is_null() || (op == FEO_BUF_DATA && len == 0) {
            take(&raw mut (*b).mb, next)
        }
        return 1;
    }
    objc_release(next);
    let err = match status {
        FEO_BUF_MISSING => {
            if op == FEO_BUF_MAP {
                red!(
                    "%s(%#x, %ld, %ld) with no buffer storage",
                    caller,
                    tag,
                    off,
                    len
                )
            }
            if op == FEO_BUF_SUB_DATA {
                red!(
                    "%s(%#x, %ld, %ld) with no buffer storage",
                    caller,
                    tag,
                    off,
                    len
                )
            }
            GL_INVALID_OPERATION
        }
        FEO_BUF_OUTSIDE => {
            if op == FEO_BUF_MAP {
                red!(
                    "%s(%#x, %ld, %ld) outside the buffer",
                    caller,
                    tag,
                    off,
                    len
                )
            }
            if op == FEO_BUF_SUB_DATA {
                red!(
                    "%s(%#x, %ld, %ld) outside the buffer",
                    caller,
                    tag,
                    off,
                    len
                )
            }
            GL_INVALID_VALUE
        }
        FEO_BUF_TIMEOUT => {
            red!(
                "%s(%#x, %ld, %ld) timed out waiting for GPU serial %llu",
                caller,
                tag,
                off,
                len,
                host.wait_serial
            );
            GL_OUT_OF_MEMORY
        }
        _ => status,
    };
    gl_error_at(err, caller);
    0
}
unsafe extern "C" fn buf_wait_gpu(
    b: *mut buf_t,
    caller: *const c_char,
    target: u32,
    off: isize,
    len: isize,
) -> i32 {
    buf_run(b, FEO_BUF_WAIT, off, len, 0, null(), caller, target)
}
macro_rules! buffer_io {
    ($name:ident,$op:expr,$t:expr,$off:expr,$n:expr,$f:expr,$p:expr) => {
        feo_gl_names_io(
            &raw const NAMES,
            $op,
            $t,
            $off,
            $n,
            $f,
            $p,
            concat!(stringify!($name), "\0").as_ptr().cast(),
        )
    };
}
unsafe extern "C" fn h_glBufferData(t: u32, n: isize, p: *const c_void, u: u32) {
    buffer_io!(h_glBufferData, FEO_BUF_DATA, t, 0, n, u, p);
}
unsafe extern "C" fn h_glNamedBufferData(b: u32, n: isize, p: *const c_void, u: u32) {
    buffer_io!(
        h_glNamedBufferData,
        FEO_BUF_NAMED | FEO_BUF_DATA,
        b,
        0,
        n,
        u,
        p
    );
}
unsafe extern "C" fn h_glBufferStorage(t: u32, n: isize, p: *const c_void, f: u32) {
    buffer_io!(h_glBufferStorage, FEO_BUF_STORAGE, t, 0, n, f, p);
}
unsafe extern "C" fn h_glNamedBufferStorage(b: u32, n: isize, p: *const c_void, f: u32) {
    buffer_io!(
        h_glNamedBufferStorage,
        FEO_BUF_NAMED | FEO_BUF_STORAGE,
        b,
        0,
        n,
        f,
        p
    );
}
unsafe extern "C" fn h_glBufferSubData(t: u32, off: isize, n: isize, p: *const c_void) {
    buffer_io!(h_glBufferSubData, FEO_BUF_SUB_DATA, t, off, n, 0, p);
}
unsafe extern "C" fn h_glNamedBufferSubData(b: u32, off: isize, n: isize, p: *const c_void) {
    buffer_io!(
        h_glNamedBufferSubData,
        FEO_BUF_NAMED | FEO_BUF_SUB_DATA,
        b,
        off,
        n,
        0,
        p
    );
}
unsafe extern "C" fn h_glGetBufferSubData(t: u32, off: isize, n: isize, p: Id) {
    buffer_io!(h_glGetBufferSubData, FEO_BUF_READ, t, off, n, 0, p);
}
unsafe extern "C" fn h_glMapBuffer(t: u32, a: u32) -> Id {
    buffer_io!(h_glMapBuffer, FEO_BUF_MAP_ALL, t, 0, 0, a, null())
}
unsafe extern "C" fn h_glMapNamedBuffer(b: u32, a: u32) -> Id {
    buffer_io!(
        h_glMapNamedBuffer,
        FEO_BUF_NAMED | FEO_BUF_MAP_ALL,
        b,
        0,
        0,
        a,
        null()
    )
}
unsafe extern "C" fn h_glMapBufferRange(t: u32, off: isize, n: isize, a: u32) -> Id {
    buffer_io!(h_glMapBufferRange, FEO_BUF_MAP, t, off, n, a, null())
}
unsafe extern "C" fn h_glMapNamedBufferRange(b: u32, off: isize, n: isize, a: u32) -> Id {
    buffer_io!(
        h_glMapNamedBufferRange,
        FEO_BUF_NAMED | FEO_BUF_MAP,
        b,
        off,
        n,
        a,
        null()
    )
}
unsafe extern "C" fn h_glUnmapBuffer(t: u32) -> u32 {
    u32::from(feo_gl_names_unmap(&raw const NAMES, t, 0, 0) == 0)
}
unsafe extern "C" fn h_glUnmapNamedBuffer(b: u32) -> u32 {
    let e = feo_gl_names_unmap(&raw const NAMES, b, 1, 0);
    check_status(e);
    u32::from(e == 0)
}
// Shared Metal storage does not need explicit CPU cache flushes.
unsafe extern "C" fn h_glFlushMappedBufferRange(_: u32, _: isize, _: isize) {}
unsafe extern "C" fn h_glFlushMappedNamedBufferRange(b: u32, _: isize, _: isize) {
    names_error(
        feo_gl_names_unmap(&raw const NAMES, b, 1, 1),
        c"h_glFlushMappedNamedBufferRange".as_ptr(),
        b,
        0,
    )
}

// Never dereference a guest sync handle until the live set has returned
// the original owned pointer. The set follows the active share group.
type SyncSet = std::collections::HashMap<usize, *mut sync_t>;
static mut g_syncs: Id = null_mut();
unsafe fn sync_owned(s: *const c_void) -> *mut sync_t {
    if g_syncs.is_null() {
        return null_mut();
    }
    (*g_syncs.cast::<SyncSet>())
        .get(&(s as usize))
        .copied()
        .unwrap_or(null_mut())
}
unsafe fn sync_new(serial: u64, from_nvn: i32) -> Id {
    if g_syncs.is_null() {
        g_syncs = Box::into_raw(Box::new(SyncSet::new())).cast()
    }
    let s = Box::into_raw(Box::new(sync_t { serial, from_nvn }));
    (*g_syncs.cast::<SyncSet>()).insert(s as usize, s);
    s.cast()
}
unsafe fn sync_clear() {
    if !g_syncs.is_null() {
        let set = Box::from_raw(g_syncs.cast::<SyncSet>());
        for s in set.into_values() {
            drop(Box::from_raw(s))
        }
        g_syncs = null_mut();
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_gl_event() -> Id {
    g_ev
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_gl_sync_publish(serial: u64, from_nvn: i32) -> Id {
    gl_enter();
    let s = if g_ev.is_null() {
        null_mut()
    } else {
        sync_new(serial, from_nvn)
    };
    gl_leave();
    s
}
unsafe extern "C" fn sync_signal(slot: Id, imported: i32) -> u64 {
    let event = if imported != 0 { mtl_nvn_event() } else { g_ev };
    if !slot.is_null() {
        store(slot.cast(), event)
    }
    send!(event,c"signaledValue";u64)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_gl_sync_serial(
    sync: *const c_void,
    serial: *mut u64,
    from_nvn: *mut i32,
) -> i32 {
    gl_enter();
    let status = feo_gl_buffer_sync_export(sync_owned(sync), g_serial, serial, from_nvn);
    if status == 2 {
        dm_gfx_enter();
        cb_commit();
        dm_gfx_leave()
    }
    gl_leave();
    i32::from(status != 0)
}
unsafe fn sync_wait(event: Id, serial: u64, timeout_ns: u64) -> i32 {
    let mut ms = feo_gl_buffer_wait_ms(
        send!(event,c"signaledValue";u64),
        serial,
        timeout_ns,
        i32::from(!event.is_null()),
    );
    if ms == u64::MAX {
        return 1;
    }
    while ms != 0 {
        dm_teardown_check_current_thread();
        let step = ms.min(10);
        if send!(event,c"waitUntilSignaledValue:timeoutMS:",u64=>serial,u64=>step;bool) {
            return 1;
        }
        if dm_teardown_is_parking() != 0 {
            dm_teardown_check_current_thread()
        }
        ms -= step;
    }
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_gl_wait_serial(serial: u64, timeout_ns: u64) -> i32 {
    sync_wait(g_ev, serial, timeout_ns)
}
unsafe extern "C" fn h_glFenceSync(_: u32, _: u32) -> Id {
    if g_pend_clear.bits != 0 {
        clears_flush()
    }
    if !g_q.is_null() {
        cb_get();
    }
    sync_new(g_serial, 0)
}
unsafe extern "C" fn h_glDeleteSync(s: Id) {
    if s.is_null() {
        return;
    }
    if !g_syncs.is_null()
        && let Some(owned) = (*g_syncs.cast::<SyncSet>()).remove(&(s as usize))
    {
        drop(Box::from_raw(owned));
        return;
    }
    gl_error(GL_INVALID_VALUE)
}
unsafe extern "C" fn h_glIsSync(s: Id) -> u32 {
    u32::from(!sync_owned(s).is_null())
}
unsafe extern "C" fn h_glGetSynciv(s: Id, p: u32, count: i32, length: *mut i32, values: *mut i32) {
    check_status(feo_gl_buffer_sync_value(
        sync_owned(s),
        p,
        count,
        length,
        values,
        sync_signal,
    ))
}
unsafe fn wait_plan(s: Id, client: i32, flags: u32, timeout: u64) -> (feo_wait_plan, Owned) {
    let mut event = Owned(null_mut());
    let plan = feo_gl_buffer_sync_plan(
        sync_owned(s),
        client,
        flags,
        timeout,
        g_serial,
        (&raw mut event.0).cast(),
        sync_signal,
    );
    if plan.result == 0x911d {
        gl_error(GL_INVALID_VALUE)
    }
    (plan, event)
}
unsafe extern "C" fn h_glWaitSync(s: Id, flags: u32, timeout: u64) {
    let (plan, event) = wait_plan(s, 0, flags, timeout);
    if plan.wait == 0 {
        return;
    }
    if g_pend_clear.bits != 0 {
        clears_flush()
    }
    pass_end();
    send!(cb_get(),c"encodeWaitForEvent:value:",Id=>event.0,u64=>plan.serial;());
}
// The host has no shader writes. Shared buffers and a single ordered queue
// already guarantee visibility for the operations this renderer supports.
unsafe extern "C" fn h_glMemoryBarrier(_: u32) {}
unsafe extern "C" fn h_glClientWaitSync(s: Id, flags: u32, timeout: u64) -> u32 {
    let (plan, event) = wait_plan(s, 1, flags, timeout);
    if plan.commit != 0 {
        dm_gfx_enter();
        cb_commit();
        dm_gfx_leave()
    }
    if plan.wait == 0 {
        return plan.result;
    }
    gl_wait_begin();
    let ready = sync_wait(event.0, plan.serial, timeout);
    gl_wait_end();
    if ready != 0 {
        GL_CONDITION_SATISFIED
    } else {
        GL_TIMEOUT_EXPIRED
    }
}

unsafe extern "C" fn h_glGenVertexArrays(n: i32, out: *mut u32) {
    names_error(
        feo_gl_names_generate(&raw const NAMES, FEO_VERTEX_ARRAY, n, out),
        c"h_glGenVertexArrays".as_ptr(),
        0,
        0,
    )
}
unsafe extern "C" fn h_glDeleteVertexArrays(n: i32, v: *const u32) {
    feo_gl_names_delete(&raw const NAMES, FEO_VERTEX_ARRAY, n, v)
}
unsafe extern "C" fn h_glBindVertexArray(v: u32) {
    feo_gl_names_array(&raw const NAMES, v)
}
unsafe extern "C" fn h_glIsVertexArray(v: u32) -> u32 {
    feo_gl_names_is(&raw const NAMES, FEO_VERTEX_ARRAY, v)
}
unsafe extern "C" fn h_glEnableVertexAttribArray(i: u32) {
    feo_gl_names_enable(&raw const NAMES, S.vao, i, 1)
}
unsafe extern "C" fn h_glDisableVertexAttribArray(i: u32) {
    feo_gl_names_enable(&raw const NAMES, S.vao, i, 0)
}
unsafe extern "C" fn h_glEnableVertexArrayAttrib(v: u32, i: u32) {
    feo_gl_names_enable(&raw const NAMES, v, i, 1)
}
unsafe extern "C" fn h_glVertexAttribPointer(
    i: u32,
    size: i32,
    kind: u32,
    norm: u32,
    stride: i32,
    p: *const c_void,
) {
    let v = cur_vao();
    if feo_gl_draw_pointer(v, i, size, kind, norm, stride, p, S.array_buf.name) == 0 {
        gl_error(GL_INVALID_VALUE);
        return;
    }
    buf_bind_set(
        &raw mut (*v).b[i as usize].buf,
        S.array_buf.name,
        S.array_buf.obj,
    );
}
unsafe extern "C" fn h_glVertexAttribIPointer(
    i: u32,
    size: i32,
    kind: u32,
    stride: i32,
    p: *const c_void,
) {
    if !(1..=4).contains(&size) {
        gl_error(GL_INVALID_VALUE);
        return;
    }
    if !(GL_BYTE..=GL_UNSIGNED_INT).contains(&kind) {
        gl_error(GL_INVALID_ENUM);
        return;
    }
    h_glVertexAttribPointer(i, size, kind, 0, stride, p)
}
unsafe extern "C" fn h_glVertexAttribDivisor(i: u32, d: u32) {
    if feo_gl_draw_divisor(cur_vao(), i, d, 1) == 0 {
        gl_error(GL_INVALID_VALUE)
    }
}
unsafe extern "C" fn h_glVertexAttribFormat(i: u32, size: i32, kind: u32, norm: u32, rel: u32) {
    if i >= 16 || rel > 2047 {
        gl_error(GL_INVALID_VALUE);
        return;
    }
    feo_gl_draw_format(&raw mut (*cur_vao()).a[i as usize], size, kind, norm, rel)
}
unsafe extern "C" fn h_glVertexAttribBinding(i: u32, bi: u32) {
    if feo_gl_draw_binding(cur_vao(), i, bi) == 0 {
        gl_error(GL_INVALID_VALUE)
    }
}
unsafe extern "C" fn h_glBindVertexBuffer(bi: u32, b: u32, off: isize, stride: i32) {
    let v = cur_vao();
    if feo_gl_draw_buffer(v, bi, off, stride) == 0 {
        gl_error(GL_INVALID_VALUE);
        return;
    }
    let obj = buf_of(b);
    if !obj.is_null() {
        (*obj).created = 1
    }
    buf_bind_set(&raw mut (*v).b[bi as usize].buf, b, obj)
}
unsafe extern "C" fn h_glVertexBindingDivisor(bi: u32, d: u32) {
    if feo_gl_draw_divisor(cur_vao(), bi, d, 0) == 0 {
        gl_error(GL_INVALID_VALUE)
    }
}
unsafe extern "C" fn h_glVertexAttrib4f(i: u32, x: f32, y: f32, z: f32, w: f32) {
    if i < 16 {
        S.va[i as usize] = [x, y, z, w]
    }
}
unsafe extern "C" fn h_glVertexAttrib4fv(i: u32, v: *const f32) {
    if i < 16 {
        S.va[i as usize] = v.cast::<[f32; 4]>().read_unaligned()
    }
}

unsafe fn ff_pointer(
    array: u32,
    size: i32,
    kind: u32,
    stride: i32,
    data: *const c_void,
    caller: &CStr,
) {
    let p = feo_gl_fixed_pointer(&raw const F, array, size, kind, stride);
    if p.index == -1 {
        red!("glTexCoordPointer for texture unit %d", F.client_unit);
        return;
    }
    if p.index < 0 {
        gl_error_at(GL_INVALID_VALUE, caller.as_ptr());
        return;
    }
    if p.bgra != 0 {
        red!("%s with GL_BGRA components: read as RGBA", caller.as_ptr())
    }
    if p.doubles != 0 {
        red!(
            "%s of doubles: Metal reads no double vertex attribute",
            caller.as_ptr()
        )
    }
    h_glVertexAttribPointer(p.index as u32, size, kind, p.norm, stride, data)
}
unsafe extern "C" fn h_glVertexPointer(n: i32, t: u32, s: i32, p: *const c_void) {
    ff_pointer(GL_VERTEX_ARRAY, n, t, s, p, c"h_glVertexPointer")
}
unsafe extern "C" fn h_glColorPointer(n: i32, t: u32, s: i32, p: *const c_void) {
    ff_pointer(GL_COLOR_ARRAY, n, t, s, p, c"h_glColorPointer")
}
unsafe extern "C" fn h_glNormalPointer(t: u32, s: i32, p: *const c_void) {
    ff_pointer(GL_NORMAL_ARRAY, 3, t, s, p, c"h_glNormalPointer")
}
unsafe extern "C" fn h_glTexCoordPointer(n: i32, t: u32, s: i32, p: *const c_void) {
    ff_pointer(GL_TEXTURE_COORD_ARRAY, n, t, s, p, c"h_glTexCoordPointer")
}
unsafe extern "C" fn h_glClientActiveTexture(u: u32) {
    check_status(feo_gl_fixed_client(&raw mut F, u) as u32)
}
unsafe fn client_state(a: u32, on: u8) {
    let i = feo_gl_fixed_array(&raw const F, a);
    if i < 0 {
        red!(
            "gl%sClientState(%#x) not implemented",
            if on != 0 { c"Enable" } else { c"Disable" }.as_ptr(),
            a
        );
        return;
    }
    (*cur_vao()).a[i as usize].on = on;
}
unsafe extern "C" fn h_glEnableClientState(a: u32) {
    client_state(a, 1)
}
unsafe extern "C" fn h_glDisableClientState(a: u32) {
    client_state(a, 0)
}
unsafe extern "C" fn h_glColor4f(r: f32, g: f32, b: f32, a: f32) {
    h_glColor4fv([r, g, b, a].as_ptr())
}
unsafe extern "C" fn h_glColor3f(r: f32, g: f32, b: f32) {
    h_glColor4f(r, g, b, 1.)
}
unsafe extern "C" fn h_glColor4fv(v: *const f32) {
    feo_gl_fixed_color(&raw mut F, v)
}
unsafe extern "C" fn h_glColor4ub(r: u32, g: u32, b: u32, a: u32) {
    feo_gl_fixed_color_bytes(&raw mut F, r, g, b, a)
}
unsafe fn ff_result(rc: i32, caller: &CStr) {
    if rc < 0 {
        red!(
            "fixed-function texture matrix on unsupported unit %d",
            S.unit
        )
    } else if rc != 0 {
        gl_error_at(rc as u32, caller.as_ptr())
    }
}
unsafe fn ff_matrix_op(op: u32, v: *const f32, caller: &CStr) {
    ff_result(feo_gl_fixed_matrix(&raw mut F, S.unit, op, v), caller)
}
unsafe extern "C" fn h_glMatrixMode(m: u32) {
    check_status(feo_gl_fixed_mode(&raw mut F, m) as u32)
}
unsafe extern "C" fn h_glLoadIdentity() {
    ff_matrix_op(FF_IDENTITY, null(), c"h_glLoadIdentity")
}
unsafe extern "C" fn h_glLoadMatrixf(m: *const f32) {
    ff_matrix_op(FF_LOAD, m, c"h_glLoadMatrixf")
}
unsafe extern "C" fn h_glMultMatrixf(m: *const f32) {
    ff_matrix_op(FF_MULTIPLY, m, c"h_glMultMatrixf")
}
unsafe extern "C" fn h_glPushMatrix() {
    ff_matrix_op(FF_PUSH, null(), c"h_glPushMatrix")
}
unsafe extern "C" fn h_glPopMatrix() {
    ff_matrix_op(FF_POP, null(), c"h_glPopMatrix")
}
unsafe extern "C" fn h_glRotatef(a: f32, x: f32, y: f32, z: f32) {
    ff_matrix_op(FF_ROTATE, [a, x, y, z].as_ptr(), c"h_glRotatef")
}
unsafe extern "C" fn h_glTranslatef(x: f32, y: f32, z: f32) {
    ff_matrix_op(FF_TRANSLATE, [x, y, z].as_ptr(), c"h_glTranslatef")
}
unsafe extern "C" fn h_glScalef(x: f32, y: f32, z: f32) {
    ff_matrix_op(FF_SCALE, [x, y, z].as_ptr(), c"h_glScalef")
}
unsafe extern "C" fn h_glOrtho(l: f64, r: f64, b: f64, t: f64, n: f64, f: f64) {
    ff_result(
        feo_gl_fixed_projection(&raw mut F, S.unit, 0, l, r, b, t, n, f),
        c"m_ortho",
    )
}
unsafe extern "C" fn h_glOrthof(l: f32, r: f32, b: f32, t: f32, n: f32, f: f32) {
    h_glOrtho(l.into(), r.into(), b.into(), t.into(), n.into(), f.into())
}
unsafe extern "C" fn h_glFrustum(l: f64, r: f64, b: f64, t: f64, n: f64, f: f64) {
    ff_result(
        feo_gl_fixed_projection(&raw mut F, S.unit, 1, l, r, b, t, n, f),
        c"h_glFrustum",
    )
}
unsafe fn ff_env(target: u32, p: u32, vector: i32, kind: u32, data: *const c_void) {
    match feo_gl_fixed_env(&raw mut F, S.unit, target, p, vector, kind, data) {
        -1 => red!("glTexEnv on texture unit %d", S.unit),
        -2 => red!("GL_COMBINE is not implemented"),
        -3 => gl_error_at(GL_INVALID_ENUM, c"tex_env_mode".as_ptr()),
        0 => {}
        e => gl_error_at(e as u32, c"tex_env_params".as_ptr()),
    }
}
unsafe extern "C" fn h_glTexEnvf(t: u32, p: u32, v: f32) {
    ff_env(t, p, 0, GL_FLOAT, (&raw const v).cast())
}
unsafe extern "C" fn h_glTexEnvi(t: u32, p: u32, v: i32) {
    ff_env(t, p, 0, GL_INT, (&raw const v).cast())
}
unsafe extern "C" fn h_glTexEnvfv(t: u32, p: u32, v: *const f32) {
    ff_env(t, p, 1, GL_FLOAT, v.cast())
}
unsafe extern "C" fn h_glTexEnviv(t: u32, p: u32, v: *const i32) {
    ff_env(t, p, 1, GL_INT, v.cast())
}
unsafe extern "C" fn h_glAlphaFunc(f: u32, value: f32) {
    check_status(feo_gl_fixed_alpha(&raw mut F, f, value) as u32)
}
