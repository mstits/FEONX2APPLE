// SPDX-License-Identifier: MIT
// Both sides see the exact same pointers, including the final jump back
// into a command list, so the grouped output can be compared byte for byte.
#[allow(dead_code)]
#[path = "../layout.rs"]
mod layout;
include!("../metal_state.rs");

macro_rules! bridge {
    ($targets:ident,$spans:ident,$scan:ident,$plan:ident,$release:ident) => {
        unsafe extern "C" {
            fn $targets(a: *const Targets, b: *const Targets, seed: u32, out: *mut u64);
            fn $spans(
                generation: u64,
                addr: u64,
                end: u64,
                n: i32,
                lo: *const u64,
                hi: *const u64,
                out: *mut u64,
            );
            fn $scan(rt: *const Targets, p: *const u8, seed: i32, out: *mut u64);
            fn $plan(
                rt: *const Targets,
                p: *const u8,
                t: *const Texture,
                policy: i32,
                out: *mut u64,
            ) -> *const u8;
            fn $release();
        }
    };
}
bridge!(pin_targets, pin_spans, pin_scan, pin_plan, pin_release);
bridge!(port_targets, port_spans, port_scan, port_plan, port_release);
unsafe extern "C" {
    fn pin_sig(op: u32, p: *const u8) -> u64;
    fn cpu_ns() -> u64;
    fn pin_bind(op: u32, p: *const u32, out: *mut u64);
    fn port_bind(op: u32, p: *const u32, out: *mut u64);
}

struct Random(u64);
impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn textures() -> [Texture; 12] {
    core::array::from_fn(|i| {
        let mut t = Texture {
            serial: 1 + (i % 8) as u64,
            ..Texture::default()
        };
        t.desc.target = if i == 10 { 2 } else { 1 };
        t.desc.format = if i == 11 { 0x41 } else { 0x25 };
        t.desc.width = 64;
        t.desc.height = 64;
        t.desc.samples = if i == 6 { 8 } else { 1 };
        t.layout.size = if i == 9 { u64::MAX } else { 4096 };
        if i != 7 {
            t.mem = ptr::without_provenance(0x10000 + i * 0x2000);
        }
        if i == 4 {
            t.mem = ptr::without_provenance(0x10008);
        }
        if i == 5 {
            t.mem = ptr::without_provenance(0x110000);
        }
        t
    })
}
fn target(t: &Texture) -> Targets {
    let mut rt = Targets {
        n: 1,
        ..Targets::default()
    };
    rt.color[0] = t;
    rt.active[0] = 1;
    rt.views[0] = View {
        flags: LEVELS | LAYERS,
        levels: 1,
        layers: 1,
        ..View::default()
    };
    rt
}
fn bindings(seed: u32, rng: &mut Random) {
    let mut record: [u32; 34] = core::array::from_fn(|_| rng.next() as u32);
    record[0] = seed % 8;
    let apply = |op, words: &[u32]| {
        let mut x = [0; 64];
        let mut y = [0; 64];
        unsafe {
            pin_bind(op, words.as_ptr(), x.as_mut_ptr());
            port_bind(op, words.as_ptr(), y.as_mut_ptr());
        }
        assert_eq!(x, y, "state bind {op}/{seed}");
    };
    apply(STATE, &record);
    apply(STATE, &record);
    if record[0] == 0 {
        record[2] ^= 0xffff8000;
        apply(STATE, &record);
    }
    for op in 16..=17 {
        record[1] = (seed % 39).wrapping_sub(3);
        apply(op, &record);
        apply(op, &record);
        record[3] ^= 1; // first stream divisor
        apply(op, &record);
        record[2] ^= 1; // first stream stride
        apply(op, &record);
    }
}

