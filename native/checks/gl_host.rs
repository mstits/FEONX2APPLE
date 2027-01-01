// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Link the same client with either the pinned GL implementation or Rust.
//! The display observer replaces the window only. Both runs use a real GPU,
//! the guarded entry table, the big-stack implementation and shader sources.
#![allow(unsafe_op_in_unsafe_fn)]
#[cfg(test)]
mod memstat {
    // The fixture only submits 256 frames. A sample before the 1,800th
    // would mean the renderer called the memory sampler on the fast path.
    pub(crate) fn guest_file_vm() -> [u64; 4] {
        panic!("unexpected early memory sample")
    }
}
#[path = "../bigstack.rs"]
mod bigstack;
#[cfg(test)]
#[path = "../gl_buffer.rs"]
mod gl_buffer;
#[cfg(test)]
#[path = "../gl_capture.rs"]
mod gl_capture;
#[cfg(test)]
#[path = "../gl_draw.rs"]
mod gl_draw;
#[cfg(test)]
#[path = "../gl_egl.rs"]
mod gl_egl;
#[cfg(test)]
#[path = "../gl_encoder.rs"]
mod gl_encoder;
#[cfg(test)]
#[path = "../gl_fixed.rs"]
mod gl_fixed;
#[cfg(test)]
#[path = "../gl_framebuffer.rs"]
mod gl_framebuffer;
#[cfg(test)]
#[path = "../gl_host.rs"]
mod gl_host;
#[cfg(test)]
#[path = "../gl_lookup.rs"]
mod gl_lookup;
#[cfg(test)]
#[path = "../gl_program.rs"]
mod gl_program;
#[cfg(test)]
#[path = "../gl_query.rs"]
mod gl_query;
#[cfg(test)]
#[path = "../gl_raster.rs"]
mod gl_raster;
#[cfg(test)]
#[path = "../gl_sampler.rs"]
mod gl_sampler;
#[cfg(test)]
#[path = "../gl_shader.rs"]
mod gl_shader;
#[cfg(test)]
#[path = "../gl_state.rs"]
mod gl_state;
#[cfg(test)]
#[path = "../gl_texture.rs"]
mod gl_texture;
#[cfg(test)]
#[path = "../gl_transfer.rs"]
mod gl_transfer;
#[cfg(test)]
#[path = "../gl_uniform.rs"]
mod gl_uniform;
#[cfg(test)]
#[path = "../gl_upload.rs"]
mod gl_upload;
#[allow(unused_imports, dead_code, clippy::duplicated_attributes)]
#[path = "../metal_library.rs"]
mod metal_library;
use std::{
    ffi::{CStr, c_char, c_void},
    ptr::{null, null_mut},
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};
type Id = *mut c_void;
#[repr(C)]
struct Entry {
    name: *const c_char,
    ptr: Id,
}
#[link(name = "Metal", kind = "framework")]
unsafe extern "C" {
    fn MTLCreateSystemDefaultDevice() -> Id;
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    static __dso_handle: u8;
    fn getsectiondata(
        image: *const u8,
        segment: *const c_char,
        section: *const c_char,
        len: *mut usize,
    ) -> *const u8;
    fn dm_gl_drain();
    fn dm_gl_teardown();
    fn dm_gl_thread_teardown_unlock();
    fn dm_gl_event() -> Id;
    fn dm_gl_sync_publish(serial: u64, imported: i32) -> Id;
    fn dm_gl_sync_serial(sync: *const c_void, serial: *mut u64, from_nvn: *mut i32) -> i32;
    fn dm_gl_wait_serial(serial: u64, timeout: u64) -> i32;
}
#[unsafe(no_mangle)]
static g_nmod: i32 = 0;
#[unsafe(no_mangle)]
static g_mod: usize = 0;

#[cfg(test)]
core::arch::global_asm!(
    ".text",
    ".globl _fixture_gl_spawn",
    "_fixture_gl_spawn: b _posix_spawnp",
    ".globl _fixture_gl_wait",
    "_fixture_gl_wait: b _waitpid"
);

