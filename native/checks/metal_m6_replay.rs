// Synthetic commands use the exact recorded byte widths. Both executables
// see the same sequence of state mutations, attachment writes, and aliases.
#[path = "../metal_commands.rs"]
mod commands;
#[allow(dead_code)]
#[path = "../layout.rs"]
mod layout;
#[cfg(metal_driver)]
#[allow(dead_code)]
#[path = "../metal_library.rs"]
mod metal_library;
#[path = "../metal_state.rs"]
mod metal_state;
#[cfg(metal_driver)]
#[path = "../metal_m6_replay.rs"]
mod replay;

unsafe extern "C" {
    fn fixture_lookup(seed: u32);
    fn fixture_join();
    fn fixture_prediction(seed: u32, ops: *const u8);
    fn fixture_state(op: u32, payload: *mut u64);
    fn fixture_store(seed: u32, flags: *const u8);
    fn fixture_scan(seed: u32, kind: u32, n: u32, data: *const u64);
}

fn main() {
    let mut x = 7919u32;
    let mut next = || {
        x = x.wrapping_mul(1664525).wrapping_add(1013904223);
        x
    };
    for _ in 0..512 {
        for op in 0..=65 {
            let mut payload = [0u64; 64];
            for word in &mut payload {
                *word = (u64::from(next()) << 32) | u64::from(next());
            }
            let pair = |a: u32, b: u32| u64::from(a) | (u64::from(b) << 32);
            match op {
                11 | 46 => payload[0] = pair(next() % 8, 1 + next() % 9),
                18 => payload[0] = pair(next() % 8, 1 + next() % 8),
                21 | 22 | 35 => {
                    payload[0] = pair(next() % 9, next() % 35);
                    payload[1] = pair(next() % 33, 0);
                }
                23 => payload[2] = u64::from(next() % 3),
                43 | 44 => payload[0] = u64::from(next() % 6),
                49 => payload[0] = u64::from(next() % 7) | (u64::from(next() % 16) << 16),
                50 => payload[0] = pair(next() % 18, next()),
                53 => payload[0] = pair((next() % 2) | ((next() % 1512) << 16), next() % 505),
                _ => {}
            }
            unsafe {
                fixture_state(op, payload.as_mut_ptr());
            }
        }
    }
    for _ in 0..4096 {
        let flags: [u8; 10] = core::array::from_fn(|_| (next() >> 16) as u8);
        unsafe {
            fixture_store(next(), flags.as_ptr());
        }
    }
    let kinds = [
        3, 4, 5, 6, 13, 16, 17, 19, 22, 24, 28, 30, 31, 33, 43, 45, 1, 13, 13, 19,
    ];
    let counts = [0, 0, 0, 0, 1, 2, 3, 63, 64, 65, 160, 512, 513];
    for i in 0..4096 {
        let kind = kinds[i % kinds.len()];
        let n = counts[i / kinds.len() % counts.len()];
        let words: [u64; 512] = core::array::from_fn(|_| u64::from(next() % 256));
        unsafe {
            fixture_scan(next(), kind, n, words.as_ptr());
        }
    }
    for _ in 0..512 {
        let ops: [u8; 32] = core::array::from_fn(|_| (next() >> 16) as u8);
        unsafe {
            fixture_prediction(next(), ops.as_ptr());
        }
    }
    for _ in 0..512 {
        unsafe {
            fixture_lookup(next());
        }
    }
    unsafe {
        fixture_join();
    }
}
