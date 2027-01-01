// SPDX-License-Identifier: MIT
//! Feed the same compact, full and linked command lists to both drivers.
//! The Objective-C fixture records each arena request and the exact bytes
//! passed to each dispatch, along with cache entries after writes.
#[cfg(port)]
#[path = "../metal_commands.rs"]
mod metal_commands;
#[cfg(port)]
#[path = "../metal_late_indices.rs"]
mod metal_late_indices;

unsafe extern "C" {
    fn exercise(seed: u32, round: u32, stream: *const u64, tail: *const u64);
}

struct Stream(Vec<u64>);
impl Stream {
    fn add(&mut self, op: u32, payload: &[u64]) {
        self.0
            .push(op as u64 | ((8 + size_of_val(payload)) as u64) << 32);
        self.0.extend_from_slice(payload);
    }
    fn indexed(&mut self, prim: u32, ty: u32, n: u32, addr: u64, ind: u64, words: usize) {
        let payload = [
            prim as u64 | ((ty as u64) << 32),
            n as u64 | (0xffff_fffbu64 << 32),
            13 | (((n % 3) as u64) << 32),
            addr,
            ind,
            0,
            0,
        ];
        self.add(26, &payload[..words]);
    }
    fn end(&mut self) {
        self.add(0, &[]);
    }
}

fn main() {
    let mut value = 0xd38e_6b9du32;
    for round in 0..320 {
        value ^= value << 13;
        value ^= value >> 17;
        value ^= value << 5;
        let addr = 0x120000 + u64::from(value & 0xffff);
        let mut stream = Stream(Vec::new());
        let mut tail = Stream(Vec::new());
        tail.indexed(8, 2, 77, addr + 701, 0, 4);
        tail.indexed(3, 0, 42, addr + 113, 0, 4);
        tail.add(25, &[7, 0, 0, addr + 70]);
        tail.end();
        // Deliberately repeat candidates across compact and full records.
        let iterations = if round % 41 == 0 { 300 } else { 4 + value % 24 };
        for k in 0..iterations {
            let near = addr + u64::from(k) * 71;
            stream.add(25, &[6 + u64::from(k % 2), 0, 0, near + 19, 0, 0]);
            stream.indexed(6 + k % 2, k % 3, 25, near, near + 17, 7);
            stream.indexed(3, 0, k + 1, near, 0, 4);
            stream.indexed(3, 0, k + 1, near, 0, 7);
            stream.indexed(8, k % 3, k + 8, near, 0, 4);
            stream.indexed(4, k % 3, k + 4, near + 30, 0, 7);
            if iterations > 200 {
                continue;
            }
            if k == 1 {
                stream.add(48, &[1 | (u64::from(value % 257) << 32)]);
            }
            if k == 2 {
                let dst = if round % 7 == 0 { 0 } else { near + 70 };
                for _ in 0..2 {
                    stream.add(7, &[dst, 16]);
                }
                stream.add(7, &[dst + 16, 4]);
            }
            if k == 3 && round % 13 == 0 {
                for j in 0..35 {
                    stream.add(7, &[0x140000 + j * 128, 8]);
                }
            }
        }
        match round % 13 {
            0..=6 => stream.add([6, 27, 34, 39, 60, 61, 63][(round % 13) as usize], &[0, 0]),
            7 => stream.add(7, &[addr]),
            8 => stream.add(28, &[u64::MAX]),
            9 => stream.add(28, &[0]),
            10 => stream.add(55, &[0]),
            11 => stream.add(3, &[tail.0.as_ptr() as u64]),
            _ => {}
        }
        stream.indexed(8, 1, 97, addr + 909, 0, 4);
        stream.end();
        unsafe { exercise(value, round, stream.0.as_ptr(), tail.0.as_ptr()) };
    }
}
