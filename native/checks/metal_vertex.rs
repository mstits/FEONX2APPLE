// SPDX-License-Identifier: MIT
//! CPU differential for vertex fetch. Compare words, including NaN payloads,
//! missing channels and sentinels at the edges of a destination.
#[cfg(vertex_port)]
#[path = "../metal_helpers.rs"]
mod metal_helpers;
#[cfg(vertex_port)]
#[path = "../metal_vertex.rs"]
mod metal_vertex;

use std::{
    env,
    hint::black_box,
    io::{self, Write},
    path::Path,
    process::Command,
    ptr,
    time::Instant,
};

#[repr(C)]
struct State {
    attrs: [u32; 32],
    streams: [[u32; 2]; 16],
    buffers: [[u64; 2]; 16],
    restart: [u32; 2],
    len: i32,
}

unsafe extern "C" {
    fn vfmt(f: i32) -> usize;
    fn vfmt_for_ct(metal: usize, ct: i32, f: i32) -> usize;
    fn vattr_bytes(f: i32) -> i32;
    fn vconv_ncomp(f: i32) -> i32;
    fn vconv_size(f: i32) -> i32;
    fn vconv_i2f(f: i32, b: *mut i32, s: *mut i32) -> i32;
    fn vconv_int(f: i32, b: *mut i32, s: *mut i32) -> i32;
    fn vconv_fill(f: i32, p: u64, stride: u32, count: u64, d: *mut f32);
    fn vconv_elem(f: i32, p: *const u8, d: *mut f32);
    fn vk_sig(p: u64, n: u64) -> u64;
    fn test_keep(data: *mut u8, slot: u32, serial: u32, mode: i32, out: *mut u64);
    fn test_release();
    fn test_state() -> *mut State;
    fn test_inputs(inputs: *const [u8; 6], n: i32, rep: i32);
    fn test_note() -> i32;
    fn test_route(f: i32, flags: i32, key: i32) -> i32;
    fn test_draw(dw: *const u32, di: *const u32, absent: i32, out: *mut u64, layout: *mut u64);
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 9) as u32
    }
}

fn metadata(out: &mut impl Write) {
    for f in -2..259 {
        let mut fields = [0; 10];
        unsafe {
            fields[0] = vfmt(f) as i32;
            fields[1] = vattr_bytes(f);
            fields[2] = vconv_ncomp(f);
            fields[3] = vconv_size(f);
            let (mut b, mut s) = (-34, -56);
            fields[4] = vconv_i2f(f, &mut b, &mut s);
            fields[5] = b;
            fields[6] = s;
            fields[7] = vconv_int(f, &mut b, &mut s);
            fields[8] = b;
            fields[9] = s;
        }
        for x in fields {
            out.write_all(&x.to_le_bytes()).unwrap();
        }
        for ct in 0..4 {
            for m in 0..60 {
                let value = unsafe { vfmt_for_ct(m, ct, f) };
                out.write_all(&[value as u8, unsafe { test_note() } as u8])
                    .unwrap();
            }
            for mask in 0..8 {
                let mut inputs = [[255; 6]; 32];
                inputs[0][1] = ct as u8;
                inputs[0][2] = 0;
                for i in 0..3 {
                    if mask >> i & 1 != 0 {
                        inputs[0][3 + i] = 15 + i as u8;
                    }
                }
                unsafe { test_inputs(inputs.as_ptr(), 1, 0) };
                for flags in 0..4 {
                    let v = unsafe { test_route(f, flags, mask & 1) };
                    out.write_all(&v.to_le_bytes()).unwrap();
                }
            }
        }
    }
}

