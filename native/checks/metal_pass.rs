// SPDX-License-Identifier: MIT
//! Generate aligned, canonical command lists and position expressions.
//! The two driver builds consume identical records except for local pointers.
#[path = "../metal_commands.rs"]
mod metal_commands;

use std::{ffi::c_void, io::Write, ptr};

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Op {
    code: u8,
    reg: u8,
    off: u16,
    value: f32,
}

impl Op {
    fn new(code: u8, reg: u8, value: f32) -> Self {
        Self {
            code,
            reg,
            off: 4,
            value,
        }
    }
}

#[repr(C)]
#[derive(Default)]
struct Expr {
    attr: u8,
    remap: u8,
    n: [u8; 4],
    ops: [[Op; 16]; 4],
}

impl Expr {
    fn position(mode: u32) -> Self {
        let mut e = Self::default();
        for i in 0..4 {
            let op = Op::new(2, i as u8, 0.);
            let constant = Op::new(1, 0, 1.);
            let ubo = Op::new(3, 1, 0.);
            let zero = Op::new(1, 0, 0.);
            let ops: &[Op] = match mode {
                1 => &[op, Op::new(4, 0, 0.), Op::new(4, 0, 0.)],
                2 => &[op, ubo, Op::new(5, 0, 0.), ubo, Op::new(6, 0, 0.)],
                3 => &[op, constant, Op::new(7, 0, 0.)],
                4 => &[op, constant, zero, Op::new(8, 0, 0.)],
                5 if i == 2 => &[ubo],
                _ => &[op],
            };
            e.n[i] = ops.len() as u8;
            e.ops[i][..ops.len()].copy_from_slice(ops);
        }
        e
    }
}

unsafe extern "C" {
    fn pass_program() -> *const c_void;
    fn pass_target(rt: *mut u64, n: i32, depth: i32);
    fn pass_test(
        params: *const u32,
        vertices: *const f32,
        indices: *const u32,
        expr: *const Expr,
        binding: *const u32,
        commands: *const u64,
        rest: *const u64,
        output: *mut u64,
    );
}

struct Random(u64);
impl Random {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 15) as u32
    }
}

#[derive(Default)]
struct List(Vec<u64>);

impl List {
    fn record(&mut self, op: u32, payload: &[u64]) {
        let size = 8 + size_of_val(payload) as u64;
        self.0.push(op as u64 | size << 32);
        self.0.extend_from_slice(payload);
    }
    fn end(&mut self) {
        self.record(0, &[]);
    }
    fn rt(&mut self, n: i32, depth: bool) {
        self.record(8, &[0; 30]);
        let offset = self.0.len() - 30;
        unsafe {
            pass_target(self.0[offset..].as_mut_ptr(), n, depth.into());
        }
    }
    fn scissor(&mut self, x: i32, y: i32, w: u32, h: u32) {
        self.record(12, &[pair(x as u32, y as u32), pair(w, h)]);
    }
    fn viewport(&mut self, rect: [f32; 4]) {
        let [x, y, w, h] = rect.map(f32::to_bits);
        self.record(11, &[pair(0, 1), pair(x, y), pair(w, h), 0]);
    }
    fn draw(&mut self, prim: u32) {
        self.record(25, &[prim as u64, pair(3, 1), 0]);
    }
    fn mixed(&mut self, r: &mut Random, n: u32) {
        for _ in 0..n {
            let bits = r.next();
            let val = r.next() as u64;
            match bits % 28 {
                0 => self.rt((bits >> 9 & 3) as i32, bits & 0x100 != 0),
                1 => self.scissor(-9, 3, (val % 160) as u32, bits % 200),
                2 => self.viewport([bits as i32 as f32 % 128., 2., (val % 129) as f32, -1.]),
                3 => self.record(14, &[unsafe { pass_program() } as u64, val & 31]),
                4..=7 => self.record(15, &[pair(bits % 6, val as u32), val]),
                8 => self.record(55, &[0, 0, 0, 0, pair(8, 4)]),
                9 => self.record(26, &[4, 0, 0, 0]),
                10 => self.record(64, &[val & 1, 0]),
                11 => self.record(45, &[val & 1]),
                12 => self.record(6, &[0, 0, val % 5000]),
                13 => self.record(7, &[0, 0, 0]),
                14 => self.record(28, &[val & 15]),
                15 => self.record(27, &[pair(1, 1), val & 1, 0, 0]),
                16 => self.record([31, 36, 39][val as usize % 3], &[1, val & 1, 0]),
                17 => self.record(
                    [9, 10, 44, 38, 54, 34, 60, 61, 63, 51][val as usize % 10],
                    &[],
                ),
                18 => self.record(
                    [2, 4, 5, 29, 30, 32, 37, 41, 42, 43, 62, 65][val as usize % 12],
                    &[],
                ),
                _ => self.draw(1 + bits % 10),
            }
        }
    }
}

