//! Compare the Rust decoder to the pinned C implementation.
use super::*;
use std::ffi::CStr;

unsafe extern "C" {
    fn ref_new(control: Handle) -> Handle;
    fn ref_backend(a: Handle) -> Text;
    fn ref_free(a: Handle);
    fn ref_reset(a: Handle);
    fn ref_av1c(packet: *const u8, n: usize, out: *mut u8, w: *mut i32, h: *mut i32) -> i32;
    fn ref_decode(a: Handle, packet: *const u8, n: usize, ts: i64, out: *mut Picture) -> i32;
    fn ref_next(a: Handle, drain: i32, out: *mut Picture) -> i32;
    fn reference_nv12(a: Handle, p: *const Frame, out: *mut Picture) -> i32;
    fn reference_key(packet: *const u8, n: usize) -> i32;
    fn reference_loss(a: Handle);
    fn packet_at(i: i32, n: *mut usize) -> *const u8;
}

fn random(seed: &mut u32) -> u32 {
    *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
    *seed
}

#[test]
fn headers() {
    let mut seed = 0xfc34e;
    let mut valid = 0;
    for round in 0..4096 {
        let len = (random(&mut seed) % 100) as usize;
        let mut packet = if round % 2 == 0 {
            vec![10]
        } else {
            vec![14, 0]
        };
        if round % 3 == 0 {
            packet.push(128 | len as u8);
            packet.push(0);
        } else {
            packet.push(len as u8);
        }
        packet.extend((0..len).map(|_| (random(&mut seed) >> 24) as u8));
        if round % 7 == 0 {
            packet.truncate(round % packet.len());
        }
        if round % 11 == 0 && !packet.is_empty() {
            packet[0] = random(&mut seed) as u8;
        }
        let mut a = [0x77; 4];
        let mut b = a;
        let (mut w, mut h, mut rw, mut rh) = (-1, -1, -1, -1);
        unsafe {
            let rc = mav1_av1c(
                packet.as_ptr(),
                packet.len(),
                a.as_mut_ptr(),
                &mut w,
                &mut h,
            );
            let expected = ref_av1c(
                packet.as_ptr(),
                packet.len(),
                b.as_mut_ptr(),
                &mut rw,
                &mut rh,
            );
            assert_eq!((rc, w, h, a), (expected, rw, rh, b), "round {round}");
            valid += rc;
        }
        packet.splice(0..0, [0x12, 0]);
        packet.extend_from_slice(&[if round % 2 == 0 { 0x32 } else { 0x1a }, 1, round as u8]);
        let key = units(&packet)
            .find(|u| u.kind == 1)
            .map_or(-1, |seq| i32::from(shown_key(seq.bytes, &packet)));
        assert_eq!(key, unsafe { reference_key(packet.as_ptr(), packet.len()) });
    }
    assert!(valid > 256);
    println!("4096 headers ({valid} accepted) and key-frame decisions matched");
}

#[derive(Debug, PartialEq)]
struct Pixels(i32, i32, i32, i32, i64, Vec<u8>);
unsafe fn pixels(p: &Picture) -> Pixels {
    let w = p.width as usize;
    let h = p.height as usize;
    let mut bytes = vec![];
    for (plane, stride, width, height) in [
        (p.y, p.y_stride, w, h),
        (p.uv, p.uv_stride, w.div_ceil(2) * 2, h.div_ceil(2)),
    ] {
        for row in 0..height {
            bytes.extend_from_slice(unsafe {
                slice::from_raw_parts(plane.add(row * stride), width)
            });
        }
    }
    Pixels(p.width, p.height, p.matrix, p.full_range, p.ts, bytes)
}

