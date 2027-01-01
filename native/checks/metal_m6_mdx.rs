// SPDX-License-Identifier: MIT
//! Compare nested, compact, full, sparse, mesh and multi-draw command lists
//! including conflicting updates, barriers and stale mappings across flushes.
#[cfg(port)]
#[path = "../metal_commands.rs"]
mod metal_commands;
#[cfg(port)]
#[path = "../metal_library.rs"]
mod metal_library;
#[cfg(port)]
#[path = "../metal_mdx.rs"]
mod metal_mdx;

unsafe extern "C" {
    fn exercise(seed: u32, round: u32, stream: *const u64, rest: *const u64, base: u64);
}
fn push(v: &mut Vec<u64>, op: u32, payload: &[u64]) {
    v.push(op as u64 | (8 + size_of_val(payload) as u64) << 32);
    v.extend_from_slice(payload);
}

fn main() {
    let mut seed = 0x3f6d_a493u32;
    for r in 0..384 {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let base = 0x1c0000 + u64::from(seed & 65535);
        let mut tail = Vec::new();
        push(
            &mut tail,
            26,
            &[4 | (2 << 32), 0, 0, base + 257, base + 19, base + 66, 3],
        );
        push(&mut tail, 0, &[]);
        let mut commands = Vec::new();
        let repeats = if r % 47 == 0 { 138 } else { 4 + seed % 8 };
        for j in 0..repeats {
            let addr = base + 212 * u64::from(j);
            let count = addr + 44;
            let index = u64::from(j % 7);
            let ty = u64::from((j + r) % 3);
            push(&mut commands, 14, &[u64::from(j ^ seed) & 255, 0x81]);
            push(&mut commands, 25, &[4, 0, 0]);
            push(&mut commands, 25, &[4, 0, 0, addr + 3, count, index]);
            push(
                &mut commands,
                26,
                &[4 | (ty << 32), 0, 0, addr + 503, addr + 11, count, index],
            );
            push(
                &mut commands,
                26,
                &[3 | (2 << 32), 0, 0, addr | 256, addr + 32, 0, 0],
            );
            push(&mut commands, 25, &[64, 0, 0, addr + 21, 0, 0]);
            for _ in 0..2 {
                push(&mut commands, 25, &[65, 0, 0, addr + 26, 0, 0]);
            }
            let stride = if j % 2 == 0 { (-24i64) as u64 } else { 20 };
            push(
                &mut commands,
                55,
                &[
                    addr + 64,
                    count,
                    addr + 98,
                    stride,
                    u64::from(4 + j % 12) | 4 << 32,
                    ty,
                ],
            );
            push(
                &mut commands,
                55,
                &[addr + 77, count, 0, stride, 11 | 5 << 32, u32::MAX as u64],
            );
            if j == 2 && repeats < 100 {
                match r % 15 {
                    0 => push(&mut commands, 7, &[addr + 3, 2]),
                    1 => push(&mut commands, 7, &[addr + 215, 8]),
                    2 => push(&mut commands, 7, &[addr]),
                    3 => {
                        for k in 0..66 {
                            push(&mut commands, 7, &[base + 0x20000 + 32 * k, 4]);
                        }
                    }
                    4 => push(&mut commands, 3, &[tail.as_ptr() as u64]),
                    5..=12 => push(
                        &mut commands,
                        [27, 44, 45, 34, 60, 61, 63, 39][(r % 15 - 5) as usize],
                        &[0, 0],
                    ),
                    _ => {
                        for _ in 0..2 {
                            push(&mut commands, 7, &[addr + 215, 16]);
                        }
                    }
                }
            }
        }
        push(&mut commands, 0, &[]);
        let rest = [tail.as_ptr() as u64];
        unsafe { exercise(seed, r, commands.as_ptr(), rest.as_ptr(), base) };
    }
}
