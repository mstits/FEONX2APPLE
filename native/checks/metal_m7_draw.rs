//! CPU replay comparison against the pinned NVN implementation.
#[path = "../metal_m7_draw.rs"]
mod draw;
#[path = "../metal_mdx.rs"]
mod mdx;
#[path = "../primitive.rs"]
mod primitive;

use std::{ffi::c_void, ptr};

type Runner = unsafe extern "C" fn(
    u64,
    i32,
    *const [u64; 6],
    *const [u64; 7],
    *const [u64; 6],
    *const [u8; 28],
    i32,
    *mut c_void,
) -> u64;

unsafe extern "C" {
    fn draw_data() -> *mut c_void;
    fn draw_before(
        seed: u64,
        area: i32,
        arr: *const [u64; 6],
        idx: *const [u64; 7],
        multi: *const [u64; 6],
        bindings: *const [u8; 28],
        n: i32,
        data: *mut c_void,
    ) -> u64;
    fn draw_after(
        seed: u64,
        area: i32,
        arr: *const [u64; 6],
        idx: *const [u64; 7],
        multi: *const [u64; 6],
        bindings: *const [u8; 28],
        n: i32,
        data: *mut c_void,
    ) -> u64;
}

fn pair(lo: i32, hi: i32) -> u64 {
    lo as u32 as u64 | ((hi as u64) << 32)
}

fn main() {
    let mut random = 0x7674_6223_f512_38fb_u64;
    let mut next = || {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        random
    };
    let data = unsafe { draw_data() };
    let mut bindings = [[0u8; 28]; 64];
    for k in 0..4096 {
        let seed = next();
        let prim = [0, 1, 3, 4, 5, 6, 7, 8, 11, 13][k % 10];
        let ty = (next() % 4) as i32 - 1;
        let n = (next() % 65) as i32;
        let instances = (next() % 6) as i32;
        let base = (next() % 3) as i32;
        let ind = if seed & 2 != 0 { 128 } else { 0 };
        let ctr = if seed & 4 != 0 { 789 } else { 0 };
        let arr = [
            pair(prim, -2),
            pair(n, instances),
            pair(base, 0),
            ind,
            ctr,
            3,
        ];
        let idx = [
            pair(prim, ty),
            pair(n, -2),
            pair(base, instances),
            17,
            ind,
            ctr,
            3,
        ];
        let max = match k % 31 {
            1 => i32::MAX,
            2 => -4,
            _ => n,
        };
        let stride = [0, 4, -16, 20, 24, i64::MIN, i64::MAX][k % 7];
        let multi = [
            ind,
            if k % 17 == 0 { u64::MAX } else { ctr },
            971,
            stride as u64,
            pair(max, prim),
            pair(ty, 0),
        ];
        for b in &mut bindings {
            b[0] = (next() % 48) as u8;
            b[1] = (next() & 1) as u8;
            b[4..6].copy_from_slice(&((next() % 288) as u16).to_le_bytes());
        }
        let mut dw = ptr::null();
        let mut di = ptr::null();
        if ty < 0 {
            dw = &arr;
        } else {
            di = &idx;
        }
        for area in 0..4 {
            let run =
                |f: Runner| unsafe { f(seed, area, dw, di, &multi, bindings.as_ptr(), n, data) };
            assert_eq!(
                run(draw_before),
                run(draw_after),
                "draw area {area}, round {k}, seed {seed:#x}"
            );
        }
    }
    println!(
        "Metal draw replay matched the pin in 4096 rounds each for shader access and colour masks, draw encoding, multi-draw and dynamic state"
    );
}
