// Test inputs only. Both the pinned Objective-C and staged adapter consume
// the same records, comparing all active masks, indices and segment bytes.
#[path = "../metal_hazards.rs"]
mod hazards;
#[path = "../metal_late_buffers.rs"]
mod implementation;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Binding {
    kind: u8,
    write: u8,
    types: u16,
    reg: u16,
    aid: u16,
    offset: u16,
    count: u16,
    sampler_offset: u16,
    sampler: u8,
    fetch_1d: u8,
    atomic: u8,
    pad: u8,
    fixed: u16,
    border: u8,
    raw: u8,
    bias: u16,
    length: u8,
    rest: [u8; 3],
}

unsafe extern "C" {
    fn build_handles(dynamic: i32, pool: i32, index: u32, handle: u64) -> *const u8;
    fn run_case(
        seed: u32,
        mode: u32,
        bindings: *const Binding,
        count: i32,
        buffers: *const [u64; 3],
        handles: *const u64,
    );
}

fn bench(side: &str) {
    use std::{hint::black_box, time::Instant};
    for dynamic in [0, 1] {
        for pool in [0, 1] {
            let mut ns = [0; 200];
            for (trial, elapsed) in ns.iter_mut().enumerate() {
                let start = Instant::now();
                for i in 0..2000 {
                    let handle = (i + trial as u32).wrapping_mul(34521);
                    let result = unsafe { build_handles(dynamic, pool, i & 255, handle.into()) };
                    black_box(result);
                }
                *elapsed = start.elapsed().as_nanos();
            }
            ns.sort_unstable();
            let median = ns[100] as f64 / 2000.0;
            println!("{side} driver c2 dynamic={dynamic} pool={pool} median {median:.1} ns/table");
        }
    }
}

fn main() {
    if let Some(side) = std::env::args().nth(1) {
        return bench(&side);
    }
    let mut state = 0x3e16_db18_6542_ffa3u64;
    let mut next = || {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        state ^ (state >> 29)
    };
    let sizes = [0, 1, 16, 252, 255, 256, 257, 65535, 65536, 65537, u64::MAX];
    let counts = [0, 1, 2, 3, 4, 5, 8, 9, 15, 16, 17, 23, 24, 25, 32, 255];
    for seed in 0..4096u32 {
        let count = counts[(seed % 16) as usize];
        let mut flags = next() as u32;
        if seed & 1 == 0 {
            flags &= !0x3c1f;
        }
        let mut bindings = [Binding::default(); 255];
        for (i, b) in bindings[..count].iter_mut().enumerate() {
            let pick = next() as usize;
            let kinds: &[u8] = match (seed / 16) % 16 {
                0 => &[1],
                1 => &[1, 9, 28, 32, 35, 21],
                2 => &[13, 14, 16, 30, 31],
                3 => &[2, 3, 11, 15, 6],
                4 => &[22, 23],
                5 => &[27, 33, 35],
                6 => &[16, 33],
                7 => &[6],
                8 => &[3],
                9 => &[27],
                10 => &[33],
                11 => &[16],
                12 => &[2, 11, 15],
                _ => &[],
            };
            b.kind = if kinds.is_empty() {
                (pick % 49) as u8
            } else {
                kinds[pick % kinds.len()]
            };
            b.write = u8::from(seed % 3 == 0 || pick & 3 == 0);
            b.reg = match seed % 7 {
                0 => [0, 1, 15, 16, 127, 128, 255, 256, 65535][pick % 9],
                1 => 2,
                _ => (i % 16) as u16,
            };
            b.aid = if seed % 3 == 0 && pick & 1 == 0 {
                255
            } else {
                i as u16
            };
            b.fixed = [0, 1, 63, 64, 65, 127, 128, 129, 65535][pick % 9];
            b.sampler_offset = (next() % 3) as u16;
            b.sampler = [0, 2, 15, 16, 255][pick % 5];
            b.raw = (next() & 1) as u8;
            b.border = (next() % 3 == 0) as u8;
            b.fetch_1d = (next() % 17 == 0) as u8;
            b.atomic = (next() % 3) as u8;
            b.length = u8::from(next() % 9 == 0);
        }
        let buffers: [[u64; 3]; 16] = std::array::from_fn(|i| {
            let address = if next() % 6 == 0 { 0 } else { next() };
            [0, address, sizes[(seed as usize + i) % sizes.len()]]
        });
        let handles: [u64; 448] = std::array::from_fn(|_| match next() % 7 {
            0 => 0,
            1 => 1 << 32,
            2 => next() & 0xfffff,
            3 => next() & 0xfff00000,
            _ => next(),
        });
        unsafe {
            run_case(
                seed,
                flags,
                bindings.as_ptr(),
                count as i32,
                buffers.as_ptr(),
                handles.as_ptr(),
            )
        }
    }
}
