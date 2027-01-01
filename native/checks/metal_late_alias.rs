// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Differential traces through the complete registration and writer lifecycle.
#[allow(dead_code)]
#[path = "../layout.rs"]
mod layout;
#[path = "../metal_helpers.rs"]
mod metal_helpers;
#[path = "../metal_late_alias.rs"]
mod metal_late_alias;

use layout::TexDesc;

type Reply = [u64; 96];
unsafe extern "C" {
    fn pin_geometry(args: &[usize; 16], out: &mut [usize; 15]);
    fn port_geometry(args: &[usize; 16], out: &mut [usize; 15]);
    fn pin_alias(
        op: u32,
        id: i32,
        desc: &TexDesc,
        mem: usize,
        pool: usize,
        serial: u64,
        out: &mut Reply,
    );
    fn port_alias(
        op: u32,
        id: i32,
        desc: &TexDesc,
        mem: usize,
        pool: usize,
        serial: u64,
        out: &mut Reply,
    );
}

#[repr(u32)]
#[derive(Clone, Copy, Debug)]
enum Op {
    Probe,
    Add,
    Remove,
    Write,
    Refresh,
    Drop,
    Drain,
    Seen,
    Gather,
    Synced,
    Reset,
    Read,
}
use Op::*;

#[derive(Clone, Copy, Debug)]
struct Input {
    d: TexDesc,
    mem: usize,
    pool: usize,
    serial: u64,
}

impl Input {
    fn new(i: u32, format: i32, width: u32) -> Self {
        Self {
            d: TexDesc {
                target: 1,
                format,
                width,
                height: 3 + i % 113,
                depth: 1,
                levels: 1,
                ..TexDesc::default()
            },
            mem: 0x2000_0000 + i as usize * 0x1000,
            pool: 0x8000_0000 + i as usize * 0x2000,
            serial: i as u64 + 1,
        }
    }

    fn step(self, op: Op, id: i32) -> Reply {
        let mut pin = [0; 96];
        let mut port = [0; 96];
        unsafe {
            pin_alias(
                op as u32,
                id,
                &self.d,
                self.mem,
                self.pool,
                self.serial,
                &mut pin,
            );
            port_alias(
                op as u32,
                id,
                &self.d,
                self.mem,
                self.pool,
                self.serial,
                &mut port,
            );
        }
        if let Some(i) = pin.iter().zip(port).position(|(p, q)| *p != q) {
            panic!(
                "{op:?} id {id} input {self:?} reply[{i}] pin {} vs port {}",
                pin[i], port[i]
            );
        }
        port
    }
}

fn classification() {
    for f in -16..288 {
        let mut t = Input::new((f + 16) as u32, f, 24);
        t.step(Probe, -1);
        for (target, samples, flags) in [
            (4, 1, 0),
            (8, 1, 0),
            (2, 1, 0),
            (1, 2, 0),
            (1, 1, 16),
            (1, 1, 64),
            (1, 0, 8),
        ] {
            t.d.target = target;
            t.d.samples = samples;
            t.d.flags = flags;
            t.step(Probe, f);
        }
        t.mem = 0;
        t.step(Probe, 0);
    }
}

fn pair(i: u32) -> (Input, Input) {
    let format = 0x41 + (i % 16) as i32;
    let bytes = layout::g_nvn_fmt_lut[format as usize].bpb;
    let mut block = Input::new(i, format, 32 + (i % 8) * 16);
    block.d.height = 8 + i % 17 * 8;
    let mut plain = block;
    plain.d.format = if bytes == 8 { 0x16 } else { 0x2e };
    plain.serial += 4096;
    block.d.width *= 4;
    block.d.height *= 4;
    (block, plain)
}