fn comparisons(seed: u32, rng: &mut Random, tex: &[Texture; 12]) {
    let mut a = target(&tex[0]);
    a.n = 1 + (rng.next() % 8) as i32;
    for i in 1..a.n as usize {
        let slot = (rng.next() % 12) as usize;
        if slot != 3 {
            a.color[i] = &tex[slot];
        }
        a.active[i] = rng.next() as u8 & 1;
        a.views[i] = a.views[0];
        if seed & 4 == 0 {
            a.views[i].layer = rng.next() as u16 % 4;
        }
        if seed & 2 == 0 {
            a.views[i].flags |= FORMAT;
            a.views[i].format = 0x26;
        }
    }
    if seed & 1 != 0 {
        a.depth = &tex[6];
        a.depth_active = 1;
        a.depth_view = a.views[0];
    }
    let mut b = a;
    match seed % 13 {
        0 => b.n = 1,
        1 => b.depth = ptr::null(),
        2 => b.depth_view.levels = 4,
        3 => b.views[0].layer = 2,
        4 => b.views[0].flags ^= FORMAT,
        5 => b.views[0].flags |= TARGET,
        6 => b.color[0] = &tex[8],
        7 => b.views[0].flags = rng.next() as u8,
        8 => b.views[0].swizzle = [3; 4],
        9 => b.active[0] = 0,
        10 => b.color[0] = &tex[10],
        11 => b.views[0].base = 45,
        _ => {
            a.n = 3;
            a.color[1] = ptr::null();
            a.color[2] = &tex[1];
            b.n = 2;
            b.color[1] = &tex[1];
        }
    }
    for (left, right) in [(&a, &b), (&b, &a)] {
        let mut x = [0; 384];
        let mut y = [0; 384];
        let policy = rng.next() as u32;
        unsafe {
            pin_targets(left, right, policy, x.as_mut_ptr());
            port_targets(left, right, policy, y.as_mut_ptr());
        }
        if let Some(k) = x.iter().zip(y).position(|(&p, q)| p != q) {
            panic!("target {seed} field {k} pinned {} Rust {}", x[k], y[k]);
        }
    }
    let starts: [u64; 9] = core::array::from_fn(|_| rng.next() & 0x7fff_ffff);
    let ends = starts.map(|a| a + 4096);
    for i in 0..32 {
        let addr = match i {
            0 => 0,
            1 => 1,
            2 => u64::MAX - 4,
            3 => starts[8],
            4..=12 => starts[i - 4] + 1,
            _ => (rng.next() % 7) << 28 | (rng.next() & 0xfff),
        };
        let end = addr.wrapping_add(rng.next() & 0xffff);
        let generation = u64::from(seed / 4);
        let mut x = [0; 5];
        let mut y = [0; 5];
        unsafe {
            pin_spans(
                generation,
                addr,
                end,
                a.n,
                starts.as_ptr(),
                ends.as_ptr(),
                x.as_mut_ptr(),
            );
            port_spans(
                generation,
                addr,
                end,
                a.n,
                starts.as_ptr(),
                ends.as_ptr(),
                y.as_mut_ptr(),
            );
        }
        assert_eq!(x, y, "pool cache {seed}/{i}");
    }
    for op in 0..=66 {
        let mut words = [0u64; 9];
        for w in &mut words {
            *w = rng.next();
        }
        if op == STATE && seed & 1 != 0 {
            words[1] &= !0xffff_ffff;
        }
        let p = words.as_ptr().cast::<u8>();
        let rec = Record {
            p,
            h: Header { op, size: 72 },
        };
        assert_eq!(
            rec.signature(),
            unsafe { pin_sig(op, p.add(8)) },
            "signature {op}"
        );
    }
}

#[derive(Default)]
struct Stream(Vec<u64>);
impl Stream {
    fn ptr(&self) -> *const u8 {
        self.0.as_ptr().cast()
    }
    fn push(&mut self, op: u32, args: &[u64]) {
        self.0
            .push(((args.len() as u64 + 1) * 8) << 32 | u64::from(op));
        self.0.extend_from_slice(args);
    }
    fn target(&mut self, rt: &Targets) {
        let words = unsafe {
            core::slice::from_raw_parts(ptr::from_ref(rt).cast(), size_of::<Targets>() / 8)
        };
        self.push(SET_RT, words);
    }
    fn jump_over(&mut self) {
        let pos = self.0.len();
        self.push(JUMP, &[0]);
        self.push(0, &[]);
        // Patch after the vector has stopped growing.
        self.0[pos + 1] = u64::MAX;
    }
    fn link(&mut self) {
        let mut i = 0;
        while i < self.0.len() {
            if self.0[i] as u32 == JUMP && self.0[i + 1] == u64::MAX {
                self.0[i + 1] = self.0.as_ptr().wrapping_add(i + 3).addr() as u64;
            }
            i += (self.0[i] >> 32) as usize / 8;
        }
    }
}
fn scan(rt: &Targets, p: *const u8, seed: i32) {
    let mut x = [0; 4];
    let mut y = [0; 4];
    unsafe {
        pin_scan(rt, p, seed, x.as_mut_ptr());
        port_scan(rt, p, seed, y.as_mut_ptr());
    }
    assert_eq!(x, y, "slice scan {seed}");
}

