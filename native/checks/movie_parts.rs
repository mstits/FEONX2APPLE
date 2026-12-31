//! Paired synthetic timelines, VPx headers, decoder configuration and VT waits.
use super::*;
use std::{ffi::CStr, ptr, sync::mpsc, thread, time::Duration};

unsafe extern "C" {
    fn set_clock(ns: u64);
    fn read_trace(output: *mut c_char);
    fn ref_present(presents: u64, target: i32);
    fn ref_picture(decoder: *const c_void, lib: *const c_char, ts: i64, fallback: i32, decode: u64);
    fn ref_hz() -> i32;
    fn ref_stopped(decoder: *const c_void);
    fn ref_reset();
    fn ref_slot(index: i32, out: *mut i32);
    fn ref_size(vp9: i32, packet: *const u8, n: i32, w: *mut i32, h: *mut i32) -> i32;
    fn ref_open(ctx: Ptr, vp9: i32, w: u32, h: u32) -> i32;
    fn ref_active(active: i32);
    fn ref_wait(control: Ptr) -> i32;
    fn ref_wait_unavailable(control: Ptr) -> i32;
    fn ref_cancel(control: Ptr);
    fn ref_continue(control: Ptr);
}

fn random(seed: &mut u32) -> u32 {
    *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
    *seed
}

fn trace() -> Vec<u8> {
    let mut buf = [0; 1024];
    unsafe {
        read_trace(buf.as_mut_ptr());
        CStr::from_ptr(buf.as_ptr()).to_bytes().to_owned()
    }
}

fn compare_slots() {
    for (index, s) in SLOTS.lock().unwrap().iter().enumerate() {
        let mut expected = [0; 7];
        unsafe { ref_slot(index as i32, expected.as_mut_ptr()) };
        let window = if s.count == 0 { 0 } else { s.count + 1 };
        assert_eq!(
            [
                s.rate,
                s.unknown_hz,
                s.logged_rate,
                window as i32,
                i32::from(s.starved),
                s.pictures as i32,
                s.pace as i32
            ],
            expected,
            "slot {index}"
        );
    }
}

#[test]
fn timeline() {
    let mut seed = 19;
    let decoders = [0u8; 13];
    let mut lifted = 0;
    let mut pace = 0;
    for round in 0..256 {
        reset_pacing();
        unsafe { ref_reset() };
        compare_slots();
        let mut now = 1_000_000_000;
        let mut present = round as u64;
        let mut ts = [0i64; 13];
        let target = [30, 40, 49, 50, 60, 0, -1, 20][round / 8 % 8];
        let step = [16_666_667, 8_333_333, 20_000_000, 33_333_333][round / 64];
        let frames = if round % 8 == 0 { 620 } else { 128 };
        for frame in 0..frames {
            let r = random(&mut seed) as usize;
            let (mut delta, mut wall, mut decode, mut index) = (step, 33_333_333, 2_000_000, 0);
            match round % 8 {
                0 => {} // Long continuous playback, including the 600-picture pace log.
                1 => {
                    if frame % 2 == 0 {
                        wall = 0;
                    }
                } // Two pictures per present.
                2 => decode = 21_000_000, // Decoder-bound.
                3 => {
                    delta = [
                        0,
                        4_000_000,
                        4_000_001,
                        199_999_999,
                        200_000_000,
                        1_000_000_000,
                        1_000_000_001,
                        -1,
                    ][r % 8];
                    wall = [499_999_999, 500_000_000, 1, 0][r / 8 % 4];
                }
                4 => {
                    index = (r >> 8) % decoders.len();
                    if frame % 19 == 0 {
                        let dec = ptr::from_ref(&decoders[index]).cast();
                        dm_movie_stopped(dec);
                        unsafe { ref_stopped(dec) };
                    }
                }
                5 => {
                    delta = if frame % 3 == 0 {
                        16_000_000
                    } else {
                        17_000_000
                    };
                    if frame % 15 == 0 {
                        wall = 180_000_000;
                    }
                    if frame % 53 == 0 {
                        delta = -900_000_000;
                    }
                }
                6 => {
                    delta = 0;
                    index = frame % 2;
                }
                _ => {
                    if frame % 17 == 0 {
                        present = 0;
                    }
                }
            }
            // A clock discontinuity also resets the estimator, even if
            // unsigned subtraction would wrap to a normal wall interval.
            if round % 8 == 7 && frame == 42 {
                now = u64::MAX - 1;
            } else {
                now = now.wrapping_add(wall);
            }
            if wall != 0 && (round % 8 != 7 || !r.is_multiple_of(4)) {
                present += 1;
            }
            ts[index] += delta;
            let dec = ptr::from_ref(&decoders[index]).cast();
            let (lib, fallback) = if index % 2 == 0 {
                (c"nn::movie", 30)
            } else {
                (c"nn::codec", 0)
            };
            unsafe {
                set_clock(now);
                ref_present(present, target);
                dm_movie_present(present, target);
                ref_picture(dec, lib.as_ptr(), ts[index], fallback, decode);
                let expected = trace();
                dm_movie_picture(dec, lib.as_ptr(), ts[index], fallback, decode);
                let actual = trace();
                assert_eq!(expected, actual, "trace {round}/{frame}");
                let message = String::from_utf8_lossy(&actual);
                lifted += usize::from(message.contains("lifting"));
                pace += usize::from(message.contains("s of pictures"));
                assert_eq!(ref_hz(), dm_movie_hz(), "rate {round}/{frame}");
                compare_slots();
            }
        }
        for delta in [499_999_999, 500_000_000, 0] {
            unsafe {
                set_clock(now.wrapping_add(delta));
                assert_eq!(ref_hz(), dm_movie_hz());
            }
        }
    }
    assert!(lifted > 0 && pace == 32);
    println!("256 decoder timelines including {lifted} cap lifts and {pace} pace reports");
}

