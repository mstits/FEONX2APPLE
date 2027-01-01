// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! EGL configuration and binding policy. The GL dispatch lock serializes the
//! lists with context activation and host teardown. Handles are integer tokens,
//! never guest addresses. The renderer owns the storage for each GL share group.
use std::{ffi::c_char, ffi::c_void, mem::offset_of, ptr, slice};

type Handle = *mut c_void;
const ES: u32 = 0x30a0;
const GL: u32 = 0x30a2;
const GL_BIT: i32 = 8;
const ES_BITS: i32 = 0x45;
const BAD_ACCESS: i32 = 0x3002;
const BAD_ALLOC: i32 = 0x3003;
const BAD_ATTRIBUTE: i32 = 0x3004;
const BAD_CONTEXT: i32 = 0x3006;
const BAD_MATCH: i32 = 0x3009;
const BAD_PARAMETER: i32 = 0x300c;
const BAD_SURFACE: i32 = 0x300d;
const NONE: i32 = 0x3038;
const WIDTH: i32 = 0x3057;
const HEIGHT: i32 = 0x3056;
const CONFIG_ID: i32 = 0x3028;
const RENDERABLE_TYPE: i32 = 0x3040;
const WINDOW: i32 = 1;
const PBUFFER: i32 = 2;

// As in the pinned renderer, ChooseConfig accepts a terminated attribute
// list; the two creation APIs also limit the number of pairs they inspect.
unsafe fn attributes(mut src: *const i32, count: usize, mut visit: impl FnMut(i32, i32)) {
    if src.is_null() {
        return;
    }
    for _ in 0..count {
        let key = unsafe { src.read_unaligned() };
        if key == NONE {
            break;
        }
        unsafe {
            visit(key, src.add(1).read_unaligned());
            src = src.add(2);
        }
    }
}