#[test]
fn conversion() {
    let mut seed = 441;
    let a = unsafe { ref_new(null_mut()) };
    let mut y = vec![];
    let mut uv = vec![];
    for i in 0..256 {
        let w = (random(&mut seed) % 97 + 1) as usize;
        let h = if i % 8 == 0 {
            719 + i % 3
        } else {
            (random(&mut seed) % 61 + 1) as usize
        };
        let stride = w + 3;
        let source: Vec<u16> = (0..3 * h * stride)
            .map(|_| (random(&mut seed) >> 16) as u16)
            .collect();
        let mut header: SequencePrefix = unsafe { std::mem::zeroed() };
        header.matrix = [1, 2, 5, 6, 9, 10, 2][i % 7];
        header.range = (i & 1) as u8;
        let frame = Frame {
            seq: &header,
            width: w as i32,
            height: h as i32,
            layout: (i % 4) as i32,
            depth: [8, 10, 12][i % 3],
            planes: std::array::from_fn(|j| source[j * stride * h..].as_ptr().cast()),
            stride: [(stride * 2) as isize; 2],
            properties: Properties {
                timestamp: i as i64 - 64,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let mut expected: Picture = std::mem::zeroed();
            assert_eq!(reference_nv12(a, &frame, &mut expected), 1);
            let got = nv12(&frame, &mut y, &mut uv).unwrap();
            assert_eq!(got.y_stride, expected.y_stride);
            assert_eq!(got.uv_stride, expected.uv_stride);
            assert_eq!(pixels(&got), pixels(&expected));
        }
    }
    unsafe {
        ref_free(a);
    }
    println!("256 planar conversions matched across four layouts and three depths");
}

struct Pair {
    rust: *mut Decoder,
    reference: Handle,
}
impl Pair {
    fn new(control: Handle) -> Self {
        Self {
            rust: mav1_new(control),
            reference: unsafe { ref_new(control) },
        }
    }
    fn software(&self) -> bool {
        unsafe {
            let backend = CStr::from_ptr(mav1_backend(self.rust));
            assert_eq!(backend, CStr::from_ptr(ref_backend(self.reference)));
            backend == c"dav1d"
        }
    }
    fn collect(
        &self,
        i: i32,
        ts: i64,
        drain: bool,
        actual: &mut Vec<Pixels>,
        expected: &mut Vec<Pixels>,
    ) {
        unsafe {
            let mut len = 0;
            let packet = packet_at(i, &mut len);
            for (is_rust, pictures) in [(true, actual), (false, expected)] {
                let mut out: Picture = std::mem::zeroed();
                let mut status = if is_rust {
                    mav1_decode(self.rust, packet, len, ts, &mut out)
                } else {
                    ref_decode(self.reference, packet, len, ts, &mut out)
                };
                for mode in 0..=i32::from(drain) {
                    if mode == 1 {
                        status = if is_rust {
                            mav1_next(self.rust, 1, &mut out)
                        } else {
                            ref_next(self.reference, 1, &mut out)
                        };
                    }
                    while status == 1 {
                        pictures.push(pixels(&out));
                        status = if is_rust {
                            mav1_next(self.rust, mode, &mut out)
                        } else {
                            ref_next(self.reference, mode, &mut out)
                        };
                    }
                    assert_eq!(status, 0);
                }
            }
        }
    }
}
impl Drop for Pair {
    fn drop(&mut self) {
        unsafe {
            mav1_free(self.rust);
            ref_free(self.reference);
        }
    }
}

#[test]
fn decode_stream() {
    let cancelled = std::cell::Cell::new(1i32);
    let pair = Pair::new(cancelled.as_ptr().cast());
    let mut actual = vec![];
    let mut expected = vec![];
    if !pair.software() {
        pair.collect(0, 0, true, &mut actual, &mut expected);
        assert!(actual.is_empty() && expected.is_empty());
    }
    cancelled.set(0);
    let mut losses = 0;
    let mut seed = 1173;
    for round in 0..256 {
        for i in 0..12 {
            if i > 0 && i == round % 11 + 1 && !pair.software() {
                unsafe {
                    VTDecompressionSessionInvalidate((*pair.rust).hw.session.0);
                    reference_loss(pair.reference);
                }
                losses += 1;
            }
            let ts = (round * 12 + i) as i64 * 33333 - 911;
            let drain = i == 11 || (random(&mut seed) >> 29) < 3;
            pair.collect(i, ts, drain, &mut actual, &mut expected);
            if drain {
                assert_eq!(actual, expected);
            }
        }
        assert_eq!(actual.len(), 12);
        actual.clear();
        expected.clear();
        if round % 4 == 3 {
            unsafe {
                mav1_reset(pair.rust);
                ref_reset(pair.reference);
            }
        }
    }
    println!("3072 frames matched, {losses} invalidated sessions recovered");
}
