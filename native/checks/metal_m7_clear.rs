// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Differential tests for Metal replay without a live command queue.
use super::*;

#[repr(C)]
struct Scissor(i32, i32, i32, i32);

unsafe extern "C" {
    fn pin_format(pf: usize, filter: i32) -> u32;
    fn pin_clip(sc: Scissor, w: usize, h: usize, out: *mut Rect) -> i32;
    fn pin_scale(
        c: &Dlss,
        motion: Extent,
        out: Extent,
        iw: usize,
        ih: usize,
        size: &mut Extent,
    ) -> i32;
    fn pin_alpha(
        c: &Dlss,
        col: Extent,
        out: Extent,
        iw: usize,
        ih: usize,
        ow: usize,
        oh: usize,
        p: *mut f32,
    ) -> i32;
    fn pin_split(
        next: *const u8,
        depth: i32,
        ret: *const u8,
        rest: *const u64,
        n: i32,
        min: i32,
    ) -> i32;
    fn pin_threshold(n: i32, bytes: u64) -> i32;
    fn pin_triangle(c: &Clear, kind: i32, v: *mut u32);
    fn pin_chain(p: *const u8) -> *const u8;
    fn pin_candidate(c: &Clear) -> i32;
}

fn texture() -> Texture {
    Texture {
        magic: MAGIC_TEXTURE,
        desc: TexDesc {
            format: 37,
            target: 1,
            width: 2048,
            height: 1024,
            ..Default::default()
        },
        layout: MaybeUninit::uninit(),
        mem: ptr::null(),
        pool: ptr::null(),
        extra: MaybeUninit::uninit(),
        serial: 8,
    }
}

fn clear_test(i: usize, state: u32) {
    let mut t = texture();
    let pool = if i.is_multiple_of(31) { 0 } else { MAGIC_POOL };
    t.pool = &pool;
    let mut v = View::default();
    let mut c = Clear {
        tex: ptr::null(),
        view: MaybeUninit::uninit(),
        has_view: 1,
        uint: (i & 1) as u8,
        r: Region {
            x: 0,
            y: 0,
            z: 0,
            width: 2048,
            height: 1024,
            depth: 1,
        },
        mask: 15,
        values: [state; 4],
    };
    match i % 21 {
        1 => t.magic = 1,
        2 => t.desc.format = 0x31 + (i % 6) as i32,
        3 => t.desc.format = 0x41 + (i % 16) as i32,
        4 => t.desc.target = 2,
        5 => t.desc.samples = 2,
        6 => v.flags = 4,
        7 => {
            v.flags = 1;
            v.level = 1;
        }
        8 => {
            v.flags = 2;
            v.layer = 1;
        }
        9 => c.r.x = -1,
        10 => c.r.z = 2,
        11 => c.r.depth = 0,
        12 => c.r.y = 1,
        13 => {
            v.flags = 7;
            c.has_view = 0;
        }
        14 => v.flags = 3,
        _ => {}
    }
    c.view = MaybeUninit::new(v);
    if i % 21 != 15 {
        c.tex = &t;
    }
    unsafe {
        assert_eq!(c.batch_candidate(), pin_candidate(&c) != 0);
        let edge = [
            0.,
            -0.,
            -0.7,
            0.5,
            1.75,
            2_147_483_520.,
            -2_147_483_648.,
            4_294_967_040.,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
        ];
        c.values = [
            state,
            edge[i % edge.len()].to_bits(),
            state.rotate_left(17),
            !state,
        ];
        for kind in 0..=2 {
            let mut expected = [0; 4];
            pin_triangle(&c, kind, expected.as_mut_ptr());
            assert_eq!(triangle_color(c.values, c.uint != 0, kind), expected);
        }
        c.values = [0, 0, 0, (-0f32).to_bits()];
        assert_eq!(c.zero(), c.uint == 0);
        let x = (i as i32 % 401) - 96;
        let y = (state % 601) as i32 - 124;
        let width = if i.is_multiple_of(23) {
            i32::MAX
        } else {
            state as i32 % 512
        };
        let height = if i.is_multiple_of(37) {
            i32::MIN
        } else {
            (state.rotate_left(7) % 768) as i32
        };
        let w = i % 513;
        let h = (i * 11) % 480;
        let mut rect = Rect::default();
        let ok = pin_clip(Scissor(x, y, width, height), w, h, &mut rect);
        assert_eq!(clip(x, y, width, height, w, h), (ok != 0).then_some(rect));
    }
}

