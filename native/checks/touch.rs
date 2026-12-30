// SPDX-License-Identifier: MIT
//! Exercise both public input paths, including the observer slot shared with HID.
mod parity;
use parity::{Rng, paired};
use std::{
    ptr,
    sync::{
        Barrier,
        atomic::{AtomicI32, AtomicPtr, AtomicUsize, Ordering::Relaxed},
    },
    thread,
};

#[repr(C)]
#[derive(Default, Copy, Clone)]
struct Point {
    id: u32,
    x: f32,
    y: f32,
}

paired! {
    fn dm_touch_set(points: *const Point, n: i32);
    fn dm_touch_script(points: *const Point, n: i32);
    fn dm_touch_mode_change();
    fn touch_fill(out: *mut u8, now: u64) -> i32;
    fn touch_fill_n(out: *mut u8, n: i32, now: u64, handheld: i32) -> i32;
    fn gesture_fill(out: *mut u8, n: i32, now: u64) -> i32;
}

unsafe extern "C" {
    static dm_touch_observer: AtomicPtr<()>;
    static ref_dm_touch_observer: AtomicPtr<()>;
}

static CALLS: AtomicUsize = AtomicUsize::new(0);
static POINTS: AtomicPtr<Point> = AtomicPtr::new(ptr::null_mut());
static COUNT: AtomicI32 = AtomicI32::new(0);

extern "C" fn observe(p: *const Point, n: i32) {
    POINTS.store(p.cast_mut(), Relaxed);
    COUNT.store(n, Relaxed);
    CALLS.fetch_add(1, Relaxed);
}

fn submit(points: &[Point], scripted: bool) {
    let p = if points.is_empty() {
        ptr::null()
    } else {
        points.as_ptr()
    };
    let n = points.len() as i32;
    let calls = CALLS.load(Relaxed);
    // SAFETY: both APIs read n points synchronously. A release has no points.
    unsafe {
        if scripted {
            reference::dm_touch_script(p, n);
            native::dm_touch_script(p, n);
            assert_eq!(CALLS.load(Relaxed), calls);
        } else {
            for (i, set) in [reference::dm_touch_set, native::dm_touch_set]
                .into_iter()
                .enumerate()
            {
                set(p, n);
                assert_eq!(CALLS.load(Relaxed), calls + i + 1);
                assert_eq!(POINTS.load(Relaxed).cast_const(), p);
                assert_eq!(COUNT.load(Relaxed), n);
            }
        }
    }
}

// Compare complete states, untouched trailing entries and guards. Every output
// pointer is deliberately unaligned, as guest buffers can be.
const GESTURE: usize = 0x60;
const TOUCH: usize = 0x290;
fn compare<const N: usize>(
    now: u64,
    expected: impl FnOnce(*mut u8) -> i32,
    actual: impl FnOnce(*mut u8) -> i32,
) -> [u8; N] {
    let mut a = [0xdd; N];
    let mut b = a;
    let count = expected(a[1..].as_mut_ptr());
    assert_eq!(actual(b[1..].as_mut_ptr()), count, "count at {now} ns");
    if let Some(i) = a.iter().zip(b).position(|(&x, y)| x != y) {
        panic!(
            "report at {now} ns, offset {i} with guard: C {:#04x}, Rust {:#04x}",
            a[i], b[i]
        );
    }
    assert_eq!((b[0], b[N - 1]), (0xdd, 0xdd));
    b
}

fn gestures(now: u64, n: i32) -> [u8; GESTURE * 16 + 2] {
    // SAFETY: both buffers hold the full 16-entry history.
    unsafe {
        compare(
            now,
            |p| reference::gesture_fill(p, n, now),
            |p| native::gesture_fill(p, n, now),
        )
    }
}

fn directed() {
    let mut now = 0;
    let mut step = |ms: u64, points: &[Point], kind: u8, attr: u32| {
        now += ms * 1_000_000;
        submit(points, false);
        let report = gestures(now, 16);
        assert_eq!(report[1 + 0x10], kind, "gesture at {now}");
        assert_eq!(report[1 + 0x30..1 + 0x34], attr.to_le_bytes());
    };
    let a = Point {
        id: 0,
        x: 0.25,
        y: 0.5,
    };
    let b = Point {
        id: 1,
        x: 0.75,
        y: 0.5,
    };
    for attr in [0, 1 << 8] {
        step(10, &[a], 3, 1 << 4);
        step(10, &[], 5, attr); // Tap, then double tap.
        step(10, &[], 1, 0);
        step(10, &[], 0, 0);
    }
    step(10, &[a], 3, 1 << 4);
    step(500, &[a], 3, 1 << 4);
    step(1, &[a], 4, 0); // Press requires strictly more than 500 ms.
    step(10, &[], 1, 0);
    step(10, &[], 0, 0);
    step(10, &[a], 3, 1 << 4);
    step(10, &[Point { x: b.x, ..a }], 6, 0);
    step(10, &[], 7, 0); // Swipe.
    step(10, &[], 1, 0);
    step(10, &[], 0, 0);
    step(10, &[a, b], 3, 1 << 4);
    step(10, &[a, Point { y: 0.9, ..b }], 9, 0); // Rotate beats pinch.
    step(10, &[a], 2, 0); // Finger count changed.
    step(10, &[], 0, 0);
}

