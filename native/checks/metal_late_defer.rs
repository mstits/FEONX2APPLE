// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Exercise the exact pinned replay and the installed wrappers with the same
//! data. Compare every queued attachment, render-pass trace and range list.
#[path = "../metal_late_defer.rs"]
mod replay;

// The fixture consumes a 32-word control block, 16 texture descriptions,
// nine views, 16 bindings (including vertex, storage and uniform ranges),
// two push-constant banks, and a 20-entry table of handles and serials.
type Packet = [u64; 528];
unsafe extern "C" {
    fn pin_step(op: u32, packet: *const u64, out: *mut u64);
    fn port_step(op: u32, packet: *const u64, out: *mut u64);
}

struct Trace {
    pin: Vec<u64>,
    port: Vec<u64>,
    steps: usize,
}
impl Trace {
    fn new() -> Self {
        Self {
            pin: vec![0; 16384],
            port: vec![0; 16384],
            steps: 0,
        }
    }
    fn check(&mut self, op: u32, p: &Packet) {
        self.steps += 1;
        unsafe {
            pin_step(op, p.as_ptr(), self.pin.as_mut_ptr());
            port_step(op, p.as_ptr(), self.port.as_mut_ptr());
        }
        let n = self.pin[0] as usize;
        if self.pin[..n] != self.port[..n] {
            let index = (0..n).find(|&i| self.pin[i] != self.port[i]).unwrap();
            panic!(
                "step {} op {op} word {index} mismatch pin {} port {} args {:?}",
                self.steps,
                self.pin[index],
                self.port[index],
                &p[..32]
            );
        }
    }
}
struct Rand(u64);
impl Rand {
    fn n(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 24) % n
    }
    fn addr(&mut self) -> u64 {
        match self.n(32) {
            0 => 0,
            1 => u64::MAX - 56,
            2 => 0x9800,
            _ => 0x1000 + self.n(128) * 128,
        }
    }
    fn packet(&mut self) -> Packet {
        let mut p = [0; 528];
        p[..29].copy_from_slice(&[
            self.n(7),
            self.n(1 << 32),
            self.n(2),
            self.n(10),
            self.n(256),
            self.n(10000),
            self.n(1 << 32),
            self.n(21),
            self.n(6),
            self.n(7),
            u64::from(self.n(12) == 0),
            self.n(65536),
            self.n(17),
            u64::from(self.n(11) == 0),
            u64::from(self.n(11) == 0),
            u64::from(self.n(13) == 0),
            self.n(256),
            self.n(16),
            self.addr(),
            self.addr(),
            self.n(2),
            u64::from(self.n(16) == 0),
            if self.n(4) == 0 { self.addr() } else { 0 },
            u64::from(self.n(16) == 0),
            self.addr(),
            self.n(1 << 32),
            u64::from(self.n(20) == 0),
            [0, 1, 32, 33, 64, 65, 88, 1023, 1024][self.n(9) as usize],
            self.n(2),
        ]);
        for (k, v) in p[32..160].as_chunks_mut::<8>().0.iter_mut().enumerate() {
            v.copy_from_slice(&[
                k as u64 + 1,
                0x1000 + self.n(32) * 1024,
                self.n(9) * 256,
                self.n(11),
                self.n(128),
                self.n(128),
                self.n(12),
                self.n(12),
            ]);
        }
        for v in p[160..232].as_chunks_mut::<8>().0 {
            v.copy_from_slice(&[
                self.n(18),
                self.n(8),
                self.n(4),
                self.n(7),
                self.n(5),
                self.n(100),
                self.n(2),
                self.n(8),
            ]);
        }
        p[230] = self.n(4);
        for v in p[232..424].as_chunks_mut::<12>().0 {
            v.copy_from_slice(&[
                self.n(48),
                self.n(2),
                self.n(34),
                self.n(34) * 8,
                self.n(4),
                self.n(11),
                self.addr(),
                if self.n(3) == 0 { self.n(8) * 128 } else { 0 },
                self.addr(),
                self.n(8) * 64,
                self.addr(),
                self.n(8) * 64,
            ]);
        }
        for a in &mut p[424..488] {
            *a = self.addr()
        }
        for a in &mut p[488..508] {
            *a = self.n(20)
        }
        for a in &mut p[508..] {
            *a = self.n(2)
        }
        p
    }
}