fn conversion(out: &mut impl Write, rng: &mut Rng) {
    let halves: Vec<_> = (0..=u16::MAX).collect();
    let mut words = vec![[0u32; 4]; halves.len() / 4];
    unsafe {
        vconv_fill(
            0x29,
            halves.as_ptr() as u64,
            8,
            words.len() as u64,
            words.as_mut_ptr().cast(),
        )
    };
    for word in words.into_iter().flatten() {
        out.write_all(&word.to_le_bytes()).unwrap();
    }
    for round in 0..256 {
        let bytes: [u8; 2048] = std::array::from_fn(|_| rng.next() as u8);
        let p = unsafe { bytes.as_ptr().add(round % 16) };
        for f in 0..=255 {
            let stride = if round % 6 == 0 { 0 } else { rng.next() % 40 };
            let n = 1 + round % 19;
            let mut dst = [[u32::MAX; 4]; 21];
            unsafe { vconv_fill(f, p as u64, stride, n as u64, dst[1].as_mut_ptr().cast()) };
            assert_eq!(dst[0], [u32::MAX; 4]);
            assert_eq!(dst[n + 1], [u32::MAX; 4]);
            for (i, row) in dst[1..=n].iter().enumerate() {
                let mut elem = [11u32; 4];
                unsafe { vconv_elem(f, p.add(i * stride as usize), elem.as_mut_ptr().cast()) };
                assert_eq!(*row, elem, "fmt {f} row {i}");
                for x in row {
                    out.write_all(&x.to_le_bytes()).unwrap();
                }
            }
        }
        for n in [round, round * 7, round % 10, 2048 - round % 16] {
            let sig = unsafe { vk_sig(p as u64, n as u64) };
            out.write_all(&sig.to_le_bytes()).unwrap();
        }
    }
}

fn layouts(out: &mut impl Write, rng: &mut Rng) {
    for round in 0..512 {
        let marker = rng.next() % 8;
        let mut indices: [u32; 64] = std::array::from_fn(|_| rng.next() % 64);
        if round % 7 == 0 {
            indices.fill(marker)
        }
        let mut inputs = [[255u8; 6]; 32];
        let state = unsafe { &mut *test_state() };
        state.len = if round % 7 == 0 { round % 32 } else { 32 };
        state.restart = [(round % 2) as u32, marker];
        for (i, a) in state.attrs.iter_mut().enumerate() {
            inputs[i][2] = if round % 5 == 0 {
                rng.next() as u8
            } else {
                i as u8
            };
            let st = if round % 7 == 0 {
                rng.next() % 32
            } else {
                i as u32 % 16
            };
            let offset = if round % 9 == 0 {
                0x7ffff
            } else {
                rng.next() % 256
            };
            *a = st << 27
                | offset << 8
                | if round % 3 == 0 {
                    rng.next() & 255
                } else {
                    1 + rng.next() % 48
                };
        }
        for i in 0..16 {
            let stride = if i % 7 == 0 {
                0
            } else if i % 13 == 0 {
                u32::MAX
            } else {
                rng.next() % 128
            };
            state.streams[i] = [stride, if i % 3 == 0 { 1 + rng.next() % 5 } else { 0 }];
            let addr = match i {
                4 => 0,
                11 => u64::MAX - 2,
                _ => 0x10000 + (i as u64) * 4096 + u64::from(rng.next() % 16),
            };
            state.buffers[i] = [addr, u64::from(rng.next() % 4096)];
        }
        unsafe { test_inputs(inputs.as_ptr(), 32, round & 1) };
        #[repr(align(8))]
        struct Words<const N: usize>([u32; N]);
        let draw = &mut Words([0u32; 12]).0;
        draw[1] = rng.next() % 64;
        draw[2] = rng.next() % 80;
        draw[3] = rng.next() % 20;
        draw[4] = rng.next() % 10;
        if round % 17 == 0 {
            draw[6] = 1;
        }
        if round % 19 == 0 {
            draw[4] = u32::MAX;
        }
        let indexed = &mut Words([0u32; 14]).0;
        indexed[1] = (round % 3) as u32;
        indexed[2] = 64;
        indexed[3] = if round % 5 == 0 { u32::MAX } else { 7 };
        indexed[4] = draw[4];
        indexed[5] = draw[3];
        let addr = indices.as_ptr() as usize;
        indexed[6] = addr as u32;
        indexed[7] = (addr >> 32) as u32;
        if round % 21 == 0 {
            indexed[10] = 1;
        }
        for (dw, di) in [
            (draw.as_ptr(), ptr::null()),
            (ptr::null(), indexed.as_ptr()),
            (ptr::null(), ptr::null()),
        ] {
            let mut data = [0u64; 88];
            let mut pull = [0u64; 48];
            unsafe {
                test_draw(
                    dw,
                    di,
                    i32::from(round % 11 == 0),
                    data.as_mut_ptr(),
                    pull.as_mut_ptr(),
                )
            }
            for x in data.into_iter().chain(pull) {
                out.write_all(&x.to_le_bytes()).unwrap();
            }
            out.write_all(&unsafe { test_note() }.to_le_bytes())
                .unwrap();
        }
    }
}

