//! Differential tests against the pinned AVC decoder. No game data.
use super::*;

unsafe extern "C" {
    fn test_packet(ramp: i32, index: i32, len: *mut usize, pts: *mut i32) -> *const u8;
    fn reference_loss(a: Ptr);
    fn reference_state(a: Ptr, out: *mut i32);
    fn ref_new(control: Ptr) -> Ptr;
    fn ref_free(a: Ptr);
    fn ref_drop(a: Ptr);
    fn ref_param_sets(a: Ptr, p: *const u8, n: usize);
    fn ref_avcc(a: Ptr, p: *const u8, n: usize);
    fn ref_decode(a: Ptr, p: *const u8, n: i32, pts: i64) -> i32;
    fn ref_bt709(a: Ptr, height: i32) -> i32;
    fn ref_set_rgba(a: Ptr);
    fn ref_take(a: Ptr, flush: i32, out: *mut u8, w: i32, h: i32, pts: *mut i64) -> i32;
    fn ref_take_picture(a: Ptr, flush: i32, out: *mut Picture) -> i32;
}

fn input(ramp: bool, index: i32) -> (&'static [u8], i64) {
    let mut len = 0;
    let mut rank = 0;
    unsafe {
        let p = test_packet(i32::from(ramp), index, &mut len, &mut rank);
        (slice::from_raw_parts(p, len), i64::from(rank))
    }
}

// Both supplied streams begin with one SPS and PPS alongside the first IDR.
fn config(ramp: bool) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut annex = Vec::new();
    let mut avcc = vec![1, 100, 0, 10, 255];
    let mut picture = Vec::new();
    assert!(each_nal(input(ramp, 0).0, |nal| {
        let kind = nal[0] & 31;
        let target = if matches!(kind, 7 | 8) {
            avcc.push(if kind == 7 { 225 } else { 1 });
            avcc.extend_from_slice(&(nal.len() as u16).to_be_bytes());
            avcc.extend_from_slice(nal);
            &mut annex
        } else {
            &mut picture
        };
        target.extend_from_slice(&[0, 0, 1]);
        target.extend_from_slice(nal);
    }));
    (annex, avcc, picture)
}

struct Pair {
    reference: Ptr,
    rust: *mut Decoder,
}

impl Drop for Pair {
    fn drop(&mut self) {
        unsafe {
            ref_free(self.reference);
            mavc_free(self.rust);
        }
    }
}

impl Pair {
    fn new(control: Ptr) -> Self {
        unsafe {
            Self {
                reference: ref_new(control),
                rust: mavc_new(control),
            }
        }
    }

    fn check(&self) {
        unsafe {
            let mut expected = [0; 16];
            reference_state(self.reference, expected.as_mut_ptr());
            let d = &*self.rust;
            let out = &d.output;
            let actual = [
                d.sps.len() as i32,
                d.pps.len() as i32,
                d.dirty.into(),
                out.sp.valid.into(),
                d.pp.is_some().into(),
                out.sp.depth as i32,
                out.sp.reorder as i32,
                out.sp.dpb as i32,
                out.order.ordered.into(),
                out.order.dpb.is_some().into(),
                d.history.is_some().into(),
                d.history.as_ref().map_or(0, Vec::len) as i32,
                mavc_queued(self.rust),
                mavc_ready(self.rust),
                out.order.sequence as i32,
                d.locked.is_some().into(),
            ];
            assert_eq!(actual, expected);
            for h in [719, 720] {
                assert_eq!(mavc_bt709(self.rust, h), ref_bt709(self.reference, h));
            }
        }
    }

    fn configure(&self, p: &[u8], avcc: bool) {
        unsafe {
            if avcc {
                ref_avcc(self.reference, p.as_ptr(), p.len());
                mavc_avcc(self.rust, p.as_ptr(), p.len());
            } else {
                ref_param_sets(self.reference, p.as_ptr(), p.len());
                mavc_param_sets(self.rust, p.as_ptr(), p.len());
            }
        }
        self.check();
    }

    fn decode(&self, p: &[u8], pts: i64) -> i32 {
        let n = p.len() as i32;
        unsafe {
            let expected = ref_decode(self.reference, p.as_ptr(), n, pts);
            let actual = mavc_decode(self.rust, p.as_ptr(), n, pts);
            assert_eq!(actual, expected);
            self.check();
            actual
        }
    }

