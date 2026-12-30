// SPDX-License-Identifier: MIT
//! Drive the public stream ABI twice, once against audio_input.c and once
//! against Rust. Device calls resolve exclusively to these deterministic mocks.
use std::{
    ffi::{c_char, c_void},
    io::{self, Write},
    ptr::{from_ref, null_mut},
    sync::atomic::{AtomicU32, Ordering::SeqCst},
    thread,
};
type Stream = *mut c_void;
type Wake = unsafe extern "C" fn(Stream);
unsafe extern "C" {
    fn dm_audio_input_available() -> i32;
    fn dm_audio_input_device_name(name: *mut c_char);
    fn dm_audio_input_open(fmt: i32, channels: i32, rate: i32, capacity: i32) -> Stream;
    fn dm_audio_input_open_muted(fmt: i32, channels: i32, rate: i32, capacity: i32) -> Stream;
    fn dm_audio_input_start(s: Stream) -> i32;
    fn dm_audio_input_stop(s: Stream);
    fn dm_audio_input_state(s: Stream) -> i32;
    fn dm_audio_input_read(s: Stream, out: *mut i16, frames: i32) -> i32;
    fn dm_audio_input_purge(s: Stream);
    fn dm_audio_input_process(planes: *const *const f32, count: i32, frames: u32, rate: f64);
    fn dm_audio_input_gain(s: Stream) -> f32;
    fn dm_audio_input_set_gain(s: Stream, gain: f32);
    fn dm_audio_input_filled(s: Stream) -> i32;
    fn dm_audio_input_capacity(s: Stream) -> i32;
    fn dm_audio_input_free(s: Stream) -> i32;
    fn dm_audio_input_set_notify(s: Stream, callback: Option<Wake>, ctx: Stream);
    fn dm_audio_input_close(s: Stream);
    fn dm_audio_input_watch();
    fn dm_audio_input_reset();
    fn dm_audio_input_suspend(value: i32);
    fn dm_audio_input_route_changed();
    fn dm_audio_input_teardown();
}
static FLAGS: AtomicU32 = AtomicU32::new(0);
static EVENTS: [AtomicU32; 6] = [const { AtomicU32::new(0) }; 6];
#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_platform_device_available() -> i32 {
    (FLAGS.load(SeqCst) & 1 == 0).into()
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_platform_prepare() -> i32 {
    EVENTS[0].fetch_add(1, SeqCst);
    if FLAGS.load(SeqCst) & 3 != 0 { -1 } else { 0 }
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_platform_start() -> i32 {
    EVENTS[1].fetch_add(1, SeqCst);
    if FLAGS.load(SeqCst) & 4 != 0 { -1 } else { 0 }
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_platform_close() {
    EVENTS[2].fetch_add(1, SeqCst);
    FLAGS.fetch_and(!8, SeqCst);
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_platform_failed() -> i32 {
    (FLAGS.load(SeqCst) & 8 != 0).into()
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_platform_route_changed() -> i32 {
    (FLAGS.load(SeqCst) & 24 != 0).into()
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_platform_session_release() {
    EVENTS[3].fetch_add(1, SeqCst);
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_platform_listen() {
    EVENTS[4].fetch_add(1, SeqCst);
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_device_changed() {
    EVENTS[5].fetch_add(1, SeqCst);
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_platform_info(
    _: *mut c_char,
    _: *mut c_char,
    _: *mut f64,
    _: *mut i32,
) {
}

unsafe extern "C" fn notify(p: Stream) {
    unsafe { &*p.cast::<AtomicU32>() }.fetch_add(1, SeqCst);
}
fn feed(i: u32) {
    let frames = 1 + i % 128;
    let samples: [f32; 128] = std::array::from_fn(|j| {
        (i.wrapping_mul(1009).wrapping_add((j * 997) as u32) as i16) as f32 / 32768.
    });
    let planes = [samples.as_ptr(); 8];
    let rates = [8000., 44100., 48000., 96000., 192000.];
    unsafe {
        dm_audio_input_process(
            planes.as_ptr(),
            1 + (i % 8) as i32,
            frames,
            rates[i as usize % 5],
        );
    }
}

fn differential(out: &mut impl Write) -> io::Result<()> {
    let mut seed = 11u32;
    for trial in 0..200 {
        let wakes = [const { AtomicU32::new(0) }; 9];
        FLAGS.store(0, SeqCst);
        unsafe {
            let mut name = [0x55u8; 256];
            dm_audio_input_device_name(name.as_mut_ptr().cast());
            out.write_all(&name)?;
            dm_audio_input_watch();
            dm_audio_input_suspend(0);
            assert!(dm_audio_input_open(1, 1, 48000, 32).is_null());
            assert!(dm_audio_input_open(2, 1, 48000, 96001).is_null());
            assert_eq!(dm_audio_input_state(null_mut()), 0);
            let mut streams = [null_mut(); 9];
            for (i, s) in streams.iter_mut().enumerate() {
                let capacity = 1 + (trial * 317 + i as i32 * 23) % 233;
                *s = if i == 8 {
                    dm_audio_input_open_muted(2, 1, 48000, capacity)
                } else {
                    dm_audio_input_open(2, 1, 48000, capacity)
                };
                assert!(!s.is_null());
                dm_audio_input_set_notify(*s, Some(notify), from_ref(&wakes[i]).cast_mut().cast());
                if i < 3 || i == 8 {
                    assert_eq!(dm_audio_input_start(*s), 0);
                }
            }
            assert!(dm_audio_input_open(2, 1, 48000, 1).is_null());
            for step in 0..128 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let index = (seed >> 8) as usize % 9;
                let s = streams[index];
                let mut read = [0x5a5ai16; 48];
                let mut result = 0;
                match seed >> 28 {
                    0 => dm_audio_input_stop(s),
                    1 | 2 => result = dm_audio_input_start(s),
                    3 => dm_audio_input_purge(s),
                    4 => {
                        dm_audio_input_set_gain(s, [f32::NAN, -2., 0.5, 1., 2., 8., 9.][index % 7])
                    }
                    5 => dm_audio_input_suspend((seed & 1) as i32),
                    6 => dm_audio_input_reset(),
                    7 => {
                        FLAGS.store((seed >> 12) & 31, SeqCst);
                        dm_audio_input_route_changed();
                    }
                    8 => {
                        FLAGS.store(0, SeqCst);
                        dm_audio_input_route_changed();
                    }
                    9 => dm_audio_input_set_notify(s, None, null_mut()),
                    10 => dm_audio_input_set_notify(
                        s,
                        Some(notify),
                        from_ref(&wakes[index]).cast_mut().cast(),
                    ),
                    _ => feed(seed),
                }
                out.write_all(&result.to_le_bytes())?;
                if step % 3 == 0 {
                    let n = dm_audio_input_read(s, read.as_mut_ptr(), 1 + (seed % 48) as i32);
                    out.write_all(&n.to_le_bytes())?;
                    out.write_all(read.map(i16::to_le_bytes).as_flattened())?;
                }
                for (&h, w) in streams.iter().zip(&wakes) {
                    for value in [
                        dm_audio_input_state(h),
                        dm_audio_input_capacity(h),
                        dm_audio_input_filled(h),
                        dm_audio_input_free(h),
                        dm_audio_input_gain(h).to_bits() as i32,
                        w.load(SeqCst) as i32,
                    ] {
                        out.write_all(&value.to_le_bytes())?;
                    }
                }
                out.write_all(&dm_audio_input_available().to_le_bytes())?;
                for counter in &EVENTS {
                    out.write_all(&counter.load(SeqCst).to_le_bytes())?;
                }
            }
            for (i, &stream) in streams.iter().enumerate() {
                if trial % 3 != 0 || i % 2 == 0 {
                    dm_audio_input_close(stream);
                }
            }
            dm_audio_input_teardown();
        }
    }
    Ok(())
}

static PHASE: AtomicU32 = AtomicU32::new(0);
unsafe extern "C" fn blocked(_: Stream) {
    PHASE.store(1, SeqCst);
    while PHASE.load(SeqCst) == 1 {
        thread::yield_now();
    }
}

fn races() {
    for i in 0..200 {
        unsafe {
            let a = dm_audio_input_open(2, 1, 48000, 64);
            let b = dm_audio_input_open(2, 1, 48000, 64);
            assert_eq!(dm_audio_input_start(a), 0);
            assert_eq!(dm_audio_input_start(b), 0);
            PHASE.store(0, SeqCst);
            dm_audio_input_set_notify(a, Some(blocked), null_mut());
            let producer = thread::spawn(move || feed(i));
            while PHASE.load(SeqCst) == 0 {
                thread::yield_now();
            }
            let release = thread::spawn(|| {
                for _ in 0..64 {
                    thread::yield_now();
                }
                PHASE.store(2, SeqCst);
            });
            if i % 2 == 0 {
                dm_audio_input_set_notify(a, None, null_mut());
            }
            dm_audio_input_close(a);
            assert_eq!(PHASE.load(SeqCst), 2);
            release.join().unwrap();
            producer.join().unwrap();
            dm_audio_input_close(b);
        }
    }
}
fn main() -> io::Result<()> {
    if std::env::args().nth(1).as_deref() == Some("races") {
        races();
        return Ok(());
    }
    let mut out = io::BufWriter::new(io::stdout().lock());
    differential(&mut out)?;
    out.flush()
}