fn pair(x: u32, y: u32) -> u64 {
    x as u64 | (y as u64) << 32
}

struct Case {
    p: [u32; 35],
    vertices: [[f32; 4]; 6],
    indices: [u32; 6],
    expr: Expr,
    binding: [u32; 7],
}

impl Case {
    fn new(seed: u32) -> Self {
        let mut p = [0u32; 35];
        p[0] = 0x8000007f;
        p[3..7].copy_from_slice(&[0., 0., 128., 128.].map(f32::to_bits));
        p[7..11].copy_from_slice(&[0, 0, 128, 128]);
        p[13] = 3;
        p[14] = u32::MAX;
        p[15] = 0x2e;
        p[16] = 96;
        p[20] = 0.25f32.to_bits();
        p[21] = 7;
        p[22] = 1;
        p[23] = u32::MAX;
        p[24] = 1;
        p[25] = 70;
        p[27] = 4;
        p[28] = 3;
        p[30] = (seed / 2) % 3;
        p[31] = seed & 1;
        p[32] = 0x3ff;
        let mut vertices = [[0.; 4]; 6];
        let corners = [
            [-1., -1., 0., 1.],
            [1., -1., 0., 1.],
            [-1., 1., 0., 1.],
            [1., 1., 0., 1.],
        ];
        match (seed / 6) % 3 {
            0 => vertices[..3].copy_from_slice(&[corners[0], [3., -1., 0., 1.], [-1., 3., 0., 1.]]),
            1 => {
                p[27] = 5;
                p[28] = 4;
                vertices[..4].copy_from_slice(&corners);
            }
            _ => {
                p[28] = 6;
                vertices = [0, 1, 2, 2, 1, 3].map(|i| corners[i]);
            }
        }
        let mut indices = [0; 6];
        for i in 0..6 {
            let bytes = 1 << p[30];
            indices[i * bytes / 4] |= (i as u32) << (8 * ((i * bytes) % 4));
        }
        Self {
            p,
            vertices,
            indices,
            expr: Expr::position((seed / 18) % 6),
            binding: [0; 7],
        }
    }

    fn run(&self, list: &List, rest: Option<&List>) -> [u64; 11] {
        let mut out = [0; 11];
        let tail = rest.map(|l| l.0.as_ptr() as u64);
        unsafe {
            pass_test(
                self.p.as_ptr(),
                self.vertices.as_ptr().cast(),
                self.indices.as_ptr(),
                &self.expr,
                self.binding.as_ptr(),
                list.0.as_ptr(),
                tail.as_ref().map_or(ptr::null(), ptr::from_ref),
                out.as_mut_ptr(),
            );
        }
        out
    }
}

