// SPDX-License-Identifier: MIT
// Inputs for CPU-only renderer comparisons.
#[path = "../border.rs"]
mod border;
#[path = "../gmem.rs"]
mod gmem;
#[path = "../metal_learning.rs"]
mod learning;
#[path = "../metal_late_buffers.rs"]
mod buffers;
#[path = "../metal_m5_buffers.rs"]
mod replay;

unsafe extern "C" {
    fn run_buffers(iteration: u32, mode: u32, handles: *const u64) -> u64;
}

fn main() {
    let mut state = 0x6fc9_4115_8123_0001u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for iteration in 0..1024 {
        let mode = next() as u32;
        let words: [u64; 512] = core::array::from_fn(|i| {
            let word = next();
            if i > iteration as usize % 513 || word & 15 == 0 {
                0
            } else if i % 7 == 0 {
                word
            } else {
                (word & 255) | ((word >> 12 & 63) << 20)
            }
        });
        println!("{iteration} {:x}", unsafe { run_buffers(iteration, mode, words.as_ptr()) });
    }
}