fn pairing() {
    for i in 0..320 {
        let (mut a, mut b) = pair(i);
        if i % 3 != 0 {
            a.d.target = if i % 3 == 1 { 4 } else { 8 };
            b.d.target = 4;
            a.d.depth = if a.d.target == 4 { 6 } else { 1 };
            b.d.depth = 6;
            a.d.levels = 1 + i % 4;
            b.d.levels = a.d.levels;
            a.d.gob_order = (i % 2) as u16;
            b.d.gob_order = a.d.gob_order;
        } else {
            a.d.width -= i % 4;
            a.d.height -= i / 4 % 4;
        }
        let (left, right) = if i % 2 == 0 { (a, b) } else { (b, a) };
        left.step(Add, 63);
        let state = right.step(Add, 64);
        assert_eq!(state[3], left.serial);
        assert_eq!(left.step(Probe, 63)[3], right.serial);
        let mut bad = right;
        bad.serial = left.serial;
        assert_eq!(bad.step(Probe, 64)[2], 0);
        for n in 0..8 {
            let mut bad = right;
            match n {
                0 => bad.d.width += 7,
                1 => bad.d.height += 5,
                2 => bad.d.gob_order ^= 1,
                3 => bad.d.pkg_layout = 0x305,
                4 => bad.d.levels += 1,
                5 => bad.d.depth += 1,
                6 => bad.d.target = 8,
                _ => bad.mem += 256,
            }
            bad.step(Probe, 64);
        }
        b.step(Seen, if i % 2 == 0 { 64 } else { 63 });
        assert_eq!(a.step(Gather, 63)[41], b.serial);
        assert_eq!(a.step(Gather, 63)[40], 0);
        left.step(Remove, 63);
        right.step(Remove, 64);
        assert_eq!(left.step(Remove, 63)[4], 0);
        left.step(Reset, 0);
    }
}

fn writer_lifecycle() {
    for i in 0..320 {
        let width = 19 + i % 67;
        let mut writer = Input::new(i, 0x11, width);
        let mut alias = writer;
        let (format, scale) = [(1, 1), (5, 2), (0x12, 4), (0x16, 8), (0x2f, 16)][i as usize % 5];
        writer.d.width = width * scale;
        alias.d.format = format;
        alias.d.width = width * 4;
        writer.d.flags = if i & 8 != 0 { 8 } else { 0 };
        alias.d.flags = if i & 16 != 0 { 8 } else { 0 };
        alias.serial += 8192;
        let id = [0, 1, 31, 63, 64, 1023, 1024, 65535, 65536, 99001][i as usize % 10];
        if i % 2 == 0 {
            alias.step(Add, id);
        }
        writer.step(Write, i as i32);
        if i % 2 == 1 {
            alias.step(Add, id);
        }
        let state = alias.step(Refresh, id);
        let hot = u64::from(i & 24 != 24);
        assert_eq!((state[9], state[10], state[17]), (hot, hot, hot));
        let reads = alias.step(Read, i as i32);
        assert_eq!(reads[31], hot);
        assert_eq!(reads[32], hot * u64::from(i & 1));
        alias.step(Synced, id);
        alias.step(Read, i as i32);
        alias.step(Add, id);
        assert_eq!(alias.step(Refresh, id)[17], 0);
        alias.d.stride = i + 1;
        alias.step(Add, id);
        assert_eq!(alias.step(Refresh, id)[17], hot);
        alias.step(Write, id);
        assert_eq!(writer.step(Refresh, id)[10], 0);
        alias.step(Remove, id);
        writer.step(Add, id);
        assert_eq!(writer.step(Refresh, id)[9], hot);
        writer.step(Drop, id);
        writer.step(Drain, id);
        assert_eq!(writer.step(Refresh, id)[10], 0);
        writer.step(Reset, id);
    }
}