static GATES: AtomicU64 = AtomicU64::new(0);
static SURFACES: AtomicU64 = AtomicU64::new(0);
static PRESENTS: AtomicU64 = AtomicU64::new(0);
static TICKS: AtomicU64 = AtomicU64::new(0);
static STACK_CALLS: AtomicU64 = AtomicU64::new(0);
#[unsafe(no_mangle)]
extern "C" fn dm_gfx_enter() {
    GATES.fetch_add(1, Ordering::Relaxed);
}
#[unsafe(no_mangle)]
extern "C" fn dm_gfx_leave() {
    assert!(GATES.fetch_sub(1, Ordering::Relaxed) > 0)
}
#[unsafe(no_mangle)]
extern "C" fn dm_guest_frame_tick() {
    TICKS.fetch_add(1, Ordering::Relaxed);
}
#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(sp: usize) -> i32 {
    assert_ne!(sp, 0);
    STACK_CALLS.fetch_add(1, Ordering::Relaxed);
    let anchor = GUEST_SP.load(Ordering::Relaxed);
    if anchor != 0 && (sp as u64).abs_diff(anchor) < 128 * 1024 {
        SWITCHES.fetch_add(1, Ordering::Relaxed);
        1
    } else {
        0
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_teardown_is_parking() -> i32 {
    0
}
#[unsafe(no_mangle)]
extern "C" fn dm_teardown_check_current_thread() {}
#[unsafe(no_mangle)]
extern "C" fn now_ns() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_vi_layer_size(w: *mut i32, h: *mut i32) {
    *w = 64;
    *h = 64
}
#[unsafe(no_mangle)]
extern "C" fn mtl_device_classic() -> Id {
    static DEVICE: OnceLock<usize> = OnceLock::new();
    *DEVICE.get_or_init(|| unsafe { MTLCreateSystemDefaultDevice() as usize }) as Id
}
#[unsafe(no_mangle)]
extern "C" fn mtl_ext_tex(tex: Id) -> u64 {
    assert!(!tex.is_null());
    SURFACES.fetch_add(1, Ordering::Relaxed) + 1
}
#[unsafe(no_mangle)]
extern "C" fn mtl_ext_tex_release(serial: u64) {
    assert_ne!(serial, 0)
}
#[unsafe(no_mangle)]
extern "C" fn mtl_present_ext(
    serial: u64,
    period: f64,
    event: Id,
    value: u64,
    crop: *const i32,
    ll: i32,
) -> u64 {
    assert_ne!(serial, 0);
    assert!((1. / 60. ..=4. / 60.).contains(&period));
    assert!(!event.is_null());
    assert_ne!(value, 0);
    assert!(crop.is_null());
    assert_eq!(ll, 1);
    PRESENTS.fetch_add(1, Ordering::Relaxed) + 1
}
#[unsafe(no_mangle)]
extern "C" fn mtl_present_wait(ticket: u64) {
    assert_eq!(GATES.load(Ordering::Relaxed), 0);
    assert!((1..=PRESENTS.load(Ordering::Relaxed)).contains(&ticket))
}
#[unsafe(no_mangle)]
extern "C" fn mtl_link_active() -> i32 {
    1
}
#[unsafe(no_mangle)]
extern "C" fn mtl_link_wait_tick(vsyncs: i32, timeout: u64) -> i32 {
    assert_eq!(timeout, 2 * (vsyncs as u64 * 1_000_000_000 / 60));
    1
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_nvn_event() -> Id {
    dm_gl_event()
}
#[unsafe(no_mangle)]
extern "C" fn dm_msl_trailer_map(_: Id, _: Id) -> i32 {
    0
}
#[unsafe(no_mangle)]
extern "C" fn dm_msl_trailer_read(_: Id, _: Id, _: Id) -> i32 {
    0
}
#[unsafe(no_mangle)]
extern "C" fn dm_msl_trailer_teardown() {}

unsafe fn entries() -> &'static [Entry] {
    let mut n = 0;
    let table = getsectiondata(
        &raw const __dso_handle,
        c"__DATA".as_ptr(),
        c"swhle".as_ptr(),
        &mut n,
    );
    assert_eq!(n, 330 * size_of::<Entry>());
    std::slice::from_raw_parts(table.cast(), 330)
}
unsafe fn direct(name: &CStr) -> Id {
    entries()
        .iter()
        .find(|e| CStr::from_ptr(e.name) == name)
        .expect("missing GL import")
        .ptr
}
macro_rules! import{
    ($name:literal($($ty:ty),*) $(->$ret:ty)?)=>{
        std::mem::transmute::<Id,unsafe extern "C" fn($($ty),*)$(->$ret)?>(direct($name))
    }
}
unsafe fn check_imports() {
    let lookup = import!(c"eglGetProcAddress"(*const c_char)->Id);
    let mut names = std::collections::BTreeSet::new();
    for e in entries() {
        assert_ne!(e.ptr, null_mut());
        assert!(names.insert(CStr::from_ptr(e.name)));
        assert_eq!(lookup(e.name), e.ptr);
    }
    for name in names {
        println!("{}", name.to_str().unwrap())
    }
    assert!(lookup(c"glAnUnknownProcedure".as_ptr()).is_null());
    assert_eq!(lookup(c"glBindBufferARB".as_ptr()), direct(c"glBindBuffer"));
}
unsafe fn open() -> (Id, Id, Id) {
    let display = import!(c"eglGetDisplay"(Id)->Id)(null_mut());
    assert!(!display.is_null());
    let (mut major, mut minor) = (0, 0);
    assert_eq!(
        import!(c"eglInitialize"(Id,*mut i32,*mut i32)->u32)(display, &mut major, &mut minor),
        1
    );
    assert_eq!((major, minor), (1, 5));
    assert_eq!(import!(c"eglBindAPI"(u32)->u32)(0x30a0), 1);
    let surface = import!(c"eglCreateWindowSurface"(Id,Id,Id,*const i32)->Id)(
        display,
        null_mut(),
        null_mut(),
        null(),
    );
    assert!(!surface.is_null());
    let context = import!(c"eglCreateContext"(Id,Id,Id,*const i32)->Id)(
        display,
        null_mut(),
        null_mut(),
        null(),
    );
    assert!(!context.is_null());
    assert_eq!(
        import!(c"eglMakeCurrent"(Id,Id,Id,Id)->u32)(display, surface, surface, context),
        1
    );
    (display, surface, context)
}
unsafe fn close(d: Id, s: Id, c: Id) {
    assert_eq!(import!(c"eglReleaseThread"()->u32)(), 1);
    assert_eq!(import!(c"eglDestroyContext"(Id,Id)->u32)(d, c), 1);
    assert_eq!(import!(c"eglDestroySurface"(Id,Id)->u32)(d, s), 1);
    dm_gl_drain();
    dm_gl_thread_teardown_unlock();
    dm_gl_teardown();
    assert!(dm_gl_event().is_null());
    assert_eq!(GATES.load(Ordering::Relaxed), 0);
}
// Exercise register-only and split-stack entry points with calls from a
// thread the test classifies as a guest. Nested entries on the real host
// stack must not allocate a second stack.
static GUEST_SP: AtomicU64 = AtomicU64::new(0);
static SWITCHES: AtomicU64 = AtomicU64::new(0);
unsafe fn differentials(d: Id, s: Id, c: Id) {
    let err = import!(c"glGetError"()->u32);
    let viewport = import!(c"glViewport"(i32, i32, i32, i32));
    let integer = import!(c"glGetIntegerv"(u32,*mut i32));
    let generate = import!(c"glGenBuffers"(i32,*mut u32));
    let bind = import!(c"glBindBuffer"(u32, u32));
    let data = import!(c"glBufferData"(u32,isize,*const c_void,u32));
    let is_buffer = import!(c"glIsBuffer"(u32)->u32);
    let map = import!(c"glMapBufferRange"(u32,isize,isize,u32)->Id);
    let unmap = import!(c"glUnmapBuffer"(u32)->u32);
    let bytes = import!(c"glGetBufferSubData"(u32, isize, isize, Id));
    let delete = import!(c"glDeleteBuffers"(i32,*const u32));
    let create = import!(c"eglCreateContext"(Id,Id,Id,*const i32)->Id);
    let make = import!(c"eglMakeCurrent"(Id,Id,Id,Id)->u32);
    let destroy = import!(c"eglDestroyContext"(Id,Id)->u32);
    let shader = import!(c"glCreateShader"(u32)->u32);
    let source = import!(c"glShaderSource"(u32,i32,*const *const c_char,*const i32));
    let text = import!(c"glGetShaderSource"(u32,i32,*mut i32,*mut c_char));
    let program = import!(c"glCreateProgram"()->u32);
    let attach = import!(c"glAttachShader"(u32, u32));
    let detach = import!(c"glDetachShader"(u32, u32));
    let delete_shader = import!(c"glDeleteShader"(u32));
    let delete_program = import!(c"glDeleteProgram"(u32));
    let status = import!(c"glGetShaderiv"(u32,u32,*mut i32));
    let gen_tex = import!(c"glGenTextures"(i32,*mut u32));
    let bind_tex = import!(c"glBindTexture"(u32, u32));
    let upload = import!(c"glTexImage2D"(u32,i32,i32,i32,i32,i32,u32,u32,*const c_void));
    let read = import!(c"glGetTexImage"(u32, i32, u32, u32, Id));
    let del_tex = import!(c"glDeleteTextures"(i32,*const u32));
    let clear_color = import!(c"glClearColor"(f32, f32, f32, f32));
    let clear = import!(c"glClear"(u32));
    let pixels = import!(c"glReadPixels"(i32, i32, i32, i32, u32, u32, Id));
    let interval = import!(c"eglSwapInterval"(Id,i32)->u32);
    let swap = import!(c"eglSwapBuffers"(Id,Id)->u32);
    let fence = import!(c"glFenceSync"(u32,u32)->Id);
    let live = import!(c"glIsSync"(Id)->u32);
    let wait = import!(c"glClientWaitSync"(Id,u32,u64)->u32);
    let release = import!(c"glDeleteSync"(Id));
    let mut v = [0; 4];
    const ARRAY: u32 = 0x8892;
    const TEXTURE: u32 = 0xde1;
    const RGBA: u32 = 0x1908;
    const BYTE: u32 = 0x1401;
    GUEST_SP.store((&raw const v).addr() as u64, Ordering::Relaxed);
    for i in 0..256i32 {
        let pool = objc_autoreleasePoolPush();
        let (w, h) = (1 + i % 17, 1 + i / 17);
        viewport(i - 127, 100 - i, w, h);
        let mut b = 0;
        generate(1, &mut b);
        bind(ARRAY, b);
        let mut input: Vec<u32> = (0..w * h)
            .map(|x| (x as u32).wrapping_mul(0x31357923) ^ (i as u32).wrapping_mul(0xabdef083))
            .collect();
        let n = (input.len() * 4) as isize;
        data(ARRAY, n, input.as_ptr().cast(), 0x88e4);
        let idx = (i as usize * 13) % input.len();
        let ptr = map(ARRAY, (idx * 4) as isize, 4, 2);
        assert!(!ptr.is_null());
        input[idx] ^= 0xff00cafe;
        ptr.cast::<u32>().write_unaligned(input[idx]);
        assert_eq!(unmap(ARRAY), 1);
        let mut output = vec![0u32; input.len()];
        bytes(ARRAY, 0, n, output.as_mut_ptr().cast());
        assert_eq!(input, output);

        let other = create(
            d,
            null_mut(),
            if i % 2 == 0 { c } else { null_mut() },
            null(),
        );
        assert!(!other.is_null());
        assert_eq!(make(d, s, s, other), 1);
        assert_eq!(is_buffer(b), u32::from(i % 2 == 0));
        viewport(i, i, 64, 64);
        assert_eq!(make(d, s, s, c), 1);
        assert_eq!(destroy(d, other), 1);
        integer(0xba2, v.as_mut_ptr());
        assert_eq!(v, [i - 127, 100 - i, w, h]);
        assert_eq!(is_buffer(b), 1);
        delete(1, &b);
        assert_eq!(is_buffer(b), 0);

        let sh = shader(if i % 2 == 0 { 0x8b31 } else { 0x8b30 });
        let pr = program();
        let strings = [c"void main()".as_ptr(), c" {{}}".as_ptr()];
        source(sh, 2, strings.as_ptr(), null());
        let mut out = [0i8; 64];
        let mut len = 0;
        text(sh, i % 32 + 1, &mut len, out.as_mut_ptr());
        assert_eq!(len, (i % 32).min(16));
        assert_eq!(
            CStr::from_ptr(out.as_ptr()).to_bytes(),
            &b"void main() {{}}"[..len as usize]
        );
        attach(pr, sh);
        delete_shader(sh);
        let mut deleted = 0;
        status(sh, 0x8b80, &mut deleted);
        assert_eq!(deleted, 1);
        detach(pr, sh);
        delete_program(pr);

        let mut tex = 0;
        gen_tex(1, &mut tex);
        bind_tex(TEXTURE, tex);
        upload(
            TEXTURE,
            0,
            0x8058,
            w,
            h,
            0,
            RGBA,
            BYTE,
            input.as_ptr().cast(),
        );
        output.fill(0);
        read(TEXTURE, 0, RGBA, BYTE, output.as_mut_ptr().cast());
        assert_eq!(input, output);
        del_tex(1, &tex);
        let rgba = [i as u8, 255 - i as u8, (i as u8).rotate_left(3), 255];
        let [r, g, b, a] = rgba.map(|x| f32::from(x) / 255.);
        clear_color(r, g, b, a);
        clear(0x4000);
        let mut actual = [0u8; 4];
        pixels(i % 64, i / 4, 1, 1, RGBA, BYTE, actual.as_mut_ptr().cast());
        assert_eq!(actual, rgba);
        let sy = fence(0x9117, 0);
        assert_eq!(live(sy), 1);
        let (mut serial, mut owner) = (0, 0);
        assert_eq!(dm_gl_sync_serial(sy, &mut serial, &mut owner), 1);
        assert_eq!(owner, 0);
        assert_ne!(serial, 0);
        assert!(matches!(wait(sy, 1, 2_000_000_000), 0x911a | 0x911c));
        release(sy);
        assert_eq!(live(sy), 0);
        assert_eq!(err(), 0);
        assert_eq!(interval(d, i % 6), 1);
        assert_eq!(swap(d, s), 1);
        println!("{v:?} {len} {actual:?} {output:?}");
        objc_autoreleasePoolPop(pool)
    }
    GUEST_SP.store(0, Ordering::Relaxed);
    assert!(SWITCHES.load(Ordering::Relaxed) >= 256);
    assert_eq!(TICKS.load(Ordering::Relaxed), 256);
    assert_eq!(PRESENTS.load(Ordering::Relaxed), 256);
}

fn main() {
    unsafe {
        assert!(
            !mtl_device_classic().is_null(),
            "GL hardware checks require Metal"
        );
        let pool = objc_autoreleasePoolPush();
        check_imports();
        let (d, s, c) = open();
        differentials(d, s, c);
        let sync = dm_gl_sync_publish(0, 0);
        let (mut serial, mut imported) = (0, 0);
        assert!(!sync.is_null());
        assert_ne!(dm_gl_sync_serial(sync, &mut serial, &mut imported), 0);
        assert_eq!(dm_gl_wait_serial(serial, 1_000_000_000), 1);
        close(d, s, c);
        #[cfg(test)]
        for textures in [true, false] {
            let (d, s, c) = open();
            gl_host::check_device(textures);
            close(d, s, c);
        }
        assert!(STACK_CALLS.load(Ordering::Relaxed) > 0);
        objc_autoreleasePoolPop(pool)
    }
}
