// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Compare detached display and MetalFX inputs. This fixture never opens a
//! window, creates a GPU device or reads any real shader data.
#[cfg(adapted)]
#[path = "../metal_late_hdr.rs"]
mod hdr;

use std::{
    ffi::{CStr, c_char},
    sync::atomic::{AtomicI32, AtomicU32, Ordering::Relaxed},
};

unsafe extern "C" {
    fn trace(n: u64);
    fn reset_modes(features: i32);
    fn display(now: u64, potential: f32, live: f32, answer: i32, peak: f64, src: usize, dst: usize);
    fn picture(w: u32, h: u32, crop: *const i32, size: *const u32, flags: u32);
    fn upscale(
        code: *const u8,
        len: usize,
        kinds: *const u8,
        n: i32,
        rect: *const u32,
        w: usize,
        h: usize,
    );
    fn mtl_hdr_requested() -> i32;
    fn mtl_hdr_set_requested(mode: i32);
    fn mtl_hdr_mode_shown(requested: i32, native: i32) -> i32;
    fn mtl_hdr_mode_allowed(mode: i32, native: i32, edr: i32) -> i32;
    fn mtl_hdr_mode_next(shown: i32, native: i32, edr: i32) -> i32;
}

static NATIVE: AtomicI32 = AtomicI32::new(0);
static IMPORTS: AtomicU32 = AtomicU32::new(0);
static POLLS: AtomicU32 = AtomicU32::new(0);
static LAYERS: AtomicU32 = AtomicU32::new(0);
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_game_imports(name: *const c_char) -> i32 {
    assert_eq!(
        unsafe { CStr::from_ptr(name) },
        c"_ZN2nn2vi21QueryDisplayHdrStatus"
    );
    IMPORTS.fetch_add(1, Relaxed);
    NATIVE.load(Relaxed)
}
#[unsafe(no_mangle)]
extern "C" fn front_edr_poll() {
    POLLS.fetch_add(1, Relaxed);
}
#[unsafe(no_mangle)]
extern "C" fn front_layer_hdr(mode: i32) {
    LAYERS.fetch_add(1, Relaxed);
    unsafe {
        trace(mode as u64);
    }
}

fn instruction(bytes: &mut Vec<u8>, lo: u64, hi: u64) {
    bytes.extend(lo.to_le_bytes());
    bytes.extend(hi.to_le_bytes());
}

fn shader(round: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    let count = [7, 8, 9, 16][(round / 16) % 4];
    // Exercise register/lane checks, matrix operations and arbitrary tails.
    for _ in 0..count {
        let (lo, hi) = match round % 16 {
            0 => (0x220 | 0x0303 << 24, 1 << 9),
            1 => (0x232 | 0x4242 << 24 | 1 << 60, 3 << 9),
            2 => (0x232 | 0x4242 << 24 | 1 << 60, 1 << 9),
            3 => (0x220 | 0xffff << 24, 1 << 9),
            4 => (0x23c, 0),
            5 => (0x220 | 0x8787 << 24 | 1 << 62, 0),
            6 => (0x220 | 0x4344 << 24, 1 << 9),
            _ => (0x23c, 0),
        };
        instruction(&mut bytes, lo, hi);
    }
    if round % 16 == 5 || round % 16 == 6 {
        instruction(&mut bytes, 0x108, (((round / 64) % 10) as u64) << 10);
    }
    bytes.extend([0; 4].iter().take((round / 64) % 4));
    for _ in 0..count {
        let (full, half): (&[f32], &[u16]) = match round % 16 {
            7 => (&[0.0031308, 1.0 / 2.4, 0.04045, 2.4], &[]),
            8 => (&[], &[0x292d, 0x40cc, 0x2cf5]),
            9 => (&[0.0031308], &[0x292d]),
            10 => (&[0.0031308, 1.0 / 2.4], &[0x292d, 0x40cc, 0x2cf5]),
            11 => (&[0.04045, 2.4], &[0x36ab]),
            12 => (&[12.92], &[0x4a76]),
            13 => (&[1.0 / 12.92], &[]),
            14 => (&[], &[0x36aa, 0x292d, 0x40cc, 0x2cf5]),
            15 => (&[0.0031308, 1.0 / 2.4, 0.04045, 2.4], &[0x36ab]),
            _ => (&[], &[]),
        };
        for v in full {
            bytes.extend(v.to_le_bytes());
        }
        for v in half {
            bytes.extend(v.to_le_bytes());
        }
    }
    bytes.extend((0..round % 23).map(|i| (i * round) as u8));
    bytes
}

fn variable(name: &str, choices: &[&str], index: usize) {
    // The synthetic process is single-threaded.
    unsafe {
        if index.is_multiple_of(choices.len()) {
            std::env::remove_var(name);
        } else {
            std::env::set_var(name, choices[index % choices.len()]);
        }
    }
}