    fn planes(&self, flush: i32) -> Option<i64> {
        unsafe {
            let mut x: Picture = core::mem::zeroed();
            let mut y: Picture = core::mem::zeroed();
            let expected = ref_take_picture(self.reference, flush, &mut x);
            assert_eq!(mavc_take_picture(self.rust, flush, &mut y), expected);
            self.check();
            if expected == 0 {
                return None;
            }
            assert_eq!(
                (x.w, x.h, x.pts_us, x.matrix, x.ystride, x.uvstride),
                (y.w, y.h, y.pts_us, y.matrix, y.ystride, y.uvstride)
            );
            assert_eq!((x.w, x.h), (64, 64));
            for (a, b, rows, stride) in [(x.y, y.y, 64, x.ystride), (x.uv, y.uv, 32, x.uvstride)] {
                for r in 0..rows {
                    assert_eq!(
                        slice::from_raw_parts(a.add(r * stride), 64),
                        slice::from_raw_parts(b.add(r * stride), 64)
                    );
                }
            }
            Some(y.pts_us)
        }
    }

    fn pixels(&self, flush: i32, w: i32, h: i32) -> Option<i64> {
        let mut expected = vec![0xc9; (w * h * 4) as usize + 64];
        let mut actual = expected.clone();
        let (mut t1, mut t2) = (-9, -9);
        unsafe {
            let ok = ref_take(
                self.reference,
                flush,
                expected.as_mut_ptr().add(32),
                w,
                h,
                &mut t1,
            );
            assert_eq!(
                mavc_take(self.rust, flush, actual.as_mut_ptr().add(32), w, h, &mut t2),
                ok
            );
            self.check();
            assert_eq!(t1, t2);
            assert_eq!(
                actual.iter().zip(&expected).position(|(a, b)| a != b),
                None,
                "{w}x{h}"
            );
            (ok != 0).then_some(t2)
        }
    }

    fn lose_session(&self) {
        unsafe {
            reference_loss(self.reference);
            VTDecompressionSessionInvalidate((*self.rust).session.as_ref().unwrap().handle.0);
        }
    }
}

#[test]
fn headers_and_boundaries() {
    for i in 0..512 {
        let (annex, avcc, _) = config(i % 2 == 0);
        let mut bytes = if i % 4 < 2 { avcc } else { annex };
        let pair = Pair::new(null_mut());
        if i % 3 == 0 {
            bytes.truncate(i % bytes.len());
        } else {
            let n = (i / 4) % bytes.len();
            bytes[n] ^= 1 << ((i / 11) % 8);
        }
        pair.configure(&bytes, i % 4 < 2);
        assert_eq!(pair.decode(&[], 0), 0);
        assert_eq!(pair.decode(&[0, 0, 1, 9, 0, 0, 1, 10, 0, 0, 1, 11], 0), 0);
        assert_eq!(pair.decode(&[2, 0, 0, 1, 0x65], 0), -1);
    }
    let mut cancelled = 1i32;
    let pair = Pair::new(ptr::from_mut(&mut cancelled).cast());
    assert_eq!(pair.decode(input(true, 0).0, 0), 0);
    assert_eq!(unsafe { mavc_queued(pair.rust) }, 0);
    let mut oversized = vec![0, 0, 1, 0x67];
    oversized.resize(520, 255);
    pair.configure(&oversized, false);
    println!("512 mutated/truncated AVC configurations, cancellation and Annex B framing matched");
}

#[test]
fn video_toolbox() {
    let mut count = 0;
    for trial in 0..216 {
        let pair = Pair::new(null_mut());
        let ramp = trial % 2 != 0;
        let rgba = trial % 3 == 1;
        let (annex, avcc, picture) = config(ramp);
        if rgba {
            unsafe {
                ref_set_rgba(pair.reference);
                mavc_set_rgba(pair.rust);
            }
        }
        let mode = (trial / 3) % 3;
        if mode == 1 {
            pair.configure(&annex, false);
        }
        if mode == 2 {
            pair.configure(&avcc, true);
        }
        let stamp = |rank: i64| match (trial / 9) % 4 {
            0 => rank * 33333,
            1 => 0,
            2 => rank * 17017 - 45000,
            _ => rank * rank * 31 + i64::from(trial),
        };
        let mut received = 0;
        let loops = if trial % 11 == 0 { 2 } else { 1 };
        let drain = |flush, received: &mut i32| {
            loop {
                let n = trial * 13 + *received * 7;
                let pts = if !rgba && (trial % 3 == 2 || n % 4 == 0) {
                    pair.planes(flush)
                } else {
                    if rgba {
                        assert!(pair.planes(flush).is_none());
                    }
                    pair.pixels(flush, 15 + n % 63, 31 + (n * 3) % 44)
                };
                let Some(pts) = pts else {
                    break;
                };
                assert_eq!(pts, stamp(i64::from(*received % 12)));
                *received += 1;
            }
        };
        for _ in 0..loops {
            for index in 0..12 {
                if trial % 5 == 0 && index == 1 + (trial / 5) % 11 {
                    pair.lose_session();
                }
                let (data, rank) = input(ramp, index);
                let packet = if index == 0 && mode != 0 {
                    &picture[..]
                } else {
                    data
                };
                assert_eq!(pair.decode(packet, stamp(rank)), 0);
                if index % (1 + trial % 4) == 0 {
                    drain(0, &mut received);
                }
            }
        }
        drain(1, &mut received);
        assert_eq!(received, 12 * loops);
        count += received;
        if trial % 7 == 0 {
            assert_eq!(pair.decode(input(ramp, 0).0, 0), 0);
        }
        unsafe {
            ref_drop(pair.reference);
            mavc_drop(pair.rust);
        }
        pair.check();
    }
    println!(
        "216 VideoToolbox rounds matched, {count} synthetic AVC pictures, NV12 planes, cropped/padded NV12 and RGBA, session loss and loops"
    );
}

