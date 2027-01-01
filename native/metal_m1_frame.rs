// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Optional in-process draw comparisons and Metal capture scheduling.
//! The submit thread advances phases. The present thread only publishes
//! interval buckets, and render workers read immutable shader prefixes.
use core::{
    ffi::{CStr, c_char},
    sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering::SeqCst},
};
use std::{
    ffi::CString,
    sync::{Mutex, OnceLock},
};
type Text = *const c_char;

unsafe extern "C" {
    fn getenv(name: Text) -> *mut c_char;
    fn atoi(value: Text) -> i32;
    fn atol(value: Text) -> i64;
    fn atof(value: Text) -> f64;
    fn dm_log(fmt: Text, ...);
    fn feo_m1_var(name: Text) -> *mut i32;
    fn feo_m1_capture_begin(frame: u64, count: u64) -> i32;
    fn feo_m1_capture_end();
    fn mtl_gpu_ms(frame: u64) -> f64;
}

fn setting(name: &CStr) -> Option<CString> {
    let s = unsafe { getenv(name.as_ptr()) };
    (!s.is_null()).then(|| unsafe { CStr::from_ptr(s).to_owned() })
}

#[unsafe(no_mangle)]
extern "C" fn feo_m1_ts_mode() -> i32 {
    static MODE: OnceLock<i32> = OnceLock::new();
    *MODE.get_or_init(|| {
        let value = setting(c"DM_NVN_GPU_TS").unwrap_or_default();
        let (mode, text) = match value.to_bytes() {
            b"submission" => (0,c"one time for the whole submission"),
            b"segment_gaps" => (2,c"GPU start / end time of their segment, the GPU's idle time between command buffers included"),
            b"segment_submit_gaps" => (3,c"GPU start / end time of their segment, without the GPU's idle time between command buffers"),
            v => {
                if !v.is_empty() && v != b"segment" {
                    unsafe {
                        dm_log(c"[dm] [nvn-mtl] [RED] DM_NVN_GPU_TS=%s: not segment, segment_submit_gaps, segment_gaps or submission; segment stands".as_ptr(),value.as_ptr());
                    }
                }
                (1,c"GPU start / end time of their segment, without the GPU's idle time the host's translation caused (between command buffers and between submissions)")
            }
        };
        unsafe {
            dm_log(c"[dm] [nvn-mtl] counter timestamps: %s (DM_NVN_GPU_TS=segment / segment_submit_gaps / segment_gaps / submission)".as_ptr(),text.as_ptr());
        }
        mode
    })
}

#[unsafe(no_mangle)]
extern "C" fn feo_m1_fast_wake() -> i32 {
    static VALUE: OnceLock<i32> = OnceLock::new();
    *VALUE.get_or_init(|| {
        let on = setting(c"DM_NVN_FAST_WAKE").as_deref() != Some(c"0");
        unsafe {
            dm_log(c"[dm] [nvn-mtl] game SyncWaits wake on the GPU's signal of the fence%s (DM_NVN_FAST_WAKE)".as_ptr(),
                   if on { c"" } else { c": off, on the feedback handler" }.as_ptr());
        }
        on.into()
    })
}

struct Category {
    name: CString,
    keys: Vec<CString>,
}

struct Alternating {
    frames: u64,
    groups: Vec<Category>,
}

static CONFIG: OnceLock<Alternating> = OnceLock::new();
static CURRENT: AtomicI32 = AtomicI32::new(-1);
static MEASURING: AtomicBool = AtomicBool::new(false);
static BUCKETS: [AtomicI32; 4] = [const { AtomicI32::new(0) }; 4];
static MICROS: AtomicU64 = AtomicU64::new(0);

impl Alternating {
    fn parse(bytes: &[u8], length: i32) -> Self {
        let mut groups = Vec::new();
        for entry in bytes.split(|&x| x == b';').take(16) {
            let Some(eq) = entry.iter().position(|&x| x == b'=') else {
                break;
            };
            // Match the fixed name/key payloads of the original ABI.
            let name = CString::new(&entry[..eq.min(15)]).unwrap();
            let mut items = &entry[eq + 1..];
            let mut keys = Vec::new();
            while !items.is_empty() && keys.len() < 16 {
                let size = items.iter().position(|&x| x == b',').unwrap_or(items.len());
                keys.push(CString::new(&items[..size.min(47)]).unwrap());
                items = &items[(size + 1).min(items.len())..];
            }
            groups.push(Category { name, keys });
        }
        Self {
            frames: if length >= 60 { length as u64 } else { 180 },
            groups,
        }
    }