fn main() {
    let mut seed = 0xa98b5u32;
    let mut random = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    let formats = [0usize, 70, 71, 80, 81, 90, 94, 115, 125];
    let mut now = 0u64;
    for i in 0..2048 {
        variable(
            "DM_HDR",
            &["", "", "0", "1", "2", "3", "-1", "02", "2x", "on"],
            i,
        );
        variable(
            "DM_UPSCALER",
            &["", "", "metalfx", "game", "ab", "ab:3", "1", "other"],
            i / 3,
        );
        variable(
            "DM_PRESENT_UPSCALE",
            &["", "", "metalfx", "off", "0", "1", "yes"],
            i / 5,
        );
        let native = (i & 1) as i32;
        let edr = ((i >> 1) & 1) as i32;
        NATIVE.store(native, Relaxed);
        let mode = (i % 7) as i32 - 2;
        now = now.wrapping_add([1, 125_000_000, 500_000_000, 999_999_999, 1_000_000_000][i % 5]);
        let potential = [0.0, 1.0, 1.001, 4.0, 16.0][(i / 11) % 5];
        let live = [0.5, 1.0, 1.05, 1.051, 2.0, 4.0, 15.0, 60.0][(i / 3) % 8];
        let peak = [0.0, 0.0, -1.0, 0.5, 4.0, 710.0 / 203.0, 49.0, 60.0][i % 8];
        let src = formats[i % formats.len()];
        let dst = formats[(i / 9) % formats.len()];
        unsafe {
            reset_modes((random() % 96) as i32);
            trace(mtl_hdr_mode_shown(mode, native) as u64);
            trace(mtl_hdr_mode_allowed(mode, native, edr) as u64);
            trace(mtl_hdr_mode_next(mode, native, edr) as u64);
            if i % 3 != 0 {
                mtl_hdr_set_requested(mode);
            }
            trace(mtl_hdr_requested() as u64);
            display(now, potential, live, (i % 3) as i32 - 1, peak, src, dst);
        }

        let w = 100 + random() % 8192;
        let h = 100 + random() % 4320;
        let sizes = match i % 9 {
            0 => [0, 0, w, h],
            1 => [1600, 900, 1710, 1112],
            2 => [1280, 720, 3456, 2234],
            3 => [1952, 900, 2868, 1320],
            4 => [w, h, w, h],
            5 => [w, h, w + 1, h],
            _ => [random() % 2048 + 1, random() % 2048 + 1, w, h],
        };
        let crop = match i % 8 {
            0 => [0, 0, 0, 0],
            1 => [-1, 1, 2, 3],
            2 => [1, 1, w as i32, h as i32],
            3 => [i32::MAX, 0, i32::MAX, 1],
            4 => [0, 1, 0, 1],
            _ => [2, 4, (w - 4) as i32, (h - 8) as i32],
        };
        let code = shader(i);
        let mut kinds = [0u8; 32];
        for k in &mut kinds {
            *k = (random() % 16) as u8;
        }
        if i % 3 == 0 {
            kinds.fill(0);
            kinds[0] = 3;
            kinds[1] = 4;
        }
        let rect = match i % 4 {
            0 => [0, 0, w - 1, h - 1],
            1 => [1, 2, w - 1, h - 1],
            2 => [0, 0, u32::MAX, 0],
            _ => [random() % 40, random() % 40, random() % 50, random() % 50],
        };
        unsafe {
            picture(
                w,
                h,
                if i % 13 == 0 {
                    std::ptr::null()
                } else {
                    crop.as_ptr()
                },
                sizes.as_ptr(),
                random() % 8,
            );
            upscale(
                code.as_ptr(),
                code.len(),
                kinds.as_ptr(),
                (random() % 33) as i32,
                rect.as_ptr(),
                w as usize,
                h as usize,
            );
        }
    }
    // Native HDR reported on a sustained 8-bit stream, then disabled.
    unsafe {
        mtl_hdr_set_requested(2);
        for _ in 0..610 {
            now += 20_000_000;
            display(now, 4.0, 3.0, 1, 0.0, 70, 115);
        }
        mtl_hdr_set_requested(0);
        for _ in 0..3 {
            display(now, 1.0, 1.0, 0, 0.0, 81, 80);
        }
        trace(IMPORTS.load(Relaxed) as u64);
        trace(POLLS.load(Relaxed) as u64);
        trace(LAYERS.load(Relaxed) as u64);
    }
    assert_eq!(IMPORTS.load(Relaxed), 2048);
    assert!(POLLS.load(Relaxed) > 10 && LAYERS.load(Relaxed) > 1);
}