fn config_id(cfg: Handle) -> i32 {
    if cfg.addr() == 2 { 2 } else { 1 }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_egl_api(api: u32, current: *mut u32, error: *mut i32) -> u32 {
    match api {
        0 => (), // SDL can rebind before choosing its API.
        ES | GL => unsafe { *current = api },
        _ => {
            unsafe { *error = BAD_PARAMETER };
            return 0;
        }
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_egl_choose(
    api: u32,
    attr: *const i32,
    cfg: *mut Handle,
    n: i32,
    num: *mut i32,
) -> u32 {
    let mut mask = 0;
    unsafe {
        attributes(attr, usize::MAX, |key, value| {
            if key == RENDERABLE_TYPE && value != -1 {
                mask = value;
            }
        });
        if !cfg.is_null() && n > 0 {
            let desktop = mask & GL_BIT != 0 || (mask & ES_BITS == 0 && api != ES);
            cfg.write_unaligned(ptr::without_provenance_mut(if desktop { 1 } else { 2 }));
        }
        if !num.is_null() {
            num.write_unaligned(1);
        }
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_egl_configs(
    cfg: *mut Handle,
    n: i32,
    num: *mut i32,
    error: *mut i32,
) -> u32 {
    if num.is_null() {
        unsafe { *error = BAD_PARAMETER };
        return 0;
    }
    let mut count = 2;
    if !cfg.is_null() {
        count = n.clamp(0, 2);
        for i in 0..count as usize {
            unsafe {
                cfg.add(i)
                    .write_unaligned(ptr::without_provenance_mut(i + 1))
            };
        }
    }
    unsafe { num.write_unaligned(count) };
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_egl_config(cfg: Handle, attr: i32, out: *mut i32) -> i32 {
    let id = config_id(cfg);
    let value = match attr {
        0x3020 => 32,
        0x3021..=0x3024 | 0x3026 => 8,
        0x3025 => 24,
        CONFIG_ID => id,
        0x3031 | 0x3032 | 0x302e => 0,
        0x3033 => 5, // PBUFFER | WINDOW
        RENDERABLE_TYPE | 0x3042 => {
            if id == 2 {
                ES_BITS
            } else {
                GL_BIT
            }
        }
        0x3027 => NONE,
        _ => {
            if !out.is_null() {
                unsafe { out.write_unaligned(0) };
            }
            return 0;
        }
    };
    if !out.is_null() {
        unsafe { out.write_unaligned(value) };
    }
    1
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_egl_string(name: i32) -> *const c_char {
    match name {
        0x3053 => c"NVIDIA",
        0x3054 => c"1.5",
        0x3055 => c"EGL_KHR_create_context",
        0x308d => c"OpenGL OpenGL_ES",
        _ => return ptr::null(),
    }
    .as_ptr()
}

#[repr(C)]
struct Version {
    major: i32,
    minor: i32,
    version: *const c_char,
    glsl: *const c_char,
}

#[repr(C)]
struct Surface {
    handle: Handle,
    kind: i32,
    destroyed: i32,
    config_id: i32,
    width: u32,
    height: u32,
    next: *mut Surface,
}

// Only the leading fields of gl_context are visible here. The trailing GL
// tables, fixed-function matrices and ARC objects never cross this boundary.
#[repr(C)]
struct Context {
    fixed: i32,
    profile: i32,
    sized: i32,
    destroyed: i32,
    es: *const Version,
    handle: Handle,
    draw: *mut Surface,
    read: *mut Surface,
    owner: Handle,
    share: Handle,
    next: *mut Context,
}

#[repr(C)]
struct Current {
    display: Handle,
    ctx: *mut Context,
    draw: Handle,
    read: Handle,
}

#[repr(C)]
struct State {
    contexts: *mut *mut Context,
    surfaces: *mut *mut Surface,
    current: *mut Current,
    next_handle: *mut usize,
    next_surface: *mut usize,
    error: *mut i32,
    api: u32,
    made: i32,
    width: u32,
    height: u32,
}

// Pthread and Metal operations are synchronous. Callbacks may access the
// global list heads, so never hold references into those lists across a call.
#[repr(C)]
struct Binding {
    key_ok: i32,
    owner: Handle,
    loaded: *mut Context,
    default: *mut Context,
    viewport: *mut i32,
    scissor: *mut i32,
    set_thread: unsafe extern "C" fn(*mut Context) -> i32,
    activate: unsafe extern "C" fn(*mut Context),
    flush: unsafe extern "C" fn(),
    destroy: unsafe extern "C" fn(*mut Context),
}

const _: () = {
    assert!(size_of::<Version>() == 24);
    assert!(size_of::<Surface>() == 40 && offset_of!(Surface, next) == 32);
    assert!(size_of::<Context>() == 72 && offset_of!(Context, owner) == 48);
    assert!(size_of::<Current>() == 32 && size_of::<State>() == 64);
    assert!(size_of::<Binding>() == 80 && offset_of!(Binding, set_thread) == 48);
};

impl State {
    unsafe fn fail<T: Default>(&self, error: i32) -> T {
        unsafe { *self.error = error };
        T::default()
    }

    unsafe fn context(&self, handle: Handle) -> *mut Context {
        unsafe {
            let mut c = *self.contexts;
            while !c.is_null() {
                if (*c).handle == handle && (*c).destroyed == 0 {
                    return c;
                }
                c = (*c).next;
            }
        }
        ptr::null_mut()
    }

    unsafe fn surface(&self, handle: Handle) -> *mut Surface {
        unsafe {
            let mut s = *self.surfaces;
            while !s.is_null() {
                if (*s).handle == handle && (*s).destroyed == 0 {
                    return s;
                }
                s = (*s).next;
            }
        }
        ptr::null_mut()
    }

    unsafe fn busy(&self, s: *mut Surface, skip: *mut Context, current: *mut Context) -> bool {
        unsafe {
            let mut c = *self.contexts;
            while !c.is_null() {
                if c != skip
                    && c != current
                    && !(*c).owner.is_null()
                    && ((*c).draw == s || (*c).read == s)
                {
                    return true;
                }
                c = (*c).next;
            }
        }
        false
    }

    unsafe fn collect(&self, s: *mut Surface) {
        unsafe {
            if s.is_null() || (*s).destroyed == 0 || self.busy(s, ptr::null_mut(), ptr::null_mut())
            {
                return;
            }
            let mut link = self.surfaces;
            while !(*link).is_null() {
                if *link == s {
                    *link = (*s).next;
                    free(s.cast());
                    return;
                }
                link = &raw mut (**link).next;
            }
        }
    }

    unsafe fn collect_pair(&self, draw: *mut Surface, read: *mut Surface) {
        unsafe {
            self.collect(draw);
            if read != draw {
                self.collect(read);
            }
        }
    }

    unsafe fn release(&self, ops: &Binding, c: *mut Context) {
        if c.is_null() {
            return;
        }
        unsafe {
            let (draw, read) = ((*c).draw, (*c).read);
            (*c).owner = ptr::null_mut();
            (*c).draw = ptr::null_mut();
            (*c).read = ptr::null_mut();
            if ops.loaded == c {
                (ops.flush)();
            }
            self.collect_pair(draw, read);
            if (*c).destroyed != 0 {
                (ops.destroy)(c);
            }
        }
    }
}

unsafe extern "C" {
    fn free(p: *mut c_void);
}

unsafe fn take_handle(next: *mut usize) -> Handle {
    unsafe {
        let token = *next;
        *next = token.wrapping_add(1);
        ptr::without_provenance_mut(token)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_egl_surface(
    st: State,
    kind: i32,
    cfg: Handle,
    attr: *const i32,
    mut width: i32,
    mut height: i32,
    alloc: unsafe extern "C" fn(usize) -> Handle,
) -> Handle {
    unsafe {
        if kind == PBUFFER {
            attributes(attr, 32, |key, value| match key {
                WIDTH => width = value,
                HEIGHT => height = value,
                _ => (),
            });
            if width < 0 || height < 0 {
                return st.fail(BAD_PARAMETER);
            }
        }
        let s = alloc(size_of::<Surface>()).cast::<Surface>();
        if s.is_null() {
            return st.fail(BAD_ALLOC);
        }
        let handle = take_handle(st.next_surface);
        s.write(Surface {
            handle,
            kind,
            destroyed: 0,
            config_id: config_id(cfg),
            width: width as u32,
            height: height as u32,
            next: *st.surfaces,
        });
        *st.surfaces = s;
        handle
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_egl_query(st: State, handle: Handle, attr: i32, out: *mut i32) -> u32 {
    unsafe {
        let s = st.surface(handle);
        if s.is_null() {
            return st.fail(BAD_SURFACE);
        }
        if out.is_null() {
            return st.fail(BAD_PARAMETER);
        }
        let window = (*s).kind == WINDOW && st.made != 0;
        let value = match attr {
            WIDTH => (if window { st.width } else { (*s).width }) as i32,
            HEIGHT => (if window { st.height } else { (*s).height }) as i32,
            CONFIG_ID => (*s).config_id,
            0x3086 => 0x3084, // BACK_BUFFER
            0x3093 => 0x3095, // BUFFER_DESTROYED
            0x3099 => 0x309a, // DEFAULT
            0x3090..=0x3092 => -1,
            // These attributes are inapplicable to windows. Leave the output intact.
            0x3058 | 0x3080..=0x3083 if (*s).kind != PBUFFER => return 1,
            0x3058 | 0x3082 | 0x3083 => 0,
            0x3080 | 0x3081 => 0x305c, // NO_TEXTURE
            0x3087 | 0x309d => 0x308a,
            0x3088 => 0x308b,
            _ => return st.fail(BAD_ATTRIBUTE),
        };
        out.write_unaligned(value);
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_egl_destroy_surface(st: State, handle: Handle) -> u32 {
    unsafe {
        let s = st.surface(handle);
        if s.is_null() {
            return st.fail(BAD_SURFACE);
        }
        (*s).destroyed = 1;
        st.collect(s);
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_egl_context(
    st: State,
    cfg: Handle,
    share: Handle,
    attr: *const i32,
    versions: *const Version,
    len: usize,
    create: unsafe extern "C" fn(*mut Context, i32, i32, i32, *const Version) -> *mut Context,
) -> Handle {
    let (mut major, mut minor, mut flags, mut profile) = (1, 0, 0, 1);
    unsafe {
        attributes(attr, 16, |key, value| match key {
            0x3098 => major = value,
            0x30fb => minor = value,
            0x30fc => flags = value,
            0x30fd => profile = value,
            _ => (),
        });
        let parent = if share.is_null() {
            ptr::null_mut()
        } else {
            st.context(share)
        };
        if !share.is_null() && parent.is_null() {
            return st.fail(BAD_CONTEXT);
        }
        let parent_es = !parent.is_null() && !(*parent).es.is_null();
        let use_es = match st.api {
            0 if cfg.is_null() => parent_es,
            0 => config_id(cfg) == 2,
            api => api == ES,
        };
        if !parent.is_null() && parent_es != use_es {
            return st.fail(BAD_MATCH);
        }
        let es = if use_es {
            let Some(version) = slice::from_raw_parts(versions, len)
                .iter()
                .find(|v| v.major == major && v.minor == minor)
            else {
                return st.fail(BAD_MATCH);
            };
            ptr::from_ref(version)
        } else {
            ptr::null()
        };
        // Desktop 3.1 removed fixed function; 3.2 added compatibility profiles.
        let fixed = if use_es {
            major == 1
        } else {
            major < 3
                || (major == 3 && minor == 0 && flags & 2 == 0)
                || ((major, minor) >= (3, 2) && profile == 2)
        };
        let c = create(parent, major, minor, fixed.into(), es);
        if c.is_null() {
            return st.fail(BAD_ALLOC);
        }
        (*c).es = es;
        (*c).fixed = fixed.into();
        (*c).profile = if fixed { 2 } else { 1 };
        (*c).handle = take_handle(st.next_handle);
        (*c).next = *st.contexts;
        *st.contexts = c;
        (*c).handle
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_egl_destroy_context(
    st: State,
    handle: Handle,
    destroy: unsafe extern "C" fn(*mut Context),
) -> u32 {
    unsafe {
        let c = st.context(handle);
        if c.is_null() {
            return st.fail(BAD_CONTEXT);
        }
        (*c).destroyed = 1;
        if (*c).owner.is_null() {
            destroy(c);
        }
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_egl_release(st: State, ops: Binding, binding: *mut Context) {
    // A key destructor can receive a stale binding after renderer cleanup.
    unsafe {
        let mut c = *st.contexts;
        while !c.is_null() {
            if c == binding {
                st.release(&ops, c);
                return;
            }
            c = (*c).next;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_egl_make(
    st: State,
    ops: Binding,
    display: Handle,
    dr: Handle,
    rd: Handle,
    handle: Handle,
) -> u32 {
    unsafe {
        if ops.key_ok == 0 {
            return st.fail(BAD_ALLOC);
        }
        let c = if handle.is_null() {
            ptr::null_mut()
        } else {
            st.context(handle)
        };
        if !handle.is_null() && c.is_null() {
            return st.fail(BAD_CONTEXT);
        }
        if c.is_null() && (!dr.is_null() || !rd.is_null()) {
            return st.fail(BAD_MATCH);
        }
        let draw = if dr.is_null() {
            ptr::null_mut()
        } else {
            st.surface(dr)
        };
        let read = if dr == rd {
            draw
        } else if rd.is_null() {
            ptr::null_mut()
        } else {
            st.surface(rd)
        };
        if (!dr.is_null() && draw.is_null()) || (!rd.is_null() && read.is_null()) {
            return st.fail(BAD_SURFACE);
        }
        if draw.is_null() != read.is_null() {
            return st.fail(BAD_MATCH);
        }
        let old = (*st.current).ctx;
        if !c.is_null() && c != old && !(*c).owner.is_null() {
            return st.fail(BAD_ACCESS);
        }
        if !draw.is_null() && (st.busy(draw, c, old) || (draw != read && st.busy(read, c, old))) {
            return st.fail(BAD_ACCESS);
        }
        // The previous binding survives every failure, including a failed
        // pthread_setspecific. Only start releasing objects after this point.
        if (ops.set_thread)(c) != 0 {
            return st.fail(BAD_ALLOC);
        }
        let mut previous = None;
        if old != c {
            st.release(&ops, old);
        } else if !c.is_null() {
            previous = Some(((*c).draw, (*c).read));
        }
        *st.current = Current {
            display: if c.is_null() {
                ptr::null_mut()
            } else {
                display
            },
            ctx: c,
            draw: dr,
            read: rd,
        };
        (ops.activate)(if c.is_null() { ops.default } else { c });
        if !c.is_null() {
            (*c).owner = ops.owner;
            (*c).draw = draw;
            (*c).read = read;
            if !draw.is_null() && (*c).sized == 0 && ((*draw).kind == PBUFFER || st.made != 0) {
                let (w, h) = if (*draw).kind == WINDOW {
                    (st.width, st.height)
                } else {
                    ((*draw).width, (*draw).height)
                };
                (*c).sized = 1;
                for rect in [ops.viewport, ops.scissor] {
                    *rect.add(2) = w as i32;
                    *rect.add(3) = h as i32;
                }
            }
        }
        if let Some((draw, read)) = previous {
            st.collect_pair(draw, read);
        }
    }
    1
}