    fn load() -> Self {
        let n = setting(c"DM_NVN_UB_N").map_or(0, |s| unsafe { atoi(s.as_ptr()) });
        let cfg = Self::parse(
            setting(c"DM_NVN_UB").as_deref().unwrap_or(c"").to_bytes(),
            n,
        );
        if !cfg.groups.is_empty() {
            unsafe {
                dm_log(c"[dm] [nvn-mtl] DM_NVN_UB: %d categories, %d frames per phase (measured alternately in one process; phases that drop draws render wrong)".as_ptr(),cfg.groups.len() as i32,cfg.frames as i32);
            }
        }
        cfg
    }

    fn category(&self, phase: u64) -> i32 {
        if phase & 1 == 0 {
            -1
        } else {
            ((phase / 2) % self.groups.len() as u64) as i32
        }
    }

    fn report(&self, phase: u64) {
        let group = self.category(phase);
        let name = if group < 0 {
            c"base"
        } else {
            self.groups[group as usize].name.as_c_str()
        };
        let [a, b, c, d] = BUCKETS.each_ref().map(|n| n.load(SeqCst));
        let n = a.wrapping_add(b).wrapping_add(c);
        let mean = if n != 0 {
            MICROS.load(SeqCst) as f64 / 1000.0 / f64::from(n)
        } else {
            0.0
        };
        unsafe {
            dm_log(c"[dm] [nvn-mtl] UB present %llu %s frames %d mean %.3f ms 2 ticks %d 3 ticks %d 4+ ticks %d discarded %d".as_ptr(),phase,name.as_ptr(),n,mean,a,b,c,d);
        }
    }

    fn switch(&self, current: i32) {
        static SAVED: Mutex<Vec<(usize, i32)>> = Mutex::new(Vec::new());
        static BAD: AtomicI32 = AtomicI32::new(0);
        static OK: AtomicI32 = AtomicI32::new(0);
        let mut values = SAVED.lock().unwrap();
        for (addr, value) in values.drain(..) {
            unsafe { (addr as *mut i32).write(value) };
        }
        if current < 0 {
            return;
        }
        for item in &self.groups[current as usize].keys {
            let Some(pair) = item.as_bytes().strip_prefix(b"@set:") else {
                continue;
            };
            let Some(eq) = pair.iter().position(|&c| c == b'=') else {
                continue;
            };
            let key = CString::new(&pair[..eq]).unwrap();
            unsafe {
                let addr = feo_m1_var(key.as_ptr());
                if addr.is_null() {
                    if BAD.fetch_add(1, SeqCst) < 8 {
                        dm_log(c"[dm] [nvn-mtl] [RED] DM_NVN_UB: global variable not found: %s (on a device, register it in the ub_var table first)".as_ptr(),key.as_ptr());
                    }
                    continue;
                }
                let value = atoi(item.as_ptr().add(6 + eq));
                let old = addr.replace(value);
                values.push((addr as usize, old));
                if OK.fetch_add(1, SeqCst) < 8 {
                    dm_log(
                        c"[dm] [nvn-mtl] DM_NVN_UB: %s = %d (was %d)".as_ptr(),
                        key.as_ptr(),
                        value,
                        old,
                    );
                }
            }
        }
    }

