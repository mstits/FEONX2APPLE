// SPDX-License-Identifier: MIT
//! Replay the same guest calls through both C dispatch surfaces. Include
//! internal ownership and sizing so deferred destruction errors are visible.
#[cfg(adapted)]
#[path = "../gl_egl.rs"]
mod gl_egl;

use std::ffi::{CStr, c_char, c_void};
use std::io::Write;
use std::ptr::{null, null_mut, without_provenance_mut};

type H = *mut c_void;
const NIL: H = null_mut();
const D: H = without_provenance_mut(5);
const BAD: H = without_provenance_mut(0xdeadbeef);
const END: i32 = 0x3038;

unsafe extern "C" {
    fn select_slot(id: i32);
    fn exit_slot();
    fn fixture(w: i32, h: i32, made: i32, fail: i32);
    fn snapshot(out: *mut u64, cap: usize) -> usize;
    fn h_eglBindAPI(api: u32) -> u32;
    fn h_eglQueryAPI() -> u32;
    fn h_eglGetError() -> i32;
    fn h_eglChooseConfig(d: H, attr: *const i32, cfg: *mut H, n: i32, num: *mut i32) -> u32;
    fn h_eglGetConfigs(d: H, cfg: *mut H, n: i32, num: *mut i32) -> u32;
    fn h_eglGetConfigAttrib(d: H, cfg: H, attr: i32, out: *mut i32) -> u32;
    fn h_eglQueryString(d: H, name: i32) -> *const c_char;
    fn h_eglCreateContext(d: H, cfg: H, share: H, attr: *const i32) -> H;
    fn h_eglCreatePbufferSurface(d: H, cfg: H, attr: *const i32) -> H;
    fn h_eglCreateWindowSurface(d: H, cfg: H, win: H, attr: *const i32) -> H;
    fn h_eglQuerySurface(d: H, surface: H, attr: i32, out: *mut i32) -> u32;
    fn h_eglDestroySurface(d: H, surface: H) -> u32;
    fn h_eglDestroyContext(d: H, ctx: H) -> u32;
    fn h_eglMakeCurrent(d: H, dr: H, rd: H, ctx: H) -> u32;
    fn h_eglReleaseThread() -> u32;
    fn h_eglGetCurrentContext() -> H;
    fn h_eglGetCurrentDisplay() -> H;
    fn h_eglGetCurrentSurface(which: i32) -> H;
}

struct Trace(Vec<u64>);
impl Trace {
    fn record(&mut self, value: u32) {
        self.0.push(value.into());
        self.0.push(unsafe { h_eglGetError() } as u64);
    }
    fn token(&mut self, value: H) {
        self.0.push(value.addr() as u64);
        self.0.push(unsafe { h_eglGetError() } as u64);
    }
    fn state(&mut self) {
        unsafe {
            self.0.push(h_eglQueryAPI().into());
            self.0.push(h_eglGetCurrentContext().addr() as u64);
            self.0.push(h_eglGetCurrentDisplay().addr() as u64);
            for which in [0x3059, 0x305a, 0] {
                self.0.push(h_eglGetCurrentSurface(which).addr() as u64);
            }
            let mut values = [0; 128];
            let n = snapshot(values.as_mut_ptr(), values.len());
            self.0.extend_from_slice(&values[..n]);
        }
    }
    fn bind(&mut self, draw: H, read: H, ctx: H) {
        self.record(unsafe { h_eglMakeCurrent(D, draw, read, ctx) });
        self.state();
    }
}