fn randomized() {
    let mut rng = Rng(0xbbc6b524);
    let mut now = 2_000_000_000;
    for _ in 0..256 {
        for _ in 0..200 {
            let mut points = [Point::default(); 20];
            let n = rng.word() as usize % 21;
            for p in &mut points[..n] {
                p.id = rng.word() % 21; // Out-of-range and duplicate IDs.
                p.x = ((rng.word() % 2001) as i32 - 500) as f32 * 0.001;
                p.y = ((rng.word() % 2001) as i32 - 500) as f32 * 0.001;
            }
            submit(&points[..n], rng.word() & 1 != 0);
            now += 1_000_000 * u64::from(rng.word() % 600);
            let max = (rng.word() % 22) as i32 - 2;
            let hand = (rng.word() % 3) as i32;
            // SAFETY: the host limits the state to 16 points even with invalid max.
            unsafe {
                if rng.word().is_multiple_of(19) {
                    reference::dm_touch_mode_change();
                    native::dm_touch_mode_change();
                }
                match rng.word() % 8 {
                    0 | 1 => (),
                    2 => {
                        compare::<{ TOUCH + 2 }>(
                            now,
                            |p| reference::touch_fill(p, now),
                            |p| native::touch_fill(p, now),
                        );
                    }
                    _ => {
                        compare::<{ TOUCH + 2 }>(
                            now,
                            |p| reference::touch_fill_n(p, max, now, hand),
                            |p| native::touch_fill_n(p, max, now, hand),
                        );
                    }
                }
            }
            if !rng.word().is_multiple_of(3) {
                gestures(now, max);
            }
        }
    }
}

fn concurrent() {
    // The order of two readers is nondeterministic. Their sample numbers must
    // still form a single unbroken sequence while input and mode change.
    let start = Barrier::new(3);
    let mut numbers = thread::scope(|s| {
        s.spawn(|| {
            let p = Point::default();
            start.wait();
            for _ in 0..2000 {
                unsafe {
                    native::dm_touch_set(&p, 1);
                    native::dm_touch_script(ptr::null(), 0);
                    native::dm_touch_mode_change();
                }
            }
        });
        let readers = [(); 2].map(|()| {
            s.spawn(|| {
                let mut numbers = Vec::new();
                let mut out = [0u8; GESTURE * 16];
                start.wait();
                for i in 0..2000 {
                    // Each thread owns its buffer, with space for either format.
                    unsafe {
                        assert!((0..=16).contains(&native::touch_fill(out.as_mut_ptr(), i)));
                        numbers.push(u64::from_le_bytes(out[..8].try_into().unwrap()));
                        assert!((0..=16).contains(&native::gesture_fill(out.as_mut_ptr(), 16, i)));
                    }
                }
                numbers
            })
        });
        readers
            .into_iter()
            .flat_map(|r| r.join().unwrap())
            .collect::<Vec<_>>()
    });
    numbers.sort_unstable();
    assert!(numbers.windows(2).all(|p| p[1] == p[0] + 1));
}

fn main() {
    // hle_hid.c installs and removes its recording observer through this ABI.
    let observers = unsafe { [&dm_touch_observer, &ref_dm_touch_observer] };
    for slot in observers {
        slot.store(observe as *mut (), Relaxed);
    }
    // Only the Rust implementation rejects invalid pointers explicitly.
    // Skip these calls on the C side, which assumes readable/writable buffers.
    unsafe {
        native::dm_touch_script(ptr::null(), 1);
        native::dm_touch_set(ptr::null(), 1);
        assert_eq!(native::touch_fill(ptr::null_mut(), 1), 0);
        assert_eq!(native::gesture_fill(ptr::null_mut(), 1, 1), 0);
    }
    assert_eq!(CALLS.load(Relaxed), 0);
    directed();
    randomized();
    for slot in observers {
        slot.store(ptr::null_mut(), Relaxed);
    }
    let before = CALLS.load(Relaxed);
    concurrent();
    assert_eq!(CALLS.load(Relaxed), before);
    println!(
        "256 touch/gesture sequences (51,200 updates), HID observer and concurrent reads passed"
    );
}