// Exercise reference marking independently of what the hardware accepts.
// Include missing references, MMCO 5 resets, wraparound and gaps.
#[test]
fn reference_marking() {
    unsafe extern "C" {
        fn reference_order(a: Ptr, args: *const i32, ops: *const u32, out: *mut i64);
    }
    for trial in 0..256 {
        let pair = Pair::new(null_mut());
        let mut output = Output {
            sp: Sps {
                valid: true,
                frame_only: true,
                depth: 4,
                frame_bits: 4,
                poc_bits: 4,
                refs: 4,
                ..Sps::default()
            },
            ..Output::default()
        };
        for step in 0..48 {
            let idr = step == 0 || step == 32;
            let phase = step % 16;
            let frame = if idr {
                0
            } else {
                (output.order.prev_frame + 1 + i32::from(step == 23 && trial % 3 == 0)) % 16
            };
            let lsb = if idr {
                0
            } else {
                (step * (1 + trial % 7)) % 16
            };
            let bottom = if trial % 8 == 0 && phase == 9 {
                -20
            } else {
                (trial + step) % 5 - 2
            };
            let reference = idr || phase != 12;
            let long_term = idr && trial % 4 == 1;
            let ops: &[[u32; 3]] = match phase {
                1 if trial % 4 == 1 => &[[2, 0, 0]],
                1 => &[[4, 4, 0], [3, 0, 1]],
                2 => &[[4, 3, 0], [6, 0, 2]],
                3 => &[[4, 1, 0], [1, 1, 0]],
                5 if trial % 5 == 0 => &[[4, 17, 0]],
                6 if trial % 5 == 1 => &[[2, 7, 0]],
                7 if trial % 5 == 2 => &[[3, 0, 17]],
                8 if trial % 5 == 3 => &[[6, 0, 0], [6, 0, 0]],
                9 if trial % 5 != 4 => &[[5, 0, 0]],
                _ => &[],
            };
            let mut s = Slice {
                frame,
                lsb,
                bottom,
                reference,
                idr,
                long_term,
                adaptive: !ops.is_empty(),
                count: ops.len(),
                ..Slice::default()
            };
            for (dest, &[op, a, b]) in s.ops.iter_mut().zip(ops) {
                *dest = Mmco { op, a, b };
                s.reset |= op == 5;
            }
            let args = [
                frame,
                lsb,
                bottom,
                reference.into(),
                idr.into(),
                long_term.into(),
                s.adaptive.into(),
                ops.len() as i32,
            ];
            let mut expected = [0i64; 58];
            unsafe {
                reference_order(
                    pair.reference,
                    args.as_ptr(),
                    ops.as_ptr().cast(),
                    expected.as_mut_ptr(),
                );
            }
            let f = output.picture(idr, Some(&s));
            let state = &output.order;
            let mut actual = [0i64; 58];
            actual[..10].copy_from_slice(&[
                f.sequence as i64,
                f.reference as i64,
                f.poc,
                f.ordered.into(),
                state.ordered.into(),
                state.dpb.is_some().into(),
                state.prev_frame.into(),
                state.prev_lsb.into(),
                state.prev_msb,
                state
                    .dpb
                    .as_ref()
                    .map_or(0, |dpb| dpb.long_term_limit.into()),
            ]);
            if let Some(dpb) = &state.dpb {
                for (chunk, entry) in actual[10..].chunks_exact_mut(3).zip(dpb.entries) {
                    if let Some(r) = entry {
                        chunk.copy_from_slice(&[
                            r.id as i64,
                            r.frame.into(),
                            r.long_term.map_or(0, |idx| i64::from(idx) + 1),
                        ]);
                    }
                }
            }
            assert_eq!(actual, expected, "trial {trial}, step {step}");
        }
    }
    println!(
        "256 reference-marking sequences matched over 12288 pictures, including MMCO 1 through 6"
    );
}