unsafe fn round(t: &mut Trace, i: i32) {
    let gl = without_provenance_mut(1);
    let es = without_provenance_mut(2);
    let cfg = [NIL, gl, es, BAD][i as usize % 4];
    let mut value = -2;
    unsafe {
        select_slot(0);
        t.record(h_eglBindAPI(
            [0, 0x30a0, 0x30a2, 0x30a1, 0xffff][i as usize % 5],
        ));
        t.record(h_eglBindAPI(0));
        t.state();
        let mut configs = [BAD; 3];
        let mut count = 92;
        let n = i % 6 - 2;
        let p = if i % 7 == 0 {
            null_mut()
        } else {
            configs.as_mut_ptr()
        };
        let num = if i % 11 == 0 {
            null_mut()
        } else {
            &raw mut count
        };
        t.record(h_eglGetConfigs(D, p, n, num));
        t.0.push(count as u64);
        t.0.extend(configs.map(|c| c.addr() as u64));
        let attrs = [0x3040, i & 127, 0x3020, 3, 0x3040, -1, END];
        t.record(h_eglChooseConfig(
            D,
            if i % 13 == 0 { null() } else { attrs.as_ptr() },
            p,
            n,
            num,
        ));
        t.0.push(count as u64);
        t.0.extend(configs.map(|c| c.addr() as u64));
        for attr in 0x3020..=0x3044 {
            t.record(h_eglGetConfigAttrib(D, cfg, attr, &mut value));
            t.0.push(value as u64);
        }
        for name in [0x3053, 0x3054, 0x3055, 0x308d, 0] {
            let s = h_eglQueryString(D, name);
            if !s.is_null() {
                t.0.extend(CStr::from_ptr(s).to_bytes().iter().map(|&v| v as u64));
            }
            t.0.push(0);
        }
        let w = if i % 3 == 0 { 0 } else { 320 + i };
        let h = 240 + i * 2;
        fixture(w, h, 0, 0);
        let win = h_eglCreateWindowSurface(D, cfg, NIL, null());
        t.token(win);
        let dims = [0x3057, -1, 0x3056, h, 0x3057, w, END];
        let pb = h_eglCreatePbufferSurface(D, cfg, dims.as_ptr());
        t.token(pb);
        t.token(h_eglCreatePbufferSurface(
            D,
            cfg,
            [0x3056, -1, END].as_ptr(),
        ));
        let mut limit = [0; 66];
        limit[62..].copy_from_slice(&[0x3056, h, 0x3056, -1]);
        let pb2 = h_eglCreatePbufferSurface(D, cfg, limit.as_ptr());
        t.token(pb2);
        fixture(w + 120, h + 31, i & 1, 0);
        for surface in [win, pb] {
            for attr in [
                0x3057, 0x3056, 0x3028, 0x3086, 0x3093, 0x3099, 0x3090, 0x3091, 0x3092, 0x3058,
                0x3080, 0x3081, 0x3082, 0x3083, 0x3087, 0x309d, 0x3088, 0xdead,
            ] {
                value = 0x1234;
                t.record(h_eglQuerySurface(D, surface, attr, &mut value));
                t.0.push(value as u64);
            }
            t.record(h_eglQuerySurface(D, surface, 0, null_mut()));
        }
        t.record(h_eglQuerySurface(D, BAD, 0, null_mut()));

        let attrs = [
            0x3098,
            i % 7,
            0x30fb,
            i / 7 % 4,
            0x30fc,
            i / 28 % 4,
            0x30fd,
            i / 112 % 4,
            END,
        ];
        t.token(h_eglCreateContext(D, cfg, BAD, attrs.as_ptr()));
        let extra = h_eglCreateContext(D, cfg, NIL, attrs.as_ptr());
        t.token(extra);
        let first = h_eglCreateContext(D, cfg, NIL, null());
        t.token(first);
        let shared = h_eglCreateContext(D, NIL, first, null());
        t.token(shared);
        assert!(!first.is_null() && !shared.is_null());
        t.state();
        let swap = if i & 1 == 0 { es } else { gl };
        let other = h_eglCreateContext(D, swap, first, null());
        t.token(other);
        t.state();
        t.bind(win, win, NIL);
        t.bind(BAD, BAD, BAD);
        t.bind(win, NIL, first);
        t.bind(NIL, BAD, first);
        t.bind(NIL, NIL, first);
        t.bind(win, if i & 2 == 0 { pb } else { win }, first);
        fixture(w + 7, h + 12, 1, 1);
        t.bind(pb, pb, shared);
        fixture(w + 7, h + 12, 1, 0);
        select_slot(1);
        t.bind(NIL, NIL, first);
        t.bind(pb2, win, shared);
        t.bind(win, pb2, shared);
        t.bind(pb2, pb2, shared);
        t.record(h_eglDestroySurface(D, pb2));
        t.record(h_eglDestroySurface(D, pb2));
        t.state();
        select_slot(0);
        t.bind(win, win, shared);
        t.record(h_eglDestroySurface(D, win));
        t.record(h_eglQuerySurface(D, win, 0x3056, &mut value));
        t.bind(win, win, first);
        t.bind(pb, pb, first);
        t.record(h_eglDestroyContext(D, first));
        t.record(h_eglDestroyContext(D, first));
        t.token(h_eglCreateContext(D, NIL, first, null()));
        t.bind(pb, pb, first);
        t.record(h_eglDestroySurface(D, pb));
        t.state();
        if i & 1 == 0 {
            exit_slot()
        } else {
            t.record(h_eglReleaseThread())
        }
        t.state();
        select_slot(1);
        t.record(h_eglDestroyContext(D, shared));
        if i & 1 == 0 {
            t.record(h_eglReleaseThread())
        } else {
            exit_slot()
        }
        for c in [extra, other] {
            if !c.is_null() {
                t.record(h_eglDestroyContext(D, c))
            }
        }
        t.state();
        let mut values = [0; 128];
        assert_eq!(snapshot(values.as_mut_ptr(), values.len()), 8);
    }
}

#[unsafe(no_mangle)]
extern "C" fn exercise() {
    let mut t = Trace(Vec::new());
    let mut out = std::io::stdout().lock();
    for i in 0..1024 {
        t.0.clear();
        unsafe { round(&mut t, i) };
        let bytes = unsafe { std::slice::from_raw_parts(t.0.as_ptr().cast(), t.0.len() * 8) };
        out.write_all(bytes).unwrap();
    }
}