fn scale_test(i: usize, state: u32) {
    let mut c = Dlss {
        ow: (i % 5) as i32 * 240,
        oh: ((i % 7) as i32 + 1) * 128,
        flags: (state >> 3) & 3,
        ..Default::default()
    };
    c.base[COLOR] = [(i % 13) as i32 - 1, (i % 29) as i32];
    c.base[OUTPUT] = [(i % 23) as i32, (i % 17) as i32 - 2];
    c.base[MOTION] = [(i % 37) as i32 - 1, ((i >> 4) % 11) as i32];
    let col = Extent { w: 800, h: 800 };
    let input = Extent {
        w: (state % 1200 + 8) as usize,
        h: 32 + i % 864,
    };
    let output = Extent { w: 1024, h: 768 };
    let motion = Extent {
        w: 512 + i % 601,
        h: 640 + i % 180,
    };
    let mut expected = Extent::default();
    let out_motion = unsafe { pin_scale(&c, motion, output, input.w, input.h, &mut expected) };
    let (size, _) = c.output(output);
    assert_eq!(expected, size);
    assert_eq!(c.output_motion(motion, input, size), out_motion != 0);
    let mut values = [0.; 12];
    let keep = unsafe {
        pin_alpha(
            &c,
            col,
            output,
            input.w,
            input.h,
            size.w,
            size.h,
            values.as_mut_ptr(),
        )
    };
    assert_eq!(
        alpha_params(&c, col, output, input, size),
        (keep != 0).then_some(values)
    );
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CopyRecord {
    op: u32,
    size: u32,
    payload: CopyTexture,
}
fn chain_test(i: usize, state: u32) {
    let mut t = texture();
    t.desc.target = [1, 4, 8, 9][i % 4];
    t.desc.width >>= i % 3;
    if i.is_multiple_of(29) {
        t.desc.flags = (i % 2 + 1) as i32;
    }
    let mut other = texture();
    other.desc = t.desc;
    if i % 16 == 12 {
        other.serial = 7;
    }
    let first = (i % 4) as u8;
    let slice = (state % 16) as u16;
    let level = |lv: u8| {
        MaybeUninit::new(View {
            flags: 3,
            level: lv,
            layer: slice,
            ..Default::default()
        })
    };
    let region = |lv: u8| Region {
        x: 0,
        y: 0,
        z: 0,
        width: (t.desc.width >> lv).max(1) as i32,
        height: (t.desc.height >> lv).max(1) as i32,
        depth: (i & 1) as i32,
    };
    let mut sequence: [CopyRecord; 17] = std::array::from_fn(|index| {
        let lv = first + index as u8;
        CopyRecord {
            op: 36,
            size: size_of::<CopyRecord>() as u32,
            payload: CopyTexture {
                src: &t,
                dst: &other,
                sv: level(lv),
                dv: level(lv + 1),
                has_sv: 1,
                has_dv: 1,
                sr: region(lv),
                dr: region(lv + 1),
                flags: if i & 1 == 0 { 1 } else { 3 },
            },
        }
    });
    let record = &mut sequence[(state % 11) as usize];
    let copy = &mut record.payload;
    match i % 16 {
        0 => record.op = 8,
        1 => record.size = 8,
        2 => copy.src = ptr::null(),
        3 => copy.dr.depth = 2,
        4 => copy.sr.width += 1,
        5 => copy.sr.x = -1,
        6 => copy.dr.z = 1,
        7 => copy.flags = 5,
        8 => copy.has_dv = 0,
        9 => unsafe { copy.sv.assume_init_mut().flags |= 16 },
        10 => unsafe { copy.dv.assume_init_mut().flags |= 4 },
        11 => copy.has_sv = 0,
        _ => {}
    }
    let p = sequence.as_ptr().cast::<u8>();
    unsafe {
        let expected = pin_chain(p);
        let scanned = Chain::scan(p, |tex| !matches!((*tex).desc.flags, 1 | 2));
        assert_eq!(scanned.map_or(p, |(_, _, end)| end), expected);
    }
}

unsafe extern "C" fn ready(_: i32) -> i32 {
    1
}
unsafe extern "C" fn cap() -> i32 {
    2
}
unsafe extern "C" fn target(p: *const Targets) -> i32 {
    unsafe { matches!((*p).n, 1 | 2).into() }
}
fn split_test(i: usize, state: u32) {
    let bytes = (i % 128) as u64 * (1 << 20) + (state % 2) as u64;
    let step = 16 + (state % 1024) as i32;
    assert_eq!(split_threshold(step, bytes), unsafe {
        pin_threshold(step, bytes)
    });
    let tag = |op: u32, len: u32| u64::from(op) | (u64::from(len) << 32);
    let draw = tag(25, 8);
    let end = tag(0, 8);
    let mut seq = [draw; 96];
    seq[95] = end;
    let sub = [tag(26, 8), draw, tag(11, 8), end];
    let addr = sub.as_ptr() as u64;
    let j = (state % 48) as usize;
    match i % 7 {
        0 => {
            seq[j] = tag(3, 16);
            seq[j + 1] = addr;
        }
        1 => {
            seq[j] = tag(1, 16);
            seq[j + 1] = addr;
        }
        2 => {
            seq[j] = tag(8, 248);
            seq[j + 1..j + 31].fill(0);
            seq[j + 1] = (i % 5) as u64;
            seq[j + 2] = addr;
        }
        3 => seq[j] = end,
        4 => {
            seq[j] = tag(
                [9, 10, 27, 31, 34, 36, 38, 51, 54, 55, 60, 61, 63][i % 13],
                8,
            )
        }
        5 => seq[j] = tag(5, 8),
        _ => {}
    }
    let ret = [sub.as_ptr().cast::<u8>(); 16];
    let rest = [addr; 3];
    let handles = rest.as_ptr();
    let next = if i.is_multiple_of(97) {
        ptr::null()
    } else {
        seq.as_ptr().cast()
    };
    let depth = (i % 11) as i32;
    let n = (i % 4) as i32;
    let min = 1 + (state % 100) as i32;
    let api = SplitApi {
        pass: null_mut(),
        skip: null_mut(),
        count: null_mut(),
        ready,
        max: cap,
        matches: target,
        next: &next,
        returns: ret.as_ptr(),
        depth: &depth,
        rest: &handles,
        remaining: &n,
    };
    unsafe {
        assert_eq!(
            api.enough_left(min),
            pin_split(next, depth, ret[0], handles, n, min) != 0
        );
    }
}

pub fn run() {
    for pf in 0..512 {
        for filter in [false, true] {
            let actual = feo_m7_clear_chmask(pf) | ((filterable(pf, || filter) as u32) << 8);
            assert_eq!(actual, unsafe { pin_format(pf, filter.into()) });
        }
    }
    let mut state = 0x4fc58d01u32;
    for i in 0..4096 {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        clear_test(i, state);
        scale_test(i, state);
        chain_test(i, state);
        split_test(i, state);
    }
    println!(
        "Metal replay passed 4,096 pinned rounds per clear, scaler, mip and pass scan plus 1,024 format cases"
    );
}
