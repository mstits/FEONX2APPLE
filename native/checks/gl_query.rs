// SPDX-License-Identifier: MIT
//! Replay deferred deletion, concurrent occlusion targets, GPU completion
//! and API string selection against the pinned and installed handlers.
#[cfg(adapted)]
#[path = "../gl_query.rs"]
mod gl_query;

use std::{
    ffi::{CStr, c_char},
    io::Write,
};

unsafe extern "C" {
    fn visibility(samples: u64);
    fn configure(version: i32, clear: i32, complete: i32);
    fn snapshot(out: *mut u64, cap: usize) -> usize;
    fn h_glGenQueries(n: i32, ids: *mut u32);
    fn h_glDeleteQueries(n: i32, ids: *const u32);
    fn h_glBeginQuery(target: u32, id: u32);
    fn h_glEndQuery(target: u32);
    fn h_glQueryCounter(id: u32, target: u32);
    fn h_glGetQueryObjectuiv(id: u32, param: u32, out: *mut u32);
    fn h_glGetQueryObjecti64v(id: u32, param: u32, out: *mut i64);
    fn h_glGetString(name: u32) -> *const c_char;
    fn h_glGetStringi(name: u32, index: u32) -> *const c_char;
}
const SAMPLE: u32 = 0x8914;
const ANY: u32 = 0x8c2f;
const CONSERVATIVE: u32 = 0x8d6a;
const STAMP: u32 = 0x8e28;
const RESULT: u32 = 0x8866;
const POLL: u32 = 0x8867;

struct Trace(Vec<u8>);
impl Trace {
    fn state(&mut self) {
        let mut data = [0u64; 128];
        let n = unsafe { snapshot(data.as_mut_ptr(), data.len()) };
        self.0
            .extend_from_slice(unsafe { std::slice::from_raw_parts(data.as_ptr().cast(), n * 8) });
    }
    fn string(&mut self, p: *const c_char) {
        if p.is_null() {
            self.0.push(0xff)
        } else {
            self.0
                .extend_from_slice(unsafe { CStr::from_ptr(p) }.to_bytes_with_nul())
        }
    }
    fn result(&mut self, id: u32, which: u32) {
        let mut a = 0xdeadcafe;
        let mut b = -998;
        unsafe {
            h_glGetQueryObjectuiv(id, which, &mut a);
            h_glGetQueryObjecti64v(id, which, &mut b);
        }
        self.0.extend_from_slice(&a.to_ne_bytes());
        self.0.extend_from_slice(&b.to_ne_bytes());
        self.state();
    }
}

#[unsafe(no_mangle)]
extern "C" fn exercise(index: u32) {
    let mut trace = Trace(Vec::new());
    let i = u64::from(index);
    let mut names = [0u32; 6];
    unsafe {
        configure((i % 7) as i32, (i & 1) as i32, ((i >> 1) & 1) as i32);
        for name in [0x1f00, 0x1f01, 0x1f02, 0x1f03, 0x8b8c, 0, 0x1f00 + index] {
            trace.string(h_glGetString(name));
            trace.string(h_glGetStringi(name, index % 28));
        }
        for n in 0..30 {
            trace.string(h_glGetStringi(0x1f03, n))
        }
        trace.state();
        h_glGenQueries(-1, names.as_mut_ptr());
        trace.state();
        h_glGenQueries(6, names.as_mut_ptr());
        trace.0.extend(names.into_iter().flat_map(u32::to_ne_bytes));
        let [a, b, c, time, discard, fresh] = names;
        trace.result(0, POLL);
        trace.result(fresh, RESULT);
        h_glBeginQuery(0xdead, 0);
        h_glEndQuery(0xdead);
        trace.state();
        h_glBeginQuery(SAMPLE, a);
        h_glBeginQuery(SAMPLE, b);
        trace.state();
        h_glBeginQuery(ANY, a);
        trace.state();
        h_glBeginQuery(ANY, b);
        h_glBeginQuery(CONSERVATIVE, c);
        trace.result(a, RESULT);
        h_glQueryCounter(a, STAMP);
        trace.state();
        let samples = match i % 6 {
            0 => 0,
            1 => u64::MAX,
            2 => u32::MAX as u64,
            3 => i64::MAX as u64 + 20,
            _ => i * 3,
        };
        visibility(samples);
        if i % 2 == 0 {
            h_glDeleteQueries(1, &b);
            h_glGenQueries(1, &mut names[1]);
            assert_eq!(names[1], b);
        }
        visibility(i % 7);
        h_glEndQuery(ANY);
        h_glEndQuery(ANY);
        trace.state();
        for _ in 0..i % 5 {
            visibility(i * 13)
        }
        h_glEndQuery(SAMPLE);
        if i % 4 == 0 {
            trace.result(a, POLL)
        }
        trace.result(a, RESULT);
        trace.result(a, RESULT);
        trace.result(b, RESULT);
        h_glEndQuery(CONSERVATIVE);
        h_glBeginQuery(ANY, c);
        visibility(i % 2);
        h_glEndQuery(ANY);
        trace.result(c, 0xdead);
        trace.result(c, POLL);
        trace.result(c, RESULT);
        h_glBeginQuery(SAMPLE, c);
        trace.state();
        h_glQueryCounter(discard, 0);
        trace.state();
        h_glQueryCounter(time, STAMP);
        if i % 3 == 0 {
            h_glQueryCounter(time, STAMP)
        }
        h_glBeginQuery(SAMPLE, time);
        trace.state();
        trace.result(time, POLL);
        configure(0, 0, (i % 2) as i32);
        trace.result(time, POLL);
        trace.result(time, RESULT);
        trace.result(time, RESULT);
        h_glDeleteQueries(-1, names.as_ptr());
        trace.state();
        h_glDeleteQueries(6, names.as_ptr());
        h_glDeleteQueries(6, names.as_ptr());
        trace.state();
    }
    std::io::stdout().lock().write_all(&trace.0).unwrap();
}