fn layers(seed: u32, rng: &mut Random, tex: &[Texture; 12]) {
    let mut rt = target(&tex[if seed.is_multiple_of(5) { 10 } else { 0 }]);
    rt.n = 1 + (seed % 4) as i32;
    for (i, t) in tex.iter().enumerate().take(rt.n as usize).skip(1) {
        rt.color[i] = t;
        rt.active[i] = 1;
        rt.views[i] = rt.views[0];
    }
    let mut s = Stream::default();
    for i in 0..16 {
        let mut b = rt;
        let layer = (rng.next() % 64) as u16;
        for v in &mut b.views {
            v.layer = layer;
            if i % 3 == 0 {
                v.flags |= FORMAT;
                v.format = 0x25;
            }
        }
        if i == 10 {
            match seed % 6 {
                0 => b.views[0].layer = 64,
                1 => b.views[0].base += 1,
                2 => b.views[0].target = 1,
                3 => b.views[0].flags ^= LAYERS,
                4 => b.depth = &tex[5],
                _ => b.color[0] = &tex[9],
            }
        }
        if i == 2 {
            s.jump_over();
        }
        if i == 4 {
            s.push(UPDATE, &[3]);
        }
        if i == 6 {
            s.push(BARRIER, &[u64::from(seed & 1)]);
        }
        s.target(&b);
        s.push(DRAW, &[3, 0, 0]);
    }
    s.push(0, &[]);
    s.link();
    scan(&rt, s.ptr(), seed as i32);
}

fn grouped(rt: &Targets, seed: u32, invalid: bool) -> Stream {
    let mut s = Stream::default();
    for i in 0..(4 + seed % 12) * 2 {
        let mut b = *rt;
        b.views[0].layer = (i / 2) as u16;
        b.views[0].base = (i % 2) as u8;
        if b.views[0].base == 0 && seed & 1 != 0 {
            b.views[0].flags &= !LEVELS;
        }
        let bad = invalid && i == 1;
        if bad && seed.is_multiple_of(8) {
            b.views[0].format = 0x29;
            b.views[0].flags |= FORMAT;
        }
        s.target(&b);
        if bad && seed % 8 == 1 {
            s.target(&b);
        }
        if i == 3 && seed & 2 != 0 {
            s.jump_over();
        }
        s.push(
            PROGRAM,
            &[
                ptr::from_ref(rt).addr() as u64,
                if bad && seed % 8 == 2 { 1 } else { 3 },
            ],
        );
        if i & 1 == 0 {
            s.push(SMALL_UBO, &[0x20001, 0]);
            s.push(TEX1, &[0, 1]);
        } else {
            s.push(UBO, &[0x200000001, 0, 0]);
            s.push(TEX, &[0, 1, 0, if bad && seed % 8 == 3 { 2 } else { 1 }]);
        }
        s.push(STATE, &[if bad && seed % 8 == 4 { 1 } else { 2 }]);
        s.push(BARRIER, &[u64::from(bad && seed % 8 == 5)]);
        if seed & 4 == 0 {
            s.push(
                DRAW,
                &[
                    if bad && seed % 8 == 6 { 64 } else { 3 },
                    1,
                    0,
                    0,
                    u64::from(bad && seed % 8 == 7),
                ],
            );
        } else {
            s.push(
                INDEXED,
                &[
                    3,
                    1,
                    0,
                    0,
                    u64::from(bad && seed % 8 == 6),
                    u64::from(bad && seed % 8 == 7),
                ],
            );
        }
    }
    s.push(12, &[5, 6]);
    s.push(0, &[]);
    s.link();
    s
}

fn plan(rt: &Targets, s: &Stream, other: &Texture, policy: i32) -> bool {
    let mut x = [0; 4];
    let mut y = [0; 4];
    unsafe {
        let a = pin_plan(rt, s.ptr(), other, policy, x.as_mut_ptr());
        let b = port_plan(rt, s.ptr(), other, policy, y.as_mut_ptr());
        assert_eq!(x, y, "redirect accounting");
        assert_eq!(a.is_null(), b.is_null());
        if a.is_null() {
            return false;
        }
        let mut used = 0;
        loop {
            assert!(used + 8 <= x[3] as usize);
            let h = a.add(used).cast::<Header>().read_unaligned();
            used += h.size as usize;
            assert!(used <= x[3] as usize);
            if h.op == JUMP {
                break;
            }
        }
        assert_eq!(
            core::slice::from_raw_parts(a, used),
            core::slice::from_raw_parts(b, used)
        );
        scan(rt, b, 15);
    }
    true
}