fn measure() {
    // Darwin thread CPU time excludes process launch, preemption and I/O.
    unsafe extern "C" {
        fn clock_gettime_nsec_np(clock: i32) -> u64;
    }
    let now = || unsafe { clock_gettime_nsec_np(16) }; // CLOCK_THREAD_CPUTIME_ID
    for workload in [
        "scissor",
        "indexed",
        "full",
        "repeated",
        "viewport",
        "bindings",
        "nested",
        "pool",
        "color",
        "separated",
    ] {
        let mut list = List::default();
        let mut nested = List::default();
        nested.scissor(0, 0, 32, 32);
        nested.draw(4);
        nested.end();
        for i in 0..128 {
            if workload == "pool" {
                list.record(29, &[0]);
                continue;
            }
            if workload == "color" {
                list.record(13, &[0]);
                list.record(15, &[1, 1]);
                list.record(25, &[4; 6]);
                continue;
            }
            if workload == "nested" {
                list.record(3, &[nested.0.as_ptr() as u64]);
                continue;
            }
            if workload != "repeated" {
                list.scissor(i % 16, 0, 32, 32);
            }
            match workload {
                "separated" => {
                    list.record(29, &[0]);
                    list.draw(4);
                }
                "indexed" => list.record(26, &[4, 3, 1 << 32, 0]),
                "full" => list.record(25, &[4, pair(3, 1), 0, 0, 0, 0]),
                "viewport" => {
                    list.viewport([0., 0., 26., 64.]);
                    list.draw(4);
                }
                "bindings" => {
                    list.record(15, &[pair(2, 0xffff - i as u32), 0]);
                    list.draw(4);
                }
                _ => list.draw(4),
            }
        }
        list.end();
        let mut c = Case::new(4);
        c.p[0] |= 1 << 22;
        c.p[9] = 32;
        c.p[10] = 32;
        let scans = if workload == "scissor" { 25_000 } else { 2_000 };
        let mut sum = 0u64;
        let start = now();
        for _ in 0..scans {
            sum += c.run(&list, None).into_iter().sum::<u64>();
        }
        let elapsed = now() - start;
        println!("{workload} {scans} {elapsed} {sum}");
    }
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--measure") {
        measure();
        return;
    }
    let mut output = std::io::BufWriter::new(std::io::stdout().lock());
    let mut emit = |out: [u64; 11]| writeln!(output, "{out:?}").unwrap();
    for seed in 0..512 {
        let mut rng = Random(0x9e3779b97f4a7c15 ^ seed as u64);
        let mut c = Case::new(seed);
        let mut nested = List::default();
        nested.scissor(0, 0, 20, 32);
        nested.draw(4);
        nested.end();
        let mut list = List::default();
        list.record(3, &[nested.0.as_ptr() as u64]);
        list.rt(1 + (seed % 3) as i32, true);
        list.draw(4);
        list.end();
        let valid = c.run(&list, None);
        assert_eq!(valid[3], 1, "depth {seed}");
        assert_eq!(valid[5], 7, "geometry {seed}");
        emit(valid);
        c.p[0] |= 1 << 22;
        c.p[9] = 24;
        c.p[10] = 24;
        let area = c.run(&list, None);
        assert_eq!(&area[..3], &[1, 24, 32]);
        emit(area);

        // Mutate winding, clip depth, viewport and fetch conditions.
        c.p[0] = (c.p[0] & !(1 << 22)) | (rng.next() & 0x401c0200);
        c.p[2] = seed % 4;
        c.expr.remap = (seed & 1) as u8;
        match seed % 17 {
            0 => c.p[16] = 31,
            1 => c.p[0] |= 1 << 12,
            2 => c.p[0] |= 1 << 13,
            3 => c.p[0] |= 1 << 14,
            4 => c.vertices[0][0] = f32::NAN,
            5 => c.vertices[1][3] = 0.,
            6 => c.vertices[1][2] = 2.,
            7 => c.vertices[2] = c.vertices[1],
            8 => c.p[29] = u32::MAX,
            9 => c.p[15] = 0x11,
            10 => {
                c.p[0] |= 1 << 29;
                c.p[17] = 1;
            }
            11 => c.p[11] = 256,
            12 => c.p[11] = 4,
            13 => {
                c.p[0] |= 1 << 21;
                c.p[5] = 127f32.to_bits();
            }
            14 => c.vertices[0][0] = -0.999999,
            15 => c.vertices[1][0] = 2.9999,
            _ => c.vertices[0][1] = 1.,
        }
        emit(c.run(&list, None));

        // Static full-screen triangles cover independent pixel formats.
        let mut c = Case::new(0);
        c.p[18] = 1 + (seed % 8) * 2;
        c.p[19] = seed / 8 % 4;
        c.p[25] = seed % 256;
        c.p[14] = rng.next();
        c.p[23] = rng.next();
        c.p[12] = seed % 8;
        c.p[26] = seed & 1;
        c.p[0] |= (3 << 23) | (rng.next() & 0x40180200);
        c.p[20] = [0., 0.5, -1., 1.5, f32::NAN][seed as usize % 5].to_bits();
        emit(c.run(&list, None));

        let mut commands = List::default();
        let mut rest = List::default();
        c.p[0] = rng.next() | 1 << 22;
        c.p[1] = (seed % 119 == 0) as u32;
        c.p[9] = rng.next() % 48;
        c.p[10] = rng.next() % 48;
        c.p[13] = rng.next() & 15;
        c.p[21] = rng.next() & 255;
        c.p[22] = seed % 2;
        c.p[32] = rng.next() & 0x3ff;
        c.p[33] = rng.next();
        c.p[34] = seed % 5;
        c.binding[0] = (1 + seed % 47) | ((seed / 47 % 2) << 8);
        c.binding[1] = rng.next() % 48;
        commands.mixed(&mut rng, seed % 64);
        if seed % 4 == 0 {
            commands.rt(0, false);
        }
        commands.end();
        rest.mixed(&mut rng, 16);
        rest.end();
        emit(c.run(&commands, Some(&rest)));

        // Exercise every replay opcode with a readable canonical payload.
        let mut ops = List::default();
        let op = seed % 67;
        match op {
            1 | 3 => ops.record(op, &[nested.0.as_ptr() as u64]),
            8 => ops.rt((seed % 4) as i32, seed & 1 != 0),
            14 => ops.record(op, &[0, 3]),
            _ => ops.record(op, &[0; 8]),
        }
        ops.draw(if seed % 5 == 0 { 64 } else { 4 });
        ops.end();
        emit(Case::new(seed).run(&ops, None));
    }

    // Vary both compact and full-sized records. An unfinished pair must
    // leave list links, bindings and draw counts visible to the next scan.
    for seed in 0..512 {
        let mut c = Case::new(seed);
        c.p[0] |= 1 << 22;
        c.p[9] = 24;
        c.p[10] = 24;
        let mut child = List::default();
        child.draw(4);
        child.end();
        let mut list = List::default();
        for i in 0..=seed % 64 {
            list.scissor(i as i32 - 16, 0, 24, 32);
            match (seed + i) % 9 {
                0 => list.record(26, &[4, 3, 1 << 32, 0]),
                1 => list.record(25, &[4, pair(3, 1), 0, 0, 0, 0]),
                2 => list.record(26, &[4, 3, 1 << 32, 0, 0, 0, 0]),
                3 => list.record(3, &[child.0.as_ptr() as u64]),
                4 => list.record(15, &[pair(2, 0xffff - i), 0]),
                5 => list.scissor(0, 0, 8, 12),
                _ => list.draw(4),
            }
        }
        list.scissor(0, 0, 100, 100);
        if seed % 5 == 0 {
            list.viewport([0., 0., 10., 10.]);
        }
        if seed & 2 != 0 {
            list.draw(if seed & 4 != 0 { 64 } else { 4 });
        }
        list.end();
        emit(c.run(&list, Some(&child)));
    }

    // Put a scissor immediately before or on the last permitted record.
    // The following large draw changes the answer only if reached in time.
    for limit in [16_384, 32_768] {
        for prefix in limit - 3..=limit {
            let mut c = Case::new(4);
            c.p[0] |= 1 << 22;
            c.p[9] = 16;
            c.p[10] = 16;
            let mut ops = List::default();
            for _ in 0..prefix {
                ops.scissor(0, 0, 16, 16);
            }
            ops.scissor(0, 0, 128, 128);
            ops.draw(4);
            ops.end();
            emit(c.run(&ops, None));
        }
    }

    for count in [32, 33, 127, 128, 511, 512, 1024, 1025, 16383, 16384, 32768] {
        let mut ops = List::default();
        for _ in 0..count {
            if count <= 1025 {
                ops.draw(4);
            } else {
                ops.record(29, &[]);
            }
        }
        ops.rt(3, true);
        ops.draw(4);
        ops.end();
        let mut c = Case::new(0);
        c.p[0] |= 1 << 22;
        c.p[10] = 16;
        emit(c.run(&ops, None));
    }

    check_colors(&mut emit);
    check_state_changes(&mut emit);
    check_links(&mut emit);
}

