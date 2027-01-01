// The fixture runs the same command through the pin and the installed Rust
// callbacks. Compare the ordered selector arguments, errors and copy counts.
#[path = "../vk_format.rs"]
mod vk_format;
#[path = "../vk_transfer.rs"]
mod vk_transfer;

use std::{ffi::c_void, fmt::Debug};

const BLIT: u32 = 0;
const RESOLVE: u32 = 1;
const UPLOAD: u32 = 2;
const READBACK: u32 = 3;
const FORMATS: &[u32] = &[
    37,
    44,
    13,
    14,
    41,
    42,
    98,
    99,
    100,
    124,
    125,
    126,
    127,
    129,
    130,
    131,
    135,
    147,
    157,
    165,
    175,
    183,
    1,
    3,
    5,
    7,
    1_000_340_000,
    1_000_340_001,
];

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Shape {
    format: u32,
    kind: u32,
    extent: [u32; 3],
    mips: u32,
    layers: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Trial {
    a: Shape,
    b: Shape,
    op: u32,
    filter: u32,
    failures: u32,
    count: u32,
    offset: u64,
    length: u64,
    maximum: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct Layers {
    aspect: u32,
    level: u32,
    base: u32,
    count: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct Blit {
    src: Layers,
    from: [[i32; 3]; 2],
    dst: Layers,
    to: [[i32; 3]; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct Resolve {
    src: Layers,
    from: [i32; 3],
    dst: Layers,
    to: [i32; 3],
    size: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct CopyRegion {
    offset: u64,
    row_length: u32,
    image_height: u32,
    layers: Layers,
    origin: [i32; 3],
    size: [u32; 3],
}

unsafe extern "C" {
    fn transfer_trial(
        t: &Trial,
        regions: *const c_void,
        installed: i32,
        out: *mut u64,
        space: usize,
    ) -> usize;
}

#[derive(Default)]
struct Suite {
    cases: [usize; 4],
    events: [usize; 18],
    variants: [usize; 6],
}

fn record<T>(t: &Trial, regions: &[T], installed: bool, out: &mut [u64]) -> usize {
    assert!(regions.len() <= 8 && regions.len() == t.count as usize);
    assert_eq!(size_of::<T>(), [80, 68, 56, 56][t.op as usize]);
    unsafe {
        transfer_trial(
            t,
            regions.as_ptr().cast(),
            i32::from(installed),
            out.as_mut_ptr(),
            out.len(),
        )
    }
}

impl Suite {
    fn compare<T: Debug>(&mut self, mut t: Trial, regions: &[T]) {
        t.count = regions.len() as u32;
        let mut pin = [0; 1024];
        let mut port = [0; 1024];
        let n = record(&t, regions, false, &mut pin);
        let m = record(&t, regions, true, &mut port);
        assert_eq!(&pin[..n], &port[..m], "{t:?} {regions:?}");
        self.cases[t.op as usize] += 1;
        let mut remaining = &port[..m];
        while !remaining.is_empty() {
            let (event, rest) = remaining[1..].split_at(remaining[0] as usize);
            let code = event[0] as usize;
            self.events[code] += 1;
            if code == 2 {
                self.variants[event[event.len() - 2] as usize] += 1;
            }
            remaining = rest;
        }
    }
}

fn trial(format: u32, i: u32) -> Trial {
    let image = Shape {
        format,
        kind: 1,
        extent: [256 + (i * 17) % 211, 144 + (i * 7) % 157, 1],
        mips: 6,
        layers: 6,
    };
    Trial {
        a: image,
        b: image,
        op: BLIT,
        filter: i % 2,
        count: 0,
        failures: match i % 43 {
            0 => 1,  // source view
            1 => 2,  // temporary resolve surface
            2 => 4,  // staging buffer
            3 => 8,  // compute pipeline
            4 => 16, // missing source texture
            5 => 32, // missing destination texture
            6 => 64, // unbound buffer
            _ => 0,
        },
        offset: u64::from(i) * 17,
        length: 1 << 28,
        maximum: 1 << 27,
    }
}

fn layers(format: u32, i: u32) -> Layers {
    let aspect = match format {
        124..=126 => 2,
        127 => 4,
        129 | 130 => [2, 4, 6][i as usize % 3],
        _ => 1,
    };
    Layers {
        aspect,
        level: i % 3,
        base: (i / 3) % 3,
        count: i % 4 + 1,
    }
}

fn images(suite: &mut Suite, format: u32, i: u32) {
    let mut t = trial(format, i);
    let src = layers(format, i);
    let dst = Layers {
        base: 2 - src.base,
        ..src
    };
    if i % 7 == 1 {
        t.b.format = match format {
            13 | 41 | 98 => 14,
            14 | 42 | 99 => 13,
            _ => 37,
        };
    }
    if i % 13 == 6 {
        t.a.kind = 2;
        t.a.extent[2] = 16;
        t.b = t.a;
    }
    if i % 17 == 7 {
        t.b.kind = 0;
    }
    let direct = Blit {
        src,
        from: [[1, 2, 0], [17, 10, 1]],
        dst,
        to: [[3, 4, 0], [19, 12, 1]],
    };
    let mut scaled = Blit {
        from: [[3, 4, 0], [21, 17, 1]],
        to: [[2, 1, 0], [39, 25, 1]],
        dst: Layers {
            level: (src.level + 1) % 3,
            ..dst
        },
        ..direct
    };
    for axis in 0..2 {
        if i & (2 << axis) != 0 {
            flip(&mut scaled.to, axis);
        }
        if i & (8 << axis) != 0 {
            flip(&mut scaled.from, axis);
        }
    }
    let mut other = direct;
    match i % 11 {
        0 => other.src.level = 32,
        1 => other.dst.base = u32::MAX,
        2 => other.to[0][1] = -1,
        3 => other.from[1][0] = i32::MAX,
        4 => other.dst.count = 0,
        5 => other.dst.count += 1,
        6 => other.src.aspect ^= 4,
        7 => other.to[1][1] = other.to[0][1],
        8 => other.src.base = 6,
        9 => other.from[1][2] = 0,
        _ => other.to.swap(0, 1),
    }
    let blits = [direct, scaled, other];
    suite.compare(t, &blits);
    if i == 0 {
        suite.compare(t, &blits[..0]);
    }

    t.op = RESOLVE;
    let full = Resolve {
        src,
        dst,
        from: [0; 3],
        to: [0; 3],
        size: [t.a.extent[0] >> src.level, t.a.extent[1] >> src.level, 1],
    };
    let partial = Resolve {
        from: [4, 1, 0],
        to: [1, 2, 0],
        size: [17 + i % 11, 5 + i % 17, 1],
        ..full
    };
    let mut bad = partial;
    match i % 10 {
        0 => bad.size[0] = 0,
        1 => bad.size[1] = u32::MAX,
        2 => bad.size[2] = 2,
        3 => bad.to[2] = 1,
        4 => bad.from[1] = -1,
        5 => bad.src.level = u32::MAX,
        6 => bad.src.count = 0,
        7 => bad.dst.aspect ^= 2,
        8 => bad.dst.count = 12,
        _ => bad.to[0] = full.size[0] as i32,
    }
    let resolves = [full, partial, bad];
    suite.compare(t, &resolves);
    if i == 0 {
        suite.compare(t, &resolves[..0]);
    }
}

fn flip([a, b]: &mut [[i32; 3]; 2], axis: usize) {
    std::mem::swap(&mut a[axis], &mut b[axis]);
}

fn buffers(suite: &mut Suite, format: u32, i: u32) {
    let mut t = trial(format, i);
    let mut sub = layers(format, i);
    if i % 3 == 1 {
        t.a.kind = 2;
        t.a.extent[2] = 32;
        sub.base = 0;
        sub.count = 1;
    } else if i % 3 == 2 {
        t.a.layers = 1;
        sub.base = 0;
        sub.count = 1;
    }
    t.b = t.a;
    let tight = CopyRegion {
        offset: u64::from(i * 5),
        row_length: 0,
        image_height: 0,
        layers: sub,
        origin: [2, 3, 1],
        size: [9 + i % 37, 2 + i % 19, 1 + i % 6],
    };
    let padded = CopyRegion {
        offset: 129,
        row_length: 101 + i,
        image_height: 71 + i,
        ..tight
    };
    let mut other = tight;
    match i % 13 {
        0 => other.origin[0] = -1,
        1 => other.size[0] = 0,
        2 => other.size[1] = t.a.extent[1],
        3 => other.layers.level = u32::MAX,
        4 => other.layers.count = 0,
        5 => other.layers.base = t.a.layers,
        6 => other.origin[2] = -1,
        7 => other.origin[1] = i32::MAX,
        8 => other.size[2] = 0,
        9 => other.offset = t.length + 1,
        10 => t.maximum = 32,
        11 => t.length = t.offset + padded.offset,
        _ => other.layers.aspect = 4,
    }
    for op in [UPLOAD, READBACK] {
        t.op = op;
        let regions = [tight, padded, other];
        suite.compare(t, &regions);
        if i == 0 {
            suite.compare(t, &regions[..0]);
        }
    }
}

fn extremes(suite: &mut Suite) {
    let mut t = trial(3, 7);
    t.maximum = u64::MAX;
    t.length = u64::MAX;
    t.a.extent = [u32::MAX; 3];
    t.b = t.a;
    let mut r = CopyRegion {
        offset: 0,
        row_length: 0,
        image_height: 0,
        layers: layers(3, 0),
        origin: [0; 3],
        size: [u32::MAX, u32::MAX, 1],
    };
    for op in [UPLOAD, READBACK] {
        t.op = op;
        r.layers.count = 1;
        r.size[1] = u32::MAX;
        suite.compare(t, &[r]);
        r.layers.count = 3;
        r.size[1] = 1 << 29;
        suite.compare(t, &[r]);
    }
}

// These wrapped addresses and slice strides are rejected before encoding.
// The unchecked pin is not a valid reference for malformed buffer spans.
fn wrapped_ranges() {
    for op in [UPLOAD, READBACK] {
        for i in 0..256 {
            let mut t = trial(3, i);
            t.failures = 0;
            t.op = op;
            t.offset = u64::from(i + 1);
            t.length = u64::MAX;
            t.count = 1;
            let mut r = CopyRegion {
                offset: 0,
                row_length: 0,
                image_height: 0,
                layers: Layers {
                    count: 3,
                    ..layers(3, 0)
                },
                origin: [0; 3],
                size: [3 + i % 17, 4, 1],
            };
            match i % 3 {
                0 => r.offset = u64::MAX - u64::from(i),
                1 => {
                    r.row_length = u32::MAX - i;
                    r.image_height = u32::MAX;
                }
                _ => {
                    r.row_length = (1 << 31) + i;
                    r.image_height = 1 << 31;
                }
            }
            let mut out = [0; 1024];
            let n = record(&t, &[r], true, &mut out);
            let mut tail = &out[..n];
            while !tail.is_empty() {
                assert!(matches!(tail[1], 13..=15));
                tail = &tail[tail[0] as usize + 1..];
            }
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn test_transfers() {
    let mut suite = Suite::default();
    for &format in FORMATS {
        for i in 0..256 {
            images(&mut suite, format, i);
            buffers(&mut suite, format, i);
        }
    }
    extremes(&mut suite);
    wrapped_ranges();
    assert!(suite.cases.iter().all(|&n| n >= 200));
    assert!(suite.variants.iter().all(|&n| n >= 200));
    for event in [4, 5, 6, 7, 8, 9, 11] {
        assert!(
            suite.events[event] >= 200,
            "insufficient coverage of event {event}"
        );
    }
    println!(
        "Vulkan transfer trials matched {} blits, {} resolves, {} uploads and {} readbacks, including {} converted dispatches",
        suite.cases[0], suite.cases[1], suite.cases[2], suite.cases[3], suite.events[11],
    );
}