fn limits(rt: &Targets, other: &Texture) {
    for (segments, ops, levels, accepted) in [
        (3, 3, 3, false),
        (4, 3, 2, true),
        (16, 64, 2, true),
        (16, 65, 2, false),
        (192, 3, 2, true),
        (193, 3, 3, false),
        (17, 2, 17, true),
        (18, 2, 18, false),
        (192, 64, 2, false), // scan exhausted before reaching the terminator
    ] {
        let mut s = Stream::default();
        for i in 0..segments {
            let mut b = *rt;
            b.views[0].base = (i % levels) as u8;
            b.views[0].layer = (i / levels) as u16;
            s.target(&b);
            for _ in 2..ops {
                s.push(12, &[3, 2]);
            }
            s.push(DRAW, &[3, 1, 0]); // short direct draw, no indirect/count fields
        }
        s.push(0, &[]);
        assert_eq!(
            plan(rt, &s, other, 0),
            accepted,
            "{segments} x {ops} / {levels}"
        );
    }
    // The short scanner and the planner accept different subsets of commands.
    // Check all headers in front of a visible layer transition, with jumps
    // tested separately so they never point at a synthetic payload.
    let mut next = *rt;
    next.views[0].layer = 63;
    for op in 0..=66 {
        if matches!(op, JUMP | SET_RT) {
            continue;
        }
        let mut s = Stream::default();
        s.push(op, &[0; 8]);
        s.target(&next);
        s.push(0, &[]);
        scan(rt, s.ptr(), 15);
        let _ = plan(rt, &s, other, 0);
    }
    let mut cycle = Stream::default();
    cycle.target(&next);
    cycle.target(rt);
    cycle.push(JUMP, &[0]);
    let back = cycle.ptr().addr() as u64;
    *cycle.0.last_mut().unwrap() = back;
    scan(rt, cycle.ptr(), 15);
    assert!(!plan(rt, &cycle, other, 0));
    let mut jumps = Stream::default();
    jumps.push(JUMP, &[0]);
    assert!(!plan(rt, &jumps, other, 0));
    scan(rt, jumps.ptr(), 15);
}

fn benchmark(rt: &Targets, tex: &Texture) {
    let mut pairs = [Vec::with_capacity(200), Vec::with_capacity(200)];
    for i in 0..200 {
        let s = grouped(rt, i as u32, false);
        for side in [i % 2, 1 - i % 2] {
            let mut out = [0; 4];
            let run = if side == 0 { pin_plan } else { port_plan };
            unsafe {
                let start = cpu_ns();
                for _ in 0..64 {
                    assert!(!run(rt, s.ptr(), tex, 0, out.as_mut_ptr()).is_null());
                }
                pairs[side].push(cpu_ns() - start);
            }
        }
    }
    let [a, b] = pairs.map(|mut values| {
        values.sort_unstable();
        (values[99] + values[100]) as f64 / 2000.
    });
    println!("200 pairs of 64 level-group plans, median CPU time {a:.2} us pinned, {b:.2} us Rust");
}

fn main() {
    let textures = textures();
    let rt = target(&textures[0]);
    let other = &textures[1];
    for seed in 1..=512 {
        let mut rng = Random(u64::from(seed) * 0x100000001b3);
        comparisons(seed, &mut rng, &textures);
        layers(seed, &mut rng, &textures);
        bindings(seed, &mut rng);
        let s = grouped(&rt, seed, false);
        assert!(plan(&rt, &s, other, 0), "valid {seed}");
        assert!(!plan(&rt, &s, other, 1 << (seed % 4)));
        assert!(
            !plan(&rt, &grouped(&rt, seed, true), other, 0),
            "invalid {seed}"
        );
    }
    limits(&rt, other);
    println!(
        "Metal state, targets, spans, slice scans and grouped buffers matched 512 rounds and boundary cases"
    );
    if std::env::var("FEO_BENCH").as_deref() == Ok("1") {
        benchmark(&rt, other);
    }
    unsafe {
        pin_release();
        port_release();
    }
}