fn rings_and_overflow() {
    let (block, mut plain) = pair(7);
    let mut writer = plain;
    writer.d.format = 1;
    writer.d.width *= 16;
    writer.step(Write, 3);
    for id in 0..2112 {
        plain.serial = 9000 + id as u64;
        plain.step(Add, id);
        plain.step(Seen, id);
    }
    let state = block.step(Add, 99999);
    assert_eq!(
        (state[5], state[14], state[15], state[60]),
        (2112, 2048, 1, 32)
    );
    assert_eq!(writer.step(Refresh, 0)[10], 2112);
    for i in 0..132 {
        let hits = block.step(Gather, i);
        assert_eq!((hits[40], hits[41]), (16, 9000 + i as u64 * 16));
    }
    assert_eq!(block.step(Gather, 0)[40], 0);
    // Swap removal moves different IDs in the address cell and flat list.
    // Reuse an ID and update it in place before consuming its seen bit.
    for i in 0..320 {
        let id = i * 37 % 2112;
        plain.step(Remove, id);
        plain.serial = 12000 + i as u64;
        plain.step(Add, id);
        plain.serial += 1000;
        plain.step(Add, id);
        plain.step(Seen, id);
        let hits = block.step(Gather, id);
        assert_eq!((hits[40], hits[41]), (1, plain.serial));
    }
    for i in 0..2112 {
        let id = i * 37 % 2112;
        plain.step(Remove, id);
        if i % 17 == 0 {
            plain.step(Refresh, id);
        }
    }
    assert_eq!(plain.step(Refresh, 0)[10], 0);
    block.step(Reset, 0);
}

fn many_pools() {
    for i in 0..320 {
        let mut t = Input::new(i, 10, 128);
        t.step(Write, i as i32);
        t.d.width *= 4;
        t.d.format = 1;
        t.step(Add, i as i32);
    }
    assert_eq!(Input::new(0, 1, 1).step(Refresh, 0)[10], 320);
    for i in (0..320).step_by(2) {
        Input::new(i, 10, 128).step(Drop, i as i32);
    }
    let t = Input::new(0, 10, 128);
    t.step(Drain, 0);
    assert_eq!(t.step(Refresh, 0)[10], 160);
    for i in 0..320 {
        let state = Input::new(i, 10, 128).step(Probe, i as i32);
        assert_eq!(state[9], (i & 1) as u64);
    }
    t.step(Reset, 0);
}

fn geometry() {
    let mut valid = 0;
    let mut outside = 0;
    let mut rejected = 0;
    for i in 0..2048 {
        // Values 100+b encode a compressed format with b bytes per block.
        let (a, b) = [
            (108, 8),
            (8, 108),
            (116, 16),
            (16, 116),
            (1, 4),
            (4, 1),
            (8, 16),
            (4, 4),
            (108, 116),
            (0, 4),
            (3, 4),
            (254, 4),
            (132, 32),
            (116, 8),
            (2, 4),
            (16, 1),
        ][i % 16];
        let width = 64 + (i % 37) * 4;
        let scale = |f: usize| {
            if f >= 100 {
                width * 4 - i % 3
            } else {
                width * 16 / f.max(1)
            }
        };
        let level = (i / 16) % 5;
        let offset = (i / 80) % 6;
        let mut args = [
            scale(a),
            111,
            6,
            a,
            scale(b),
            91,
            6,
            b,
            level,
            offset,
            offset,
            if i % 3 == 0 { 1 << 30 } else { 20 },
            17,
            level,
            offset,
            offset,
        ];
        match (i / 16) % 11 {
            1 => args[8] = 6,
            2 => args[9] = 9000,
            3 => args[11] = 0,
            4 => args[4] += 1,
            5 => args[15] = 8000,
            6 => args[12] = 1 << 30,
            _ => (),
        }
        let (mut pin, mut port) = ([0; 15], [0; 15]);
        unsafe {
            pin_geometry(&args, &mut pin);
            port_geometry(&args, &mut port);
        }
        assert_eq!(pin, port, "geometry {args:?}");
        match (port[0], port[14]) {
            (0, _) => rejected += 1,
            (_, 0) => outside += 1,
            _ => valid += 1,
        }
    }
    assert!(valid >= 200 && outside >= 200 && rejected >= 200);
}

fn main() {
    geometry();
    classification();
    pairing();
    writer_lifecycle();
    rings_and_overflow();
    many_pools();
    println!(
        "Metal aliases matched 2048 copy regions, 304 format sweeps, 320 compressed pairs, 320 writer lifecycles, 2112 ring IDs and 320 pools"
    );
}