    fn step(&self, frame: u64) {
        match frame % self.frames {
            45 => {
                for n in &BUCKETS {
                    n.store(0, SeqCst);
                }
                MICROS.store(0, SeqCst);
                MEASURING.store(true, SeqCst);
            }
            0 => {
                let phase = frame / self.frames;
                if frame != 0 && MEASURING.swap(false, SeqCst) {
                    self.report(phase - 1);
                }
                let current = self.category(phase);
                self.switch(current);
                CURRENT.store(current, SeqCst);
            }
            _ => (),
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_m1_alternate(frame: u64) -> i32 {
    let cfg = CONFIG.get_or_init(Alternating::load);
    if !cfg.groups.is_empty() {
        cfg.step(frame);
    }
    cfg.groups.len() as i32
}

#[unsafe(no_mangle)]
extern "C" fn mtl_ub_present(iv: f64) {
    if !MEASURING.load(SeqCst) || iv == 0.0 {
        return;
    }
    let bucket = if iv < 0.0 {
        3
    } else if iv <= 20.8 {
        0
    } else if iv <= 29.2 {
        1
    } else {
        2
    };
    BUCKETS[bucket].fetch_add(1, SeqCst);
    if bucket != 3 {
        MICROS.fetch_add((iv * 1000.0) as u64, SeqCst);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ub_skip(key: Text) -> i32 {
    let index = CURRENT.load(SeqCst);
    if index < 0 {
        return 0;
    }
    let bytes = unsafe { CStr::from_ptr(key) }.to_bytes();
    let group = &CONFIG.get().unwrap().groups[index as usize];
    group
        .keys
        .iter()
        .any(|k| match k.as_bytes() {
            [b'@', ..] => false,
            [b'*', ..] => true,
            prefix => bytes.starts_with(prefix),
        })
        .into()
}

// This state has one writer, the NVN queue worker. Never overlap captures
// when the control channel changes the setting during an active trace.
struct Capture {
    last: [u8; 31],
    start: i64,
    length: u64,
    active: bool,
    threshold: f64,
    after: i64,
    over: u32,
}

impl Capture {
    const NEW: Self = Self {
        last: [0; 31],
        start: -2,
        length: 1,
        active: false,
        threshold: 0.0,
        after: 0,
        over: 0,
    };
    fn arm(&mut self, value: &CStr) {
        let raw = value.to_bytes();
        let mut key = [0; 31];
        let n = raw.len().min(key.len());
        key[..n].copy_from_slice(&raw[..n]);
        if key == self.last && self.start != -2 {
            return;
        }
        self.last = key;
        self.threshold = 0.0;
        self.over = 0;
        self.length = 1;
        self.start = -1;
        unsafe {
            if let Some(body) = raw.strip_prefix(b"gpu:") {
                self.threshold = atof(value.as_ptr().add(4));
                self.after = body
                    .iter()
                    .position(|&b| b == b':')
                    .map_or(0, |i| atol(value.as_ptr().add(i + 5)));
                if self.threshold > 0.0 {
                    self.start = i64::MAX;
                    dm_log(c"[dm] [nvn-mtl] DM_GPU_CAPTURE: the first frame after frame %ld that follows 60 frames in a row with more than %.1f ms of GPU time is captured".as_ptr(),self.after,self.threshold);
                }
            } else {
                let start = atol(value.as_ptr());
                if start > 0 {
                    self.start = start;
                }
                if let Some(i) = raw.iter().position(|&b| b == b':') {
                    self.length = atol(value.as_ptr().add(i + 1)).max(1) as u64;
                }
            }
        }
    }
    fn step(&mut self, frame: u64) {
        if self.active {
            if frame >= (self.start as u64).wrapping_add(self.length) {
                unsafe {
                    feo_m1_capture_end();
                    dm_log(c"[dm] [nvn-mtl] DM_GPU_CAPTURE: capture stopped at frame %llu (the trace is written in the background)".as_ptr(),frame);
                }
                self.active = false;
                self.start = -1;
                self.threshold = 0.0;
            }
            return;
        }
        if let Some(raw) = setting(c"DM_GPU_CAPTURE") {
            self.arm(&raw);
        } else if self.start == -2 {
            self.start = -1;
        }
        if self.start < 0 {
            return;
        }
        if self.threshold > 0.0 && frame > 8 && frame as i64 >= self.after {
            let ms = unsafe { mtl_gpu_ms(frame - 8) };
            if ms >= self.threshold {
                self.over += 1;
            } else if ms >= 0.0 {
                self.over = 0;
            }
            if self.over >= 60 {
                self.start = frame as i64;
            }
        }
        if frame == self.start as u64 {
            // A rejected request is consumed once, never retried every frame.
            self.active = unsafe { feo_m1_capture_begin(frame, self.length) } != 0;
            if !self.active {
                self.start = -1;
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m1_capture_frame(frame: u64) {
    static mut CAPTURE: Capture = Capture::NEW;
    unsafe {
        let state = &raw mut CAPTURE;
        (*state).step(frame);
    }
}