fn cache(out: &mut impl Write, rng: &mut Rng) {
    // Synthetic pages, enough distinct keys for multiple sweep batches.
    let mut storage = vec![0u8; 1024 * 321];
    let p = storage.as_mut_ptr();
    let base = unsafe { p.add(p.align_offset(256)) };
    let mut visit = |slot: u32, serial: u32, mode: i32| {
        let mut result = [0u64; 16];
        unsafe { test_keep(base, slot, serial, mode, result.as_mut_ptr()) };
        for x in result {
            out.write_all(&x.to_le_bytes()).unwrap();
        }
        result
    };
    for serial in [1, 2, 2, 3] {
        for slot in 0..320 {
            visit(slot, serial, 0);
        }
    }
    for slot in 0..320 {
        let off = if slot % 2 == 0 {
            4
        } else {
            4 + 4 * if slot % 3 == 0 { 27 } else { 200 } - 1
        };
        unsafe { *base.add(slot as usize * 1024 + off) ^= 1 };
        visit(slot, 4, if slot % 5 == 0 { 4 } else { 0 });
    }
    for slot in 0..320 {
        visit(slot, 37, 0);
    }
    for round in 0..1024 {
        let slot = rng.next() % 320;
        let mode = match round % 71 {
            0 => 64,
            1 => 16,
            2 => 8,
            3 => 4,
            4 => 1,
            5 => 2,
            _ => 0,
        };
        visit(slot, 38 + round / 4, mode);
    }
    let stats = visit(0, 295, 0);
    assert!(stats[8..14].iter().all(|&n| n > 0));
    let swept = visit(0, 1000, 0);
    assert!((64..=65).contains(&swept[5]) && swept[14] > 0);
    visit(0, 1064, 32);
    unsafe { test_release() };
}

fn sample(pair: u64) {
    let mut rng = Rng(pair + 0xa73e96124db0ee11);
    let bytes: Vec<u8> = (0..=131072).map(|_| rng.next() as u8).collect();
    let mut dest = vec![[0u32; 4]; 4096];
    let mut sum = 0u64;
    let start = Instant::now();
    for _ in 0..8 {
        for f in [
            3, 4, 5, 0x11, 0x29, 0x27, 0x2c, 0x2d, 0x5d, 0x62, 0x68, 0x25, 0x69, 0x3f,
        ] {
            let count = 2048 + rng.next() % 2048;
            unsafe {
                vconv_fill(
                    f,
                    bytes.as_ptr() as u64,
                    16 + rng.next() % 16,
                    u64::from(count),
                    dest.as_mut_ptr().cast(),
                )
            };
            sum += u64::from(black_box(&dest)[count as usize - 1][0]);
        }
    }
    println!("{} {sum}", start.elapsed().as_nanos());
}

fn bench(path: &Path) {
    let mut times = [Vec::new(), Vec::new()];
    for pair in 0..200 {
        let mut sums = [0u64; 2];
        for side in [pair % 2, 1 - pair % 2] {
            let cmd = Command::new(path.join(["reference", "port"][side]))
                .arg(pair.to_string())
                .output()
                .unwrap();
            assert!(cmd.status.success());
            let text = std::str::from_utf8(&cmd.stdout).unwrap();
            let (t, s) = text.trim().split_once(' ').unwrap();
            times[side].push(t.parse::<u64>().unwrap());
            sums[side] = s.parse().unwrap();
        }
        assert_eq!(sums[0], sums[1]);
    }
    let [pin, rust] = times.map(|mut t| {
        t.sort_unstable();
        (t[99] + t[100]) as f64 / 2e6
    });
    println!(
        "Vertex conversion median over 200 paired runs, pinned {pin:.3} ms and Rust {rust:.3} ms"
    );
}

fn main() {
    if let Some(argument) = env::args().nth(1) {
        if argument == "--bench" {
            bench(Path::new(&env::args().nth(2).unwrap()));
        } else {
            sample(argument.parse().unwrap());
        }
        return;
    }
    let mut out = io::BufWriter::new(io::stdout().lock());
    let mut rng = Rng(0x3bdef8737160aaaa);
    metadata(&mut out);
    conversion(&mut out, &mut rng);
    layouts(&mut out, &mut rng);
    cache(&mut out, &mut rng);
}