// A narrower channel mask is redundant only until another state change.
// Exercise re-expansion, program binding and viewport changes in the same
// stream as fixed-size pool records. The pin supplies all eleven results.
fn check_state_changes(emit: &mut impl FnMut([u64; 11])) {
    for seed in 0..256u32 {
        let mut c = Case::new(seed);
        c.p[0] |= 1 << 22;
        c.p[9..11].fill(32);
        c.p[14] = 0x0f | seed;
        c.p[21] = 255;
        c.p[23] = 0x5555_5555u32.rotate_left(seed);
        let mut list = List::default();
        for i in 0..4 {
            let channels = [seed, 0, 0xff, seed << 8][i];
            list.record(15, &[pair(2, channels)]);
            list.scissor(i as i32, 0, 24, 32);
            for _ in 0..(seed & 7) {
                list.record(29, &[0]);
            }
            list.draw(4);
            let mut prefix = List(list.0.clone());
            prefix.end();
            emit(c.run(&prefix, None));
            list.viewport([0., 0., (seed % 32 + 1) as f32, 24.]);
            let program = if i % 2 == 0 {
                0
            } else {
                (unsafe { pass_program() }) as u64
            };
            list.record(14, &[program, 1 + u64::from(seed % 3)]);
            list.record(15, &[pair(2, channels)]);
            list.draw(4);
        }
        list.rt(3, true);
        list.draw(4);
        list.end();
        emit(c.run(&list, None));
    }
}

