// SPDX-License-Identifier: MIT
//! Synthetic I420 frames exercised through both versions of the Mac host ABI.
use std::{ptr, time::Instant};
const RUNS: usize = 200;

// libvpx vpx_image.h, ABI version 5, on arm64 macOS.
#[repr(C)]
#[derive(Default)]
struct Image {
    format: u32,
    cs: u32,
    range: u32,
    w: u32,
    h: u32,
    depth: u32,
    width: u32,
    height: u32,
    render: [u32; 2],
    subsample: [u32; 2],
    planes: [*const u8; 4],
    stride: [i32; 4],
    bps: i32,
    user: *mut u8,
    data: *mut u8,
    owned: i32,
    allocated: i32,
    fb: *mut u8,
}
#[repr(C)]
struct Picture {
    planes: [*const u8; 3],
    stride: [i32; 3],
    width: u32,
    height: u32,
    full: i32,
    bt709: i32,
}
const _: () = assert!(size_of::<Image>() == 136 && size_of::<Picture>() == 56);
unsafe extern "C" {
    fn ref_nv12(im: &Image, dst: *mut u8, w: i32, h: i32);
    fn ref_rgba(im: &Image, dst: *mut u8, w: i32, h: i32);
    fn md_nv12(im: &Image, dst: *mut u8, w: i32, h: i32);
    fn md_rgba(im: &Image, dst: *mut u8, w: i32, h: i32);
    fn feo_video_nv12(pic: &Picture, dst: *mut u8, uv: *mut u8, w: i32, h: i32);
    fn feo_video_rgba(pic: &Picture, dst: *mut u8, w: i32, h: i32, pitch: usize);
}

struct Rng(u32);
impl Rng {
    fn next(&mut self) -> usize {
        self.0 = self.0.wrapping_mul(1664525).wrapping_add(1013904223);
        self.0 as usize
    }
}
struct Frame {
    im: Image,
    data: [Vec<u8>; 3],
}
impl Frame {
    fn new(rng: &mut Rng, w: usize, h: usize, pad: usize) -> Self {
        let mut im = Image {
            format: 0x102,
            width: w as u32,
            height: h as u32,
            ..Image::default()
        };
        let data = std::array::from_fn(|i| {
            let divisor = if i == 0 { 1 } else { 2 };
            let pitch = w.div_ceil(divisor) + pad;
            let len = pitch * h.div_ceil(divisor);
            let bytes: Vec<u8> = (0..len).map(|_| (rng.next() >> 24) as u8).collect();
            im.stride[i] = pitch as i32;
            im.planes[i] = bytes.as_ptr();
            bytes
        });
        Self { im, data }
    }
    fn picture(&self, h: usize) -> Picture {
        Picture {
            planes: self.im.planes[..3].try_into().unwrap(),
            stride: self.im.stride[..3].try_into().unwrap(),
            width: self.im.width,
            height: self.im.height,
            full: self.im.range as i32,
            bt709: i32::from(self.im.cs == 2 || (self.im.cs == 0 && h >= 720)),
        }
    }
    fn row(&self, i: usize, y: usize) -> &[u8] {
        let p = self.im.stride[i] as usize;
        &self.data[i][p * y..p * (y + 1)]
    }
    // Odd dimensions expose a partial-pair overrun in the pinned reference.
    // Model complete pairs only and neutralize all uncovered output bytes.
    fn odd_nv12(&self, out: &mut [u8], w: usize, h: usize) {
        let (sw, sh) = (self.im.width as usize, self.im.height as usize);
        let (luma, uv) = out.split_at_mut(w * h);
        luma.fill(16);
        uv[..w * h / 2].fill(128);
        for y in 0..h.min(sh) {
            let width = w.min(sw);
            luma[y * w..y * w + width].copy_from_slice(&self.row(0, y)[..width]);
        }
        for y in 0..(h / 2).min(sh.div_ceil(2)) {
            for x in 0..(w / 2).min(sw.div_ceil(2)) {
                uv[y * w + 2 * x] = self.row(1, y)[x];
                uv[y * w + 2 * x + 1] = self.row(2, y)[x];
            }
        }
    }
}

