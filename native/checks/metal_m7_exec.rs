// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
use super::*;

unsafe extern "C" {
    fn pin_copy(copies: *const CopyRecord, n: i32, addr: u64, size: u64, write: i32) -> i32;
    fn pin_binding(op: u32) -> i32;
    fn pin_barrier(bits: u32, open: i32, writes: i32, stages: i32, flags: i32) -> i32;
}

#[test]
fn barriers_preserve_vertex_ordering() {
    // All-zero pass state has null attachment pointers and no active flags.
    let mut pass: Pass = unsafe { core::mem::zeroed() };
    for flags in 0..64 {
        pass.late = flags & 1;
        pass.slice = flags & 2;
        pass.face = flags & 4;
        pass.draws = (flags >> 3) & 3;
        for bits in 0..256 {
            for state in 0..16 {
                let open = state & 1;
                let writes = state & 2;
                let stages = state >> 2;
                let action = pass.barrier(bits, open != 0, writes != 0, stages, || flags & 32 != 0);
                let value = match action {
                    Barrier::Vertex => 5,
                    Barrier::Split => 4,
                    Barrier::Order(mask) => mask as i32,
                };
                let expected = unsafe { pin_barrier(bits, open, writes, stages, flags) };
                assert_eq!(value, expected, "flags={flags} bits={bits} state={state}");
            }
        }
    }
}

fn record(src: u64, dst: u64, size: u64) -> CopyRecord {
    CopyRecord {
        src,
        dst,
        size,
        metal: MaybeUninit::uninit(),
    }
}

#[test]
fn newest_overwrite_and_write_after_read() {
    let mut seed = 7u64;
    let mut next = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        seed >> 32
    };
    let mut queue = [record(0, 0, 0); 32];
    for round in 0..8192 {
        let base = if round % 2 == 0 { 0 } else { u64::MAX - 4095 };
        let count = round % 33;
        for (slot, copy) in queue.iter_mut().take(count).enumerate() {
            *copy = record(
                base + next() % 4096,
                base + next() % 4096,
                (next() % 256) * 32 + slot as u64,
            );
        }
        let range = Range {
            address: base + next() % 4096,
            size: next() % 128,
        };
        for write in [false, true] {
            let index = unsafe {
                pin_copy(
                    queue.as_ptr(),
                    count as i32,
                    range.address,
                    range.size,
                    write as i32,
                )
            };
            let found = hit(&queue[..count], range, write);
            assert_eq!(
                found.map(|c| (c.src, c.dst, c.size)),
                queue.get(index as usize).map(|c| (c.src, c.dst, c.size))
            );
        }
    }
}

#[test]
fn copy_retirement_across_command_boundaries() {
    let copies = [record(100, 200, 64), record(128, 232, 8)];
    for op in 0..512 {
        let flags = unsafe { pin_binding(op) };
        assert_eq!(binding(op), flags & 1 != 0);
        assert_eq!(keeps_targets(op), flags & 2 != 0);
    }
    for i in 0..1024u64 {
        for op in [BARRIER, UPDATE, COPY, INDEXED, DRAW] {
            let packet = [op as u64 | (24 << 32), i, 4];
            let cmd = unsafe { Command::at(packet.as_ptr().cast()) };
            let keep = match op {
                COPY | INDEXED => true,
                BARRIER => i == 0 || i == 32,
                UPDATE => unsafe { pin_copy(copies.as_ptr(), 2, i, 4, 1) < 0 },
                _ => false,
            };
            assert_eq!(unsafe { cmd.keeps_copies(&copies) }, keep);
        }
    }
    let partial = Range {
        address: 232,
        size: 16,
    };
    assert_eq!(hit(&copies, partial, false).unwrap().forward(partial), None);
    let prefix = Range {
        address: 232,
        size: 8,
    };
    assert_eq!(
        hit(&copies, prefix, false).unwrap().forward(prefix),
        Some(Range {
            address: 128,
            size: 8
        })
    );
}