fn check_colors(emit: &mut impl FnMut([u64; 11])) {
    // Intersect independent color write and output masks. Each of the 256
    // attachment subsets is exercised with all 16 channel patterns. Bits
    // outside the intersection must not leak into a neighboring target.
    let mut empty = List::default();
    empty.end();
    let mut c = Case::new(0);
    c.p[21] = 0xff;
    let mut rng = Random(0x42897b24376a92cb);
    for targets in 0..=255 {
        for channels in 0..16 {
            let mut mask = 0;
            for i in 0..8 {
                if targets & (1 << i) != 0 {
                    mask |= channels << (4 * i);
                }
            }
            let noise = rng.next();
            c.p[14] = mask | noise;
            c.p[23] = mask | !noise;
            let out = c.run(&empty, None);
            assert_eq!(out[10], if channels == 0 { 0 } else { targets });
            emit(out);
        }
    }
}

fn check_links(emit: &mut impl FnMut([u64; 11])) {
    let mut rng = Random(0x7b35c3e3f6df21db);
    // Alternate passive records with compact, full and differently sized
    // draws. Cross call, jump, return and handle boundaries, including
    // overflow of the eight-entry return stack and a temporary unbind.
    for seed in 0..512 {
        let mut c = Case::new(seed);
        c.p[0] |= 1 << 22;
        c.p[9] = 12;
        c.p[10] = 16;
        let mut leaf = List::default();
        for i in 0..=seed % 32 {
            let value = rng.next();
            let pool = if i & 1 == 0 { 29 } else { 30 };
            match (i + seed) % 9 {
                0 => leaf.record(pool, &[0]),
                1 => leaf.record(15, &[pair(1, value)]),
                2 => leaf.record(15, &[pair(2, value), 0]),
                3 => leaf.record(13, &[value.into()]),
                4 => leaf.record(pool, &[0, 0, 0]),
                5 => leaf.record(15, &[pair(4, value)]),
                6 => leaf.viewport([0., 0., 24., 48.]),
                7 => leaf.scissor(1, 2, i + 32, 35),
                _ => leaf.record(15, &[pair(5, value), 0]),
            }
            match (value >> 12) % 6 {
                0 => leaf.draw(4),
                1 => leaf.record(25, &[4, pair(3, 1), 0, 0, 0, 0]),
                2 => leaf.record(26, &[4, 3, 1 << 32, 0]),
                3 => leaf.record(26, &[4, 3, 1 << 32, 0, 0, 0, 0]),
                4 => leaf.record(25, &[4, pair(3, 1), 0, 0]),
                _ => (),
            }
        }
        if seed & 4 != 0 {
            leaf.rt(0, false);
        }
        leaf.end();
        let mut lists = vec![leaf];
        for level in 0..=seed % 10 {
            let mut caller = List::default();
            caller.scissor(0, 0, 24, 32);
            let link = if level == 0 && seed & 1 != 0 { 1 } else { 3 };
            caller.record(link, &[lists.last().unwrap().0.as_ptr() as u64]);
            caller.record(30, &[0]);
            caller.draw(if seed & 2 != 0 { 64 } else { 4 });
            caller.end();
            lists.push(caller);
        }
        let mut rest = List::default();
        rest.rt(3, true);
        rest.scissor(0, 0, 128, 128);
        rest.draw(4);
        rest.end();
        emit(c.run(lists.last().unwrap(), Some(&rest)));
    }

    // Links consume no command budget. Put a probe after a nested run of
    // depth ranges and both kinds of pool, just inside or outside the limits.
    for limit in [128, 512, 16_384, 32_768] {
        for count in limit - 2..=limit + 1 {
            let mut c = Case::new(0);
            c.p[0] |= 1 << 22;
            c.p[9] = 16;
            c.p[10] = 16;
            let mut child = List::default();
            for i in 0..count {
                child.record([13, 29, 30][i % 3], &[0]);
            }
            child.end();
            let mut list = List::default();
            if limit == 128 {
                list.rt(3, true);
            }
            list.record(3, &[child.0.as_ptr() as u64]);
            match limit {
                512 => list.rt(3, true),
                16_384 => list.record(34, &[0; 8]),
                32_768 => list.scissor(0, 0, 128, 128),
                _ => (),
            }
            list.draw(4);
            list.end();
            let out = c.run(&list, None);
            match limit {
                128 | 512 => assert_eq!(out[3] != 0, count < limit),
                16_384 => assert_eq!(out[4] != 0, count < limit),
                _ => assert_eq!(out[0] != 0, count + 2 > limit),
            }
            emit(out);
        }
    }
}