fn trial(rng: &mut Rng, n: usize, full: u32, cs: u32) {
    let (mut sw, mut sh) = (1 + rng.next() % 179, 1 + rng.next() % 129);
    let w = if n < 36 { n + 1 } else { 1 + rng.next() % 225 };
    let h = if n % 20 == 0 {
        720
    } else {
        1 + rng.next() % 157
    };
    if n % 5 == 0 {
        (sw, sh) = (w, h);
    }
    let mut frame = Frame::new(rng, sw, sh, n % 17);
    frame.im.cs = cs;
    frame.im.range = full;
    let pic = frame.picture(h);
    let pitch = w * 4 + n % 41;
    let size = pitch * h + 64;
    let mut expected = vec![0x42; size];
    let mut actual = expected.clone();
    let mut strided = expected.clone();
    let (wi, hi) = (w as i32, h as i32);
    // SAFETY: the frame owns all source rows, and the three non-aliasing
    // outputs are sized for the padded RGBA case plus a trailing guard.
    unsafe {
        ref_rgba(&frame.im, expected.as_mut_ptr(), wi, hi);
        md_rgba(&frame.im, actual.as_mut_ptr(), wi, hi);
        feo_video_rgba(&pic, strided.as_mut_ptr(), wi, hi, pitch);
    }
    assert!(actual == expected, "RGBA {w}x{h} trial {n}");
    for y in 0..h {
        let row = &strided[y * pitch..(y + 1) * pitch];
        assert_eq!(&row[..w * 4], &expected[y * w * 4..(y + 1) * w * 4]);
        assert!(row[w * 4..].iter().all(|&b| b == 0x42));
    }
    assert!(strided[pitch * h..].iter().all(|&b| b == 0x42));
    expected.fill(0x42);
    actual.fill(0x42);
    strided.fill(0x42);
    if w % 2 == 0 && h % 2 == 0 {
        unsafe {
            ref_nv12(&frame.im, expected.as_mut_ptr(), wi, hi);
        }
    } else {
        frame.odd_nv12(&mut expected, w, h);
    }
    let (luma, uv) = strided.split_at_mut(w * h);
    unsafe {
        md_nv12(&frame.im, actual.as_mut_ptr(), wi, hi);
        feo_video_nv12(&pic, luma.as_mut_ptr(), uv[16..].as_mut_ptr(), wi, hi);
    }
    assert!(actual == expected, "NV12 {w}x{h} trial {n}");
    assert_eq!(luma, &expected[..w * h]);
    assert!(uv[..16].iter().all(|&b| b == 0x42));
    assert_eq!(&uv[16..], &expected[w * h..size - 16]);
}

fn edges(rng: &mut Rng) {
    let frame = Frame::new(rng, 31, 5, 4);
    let mut pic = frame.picture(5);
    let mut rgba = [0u8; 31 * 5 * 4];
    let mut flipped = rgba;
    let mut uv = [0x42; 31 * 5 / 2 + 2];
    let mut y = [0; 31 * 5];
    // SAFETY: walk the same allocations backwards from each last row.
    unsafe {
        md_rgba(&frame.im, rgba.as_mut_ptr(), 31, 5);
        for j in 0..3 {
            pic.planes[j] = frame.row(j, if j == 0 { 4 } else { 2 }).as_ptr();
            pic.stride[j] *= -1;
        }
        feo_video_nv12(&pic, y.as_mut_ptr(), uv.as_mut_ptr(), 31, 5);
        feo_video_rgba(&pic, flipped.as_mut_ptr(), 31, 5, 31 * 4);
        assert_eq!(uv[31 * 5 / 2..], [0x42; 2]);
        for j in 0..5 {
            assert_eq!(&y[j * 31..(j + 1) * 31], &frame.row(0, 4 - j)[..31]);
        }
        assert_eq!(&flipped[..31 * 4], &rgba[31 * 4 * 4..]);
        for invalid in 0..2 {
            if invalid == 0 {
                pic.stride[1] = 8;
            } else {
                pic.stride[1] = -20;
                pic.planes[1] = ptr::null();
            }
            flipped.fill(0x42);
            feo_video_rgba(&pic, flipped.as_mut_ptr(), 31, 5, 31 * 4);
            assert_eq!(flipped, [0x42; 31 * 5 * 4]);
        }
    }
}

fn benchmark(rng: &mut Rng, rgba: bool, pad: usize) {
    let frame = Frame::new(rng, 1920, 1080, pad);
    let len = if rgba {
        1920 * 1080 * 4
    } else {
        1920 * 1080 * 3 / 2
    };
    let mut output = [vec![0; len], vec![0; len]];
    let mut ns = [[0u128; RUNS]; 2];
    let convert: [unsafe extern "C" fn(&Image, *mut u8, i32, i32); 2] = if rgba {
        [ref_rgba, md_rgba]
    } else {
        [ref_nv12, md_nv12]
    };
    for n in 0..RUNS {
        for j in 0..2 {
            let r = j ^ (n & 1);
            let start = Instant::now();
            unsafe {
                convert[r](&frame.im, output[r].as_mut_ptr(), 1920, 1080);
            }
            ns[r][n] = start.elapsed().as_nanos();
        }
    }
    assert!(output[0] == output[1]);
    let [c, rust] = ns.map(|mut series| {
        series.sort_unstable();
        series[RUNS / 2] as f64 / 1000.0
    });
    let fmt = if rgba { "RGBA" } else { "NV12" };
    println!(
        "1080p {fmt}, padding {pad}, {RUNS} alternating pairs, median us/frame C {c:.2} Rust {rust:.2}"
    );
}

fn main() {
    let mut rng = Rng(197);
    edges(&mut rng);
    for full in 0..2 {
        for cs in 0..3 {
            for n in 0..RUNS {
                trial(&mut rng, n, full, cs);
            }
        }
    }
    println!("1200 YUV conversion and row-padding trials passed");
    benchmark(&mut rng, true, 32);
    benchmark(&mut rng, false, 32);
    benchmark(&mut rng, false, 0);
}