fn vp9_header(seed: &mut u32, profile: u32, color: u32) -> [u8; 16] {
    let mut bits = 0u128;
    let mut remaining = 128;
    let mut put = |value: u32, width: u32| {
        remaining -= width;
        bits |= (u128::from(value) & ((1 << width) - 1)) << remaining;
    };
    put(2, 2);
    put(profile, 1);
    put(profile >> 1, 1);
    if profile == 3 {
        put(0, 1);
    }
    put(0, 2);
    put(random(seed), 2);
    put(0x498342, 24);
    if profile >= 2 {
        put(random(seed), 1);
    }
    put(color, 3);
    if color != 7 {
        put(random(seed), 1);
    }
    if profile % 2 == 1 {
        put(random(seed), if color == 7 { 1 } else { 3 });
    }
    put(random(seed), 16);
    put(random(seed), 16);
    bits.to_be_bytes()
}

#[test]
fn headers() {
    let mut seed = 97;
    for vp9 in [false, true] {
        let mut accepted = 0;
        for n in 0..2048 {
            let mut packet = if vp9 {
                vp9_header(&mut seed, n % 4, n / 4 % 8)
            } else {
                let mut p = [0; 16];
                p[3..6].copy_from_slice(&[0x9d, 1, 0x2a]);
                p[6..10].copy_from_slice(&random(&mut seed).to_le_bytes());
                if n % 19 == 0 {
                    p[6..8].fill(0);
                }
                p
            };
            let mut len = packet.len();
            match n / 32 % 4 {
                1 => len = random(&mut seed) as usize % 10,
                2 => packet[random(&mut seed) as usize % 6] ^= 1 << (random(&mut seed) % 8),
                3 => packet[0] ^= 0xff,
                _ => {}
            }
            let packet = &packet[..len];
            let (mut w, mut h) = (0, 0);
            let result =
                unsafe { ref_size(vp9.into(), packet.as_ptr(), len as i32, &mut w, &mut h) };
            let actual = if vp9 {
                vp9_size(packet)
            } else {
                vp8_size(packet)
            };
            assert_eq!(actual, (result != 0).then_some((w, h)), "{packet:x?}");
            accepted += result;
        }
        assert!((400..1600).contains(&accepted));
    }
    println!("4096 VP8/VP9 key frame and malformed headers");
}

#[test]
fn open() {
    let mut seed = 71;
    for n in 0..512 {
        let vp9 = [0, 1, -1, 0][n % 4];
        let w = random(&mut seed) % 4096;
        let h = random(&mut seed) % 2048;
        let mut expected = [0; 10];
        expected[0] = (n % 3) as u32;
        let mut actual = expected;
        unsafe {
            let a = ref_open(expected.as_mut_ptr().cast(), vp9, w, h);
            let b = md_vpx_open(actual.as_mut_ptr().cast(), vp9, w, h);
            assert_eq!((a, expected), (b, actual));
        }
    }
    println!("512 libvpx decoder initialization and row MT comparisons");
}

#[test]
fn invalid_outputs() {
    let mut output = [0x77; 64];
    let frame: VpxImage = unsafe { std::mem::zeroed() };
    for convert in [md_rgba, md_nv12] {
        for (w, h) in [(0, 1), (1, 0), (-1, 2), (2, -1)] {
            unsafe { convert(&frame, output.as_mut_ptr(), w, h) };
        }
        unsafe {
            convert(ptr::null(), output.as_mut_ptr(), 2, 2);
            convert(&frame, ptr::null_mut(), 2, 2);
        }
        assert_eq!(output, [0x77; 64]);
    }
}

#[test]
fn lifecycle() {
    for (active, wait, unavailable, cancel, resume) in [
        (
            ref_active as unsafe extern "C" fn(i32),
            ref_wait as unsafe extern "C" fn(Ptr) -> i32,
            ref_wait_unavailable as unsafe extern "C" fn(Ptr) -> i32,
            ref_cancel as unsafe extern "C" fn(Ptr),
            ref_continue as unsafe extern "C" fn(Ptr),
        ),
        (
            dm_movie_active,
            movie_vt_wait,
            movie_vt_wait_unavailable,
            movie_vt_cancel,
            movie_vt_continue,
        ),
    ] {
        let mut waits = 0;
        for n in 0..256 {
            let mut word = 0i32;
            let control = ptr::from_mut(&mut word).cast();
            unsafe {
                active(1);
                assert_eq!(wait(ptr::null_mut()), 1);
                assert_eq!(unavailable(control), 0);
                cancel(control);
                assert_eq!(wait(control), 0);
                assert_eq!(unavailable(control), -1);
                active(0);
                assert_eq!(wait(control), 0);
                resume(control);
                assert_eq!(word, 0);
            }
            // The word remains alive until the worker has returned, and all
            // concurrent reads/writes take the same implementation's mutex.
            let addr = control.expose_provenance();
            let (tx, rx) = mpsc::channel();
            let worker = thread::spawn(move || {
                let ptr = ptr::with_exposed_provenance_mut(addr);
                tx.send(()).unwrap();
                unsafe { unavailable(ptr) }
            });
            rx.recv().unwrap();
            if n % 2 == 0 {
                unsafe { cancel(control) };
                assert_eq!(worker.join().unwrap(), -1);
            } else {
                // A late worker may observe the reactivation on entry.
                thread::sleep(Duration::from_micros(100));
                unsafe { active(1) };
                let result = worker.join().unwrap();
                assert!((0..=1).contains(&result));
                waits += result;
            }
        }
        assert!(waits > 0);
    }
    println!("256 paired VideoToolbox lifecycle and cancellation sequences");
}