fn queues(rng: &mut Rand, t: &mut Trace) {
    for round in 0..256u64 {
        let mut p = rng.packet();
        t.check(0, &p);
        for step in 0..48 {
            let op = if step < 4 || rng.n(10) < 5 {
                1
            } else {
                [2, 3, 4, 5, 6, 7, 8, 9, 11, 12][rng.n(10) as usize]
            };
            if step != 0 && rng.n(3) != 0 {
                p = rng.packet();
            }
            if round % 16 == 0 {
                p[0] = u64::MAX
            }
            t.check(op, &p);
        }
        t.check(3, &p);
        // Same-origin partial and full overwrites, including an independent
        // depth/stencil plane, duplicate slots, masked and BC attachments.
        p[3] = 2;
        p[32] = round + 1;
        p[35] = 4;
        p[36] = round % 128;
        p[38] = 8;
        for v in p[160..232].as_chunks_mut::<8>().0 {
            v.copy_from_slice(&[16, 0, 0, 0, 0, 0, 0, 0]);
        }
        p[160..168].copy_from_slice(&[0, 2, 0, 0, 4, 0, 1, 0]);
        p[224..232].copy_from_slice(&[1, 2, 0, 0, 4, 0, 3, 0]);
        t.check(1, &p);
        p[164] = round % 9;
        p[230] = round % 4;
        t.check(1, &p);
        p.copy_within(160..168, 168);
        p[166] = 0;
        p[174] = 0;
        p[230] = 0;
        p[16] = round;
        t.check(2, &p);
        t.check(3, &p);
    }
    // The oldest entry is evicted at capacity. Later descriptor changes must
    // not mutate the snapshots already owned by the queue.
    for round in 0..4 {
        let mut p = [0; 528];
        p[3] = 1;
        p[35] = 1;
        p[34] = 256;
        p[166] = 1;
        t.check(0, &p);
        for k in 1..=128 {
            p[32] = k;
            p[33] = 0x20000 + 4096 * k;
            p[0] = round;
            p[5] = k;
            t.check(1, &p);
        }
        t.check(3, &p);
    }
}
fn cache(rng: &mut Rand, t: &mut Trace) {
    for round in 0..1024 {
        let mut p = rng.packet();
        p[3] = 1;
        p[32] = 1;
        p[40] = 2;
        p[29] = round % 256;
        p[30] = p[35];
        p[160..232].fill(0);
        // Color-only, depth-only, stencil-only, then all planes. For
        // each combination try all cache validity and dirty-rectangle bits.
        p[166] = u64::from(matches!(round / 256, 0 | 3));
        p[224] = 1;
        p[230] = round / 256;
        if round % 5 == 0 {
            p[161] = 8;
            p[30] = rng.n(11);
        }
        t.check(0, &p);
        t.check(1, &p);
        t.check(3, &p);
    }
}

fn shaders(rng: &mut Rand, t: &mut Trace) {
    for kind in [3, 4, 5, 6, 13, 16, 17, 19, 22, 24, 28, 30, 31, 33, 43, 45] {
        for iteration in 0..256 {
            let mut p = rng.packet();
            p[9] = p[8];
            p[12] = 1;
            p[232] = kind;
            if iteration % 2 == 0 {
                p[234] %= 16;
                p[236] = 0;
                p[237] = 9;
            }
            if kind == 24 && iteration % 3 == 0 {
                p[7] = 20;
                p[488..528].fill(1);
                p[160] = 0;
                p[166] = 1;
            }
            t.check(0, &p);
            t.check(1, &p);
            p[0] += iteration % 2;
            t.check(7, &p);
            t.check(8, &p);
            p[8] %= 5;
            p[9] = p[8];
            t.check(1, &p);
            p[160 + 6] = 0;
            t.check(9, &p);
            t.check(3, &p);
        }
    }
}
fn compute(rng: &mut Rand, t: &mut Trace) {
    for kind in [1, 3, 4, 5, 6, 12, 13, 16, 17, 19, 28, 30, 33, 43, 45] {
        for iteration in 0..256 {
            let mut p = rng.packet();
            p[8] %= 2;
            p[9] = p[8];
            p[12] = 1;
            p[232] = kind;
            if iteration % 2 == 0 {
                p[13..16].fill(0);
                p[10] = 0;
                p[22..24].fill(0);
                p[26] = 0;
                p[234] %= 16;
                let slot = p[234] as usize;
                let address = 0x1000 + 128 * (iteration % 96);
                p[238] = address;
                p[239] = 128;
                p[240 + 12 * slot] = address;
                p[241 + 12 * slot] = 128;
                p[242 + 12 * slot] = address;
                p[243 + 12 * slot] = 128;
                if iteration % 4 == 0 {
                    p[3] = 0;
                    p[224] = 16;
                } else {
                    p[224] = (5 + p[234]) % 20;
                    p[224] = p[224].saturating_sub(1);
                }
            }
            t.check(10, &p);
        }
    }
}
fn main() {
    let mut rng = Rand(0x5719_003a_fabe_0fe1);
    let mut t = Trace::new();
    queues(&mut rng, &mut t);
    cache(&mut rng, &mut t);
    shaders(&mut rng, &mut t);
    compute(&mut rng, &mut t);
    println!(
        "Metal deferred clears, shader conflicts and compute dependencies passed {} pinned comparisons",
        t.steps
    );
}
