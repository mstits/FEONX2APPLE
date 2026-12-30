// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! The front end and scripted input publish full snapshots. The touch and
//! gesture readers share the same lock, but consume separate pending edges.
use crate::gestures::Gestures;
use std::{
    ffi::{c_char, c_void},
    io::Write,
    ptr,
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicPtr, Ordering},
    },
};

#[repr(C)]
pub(crate) struct Touch {
    id: u32,
    x: f32,
    y: f32,
}

const _: () = assert!(size_of::<Touch>() == 12);

struct Finger {
    down: bool,
    reported: bool,
    pending: Option<(f32, f32)>,
    position: Option<(f32, f32)>,
}

pub(crate) struct GestureFinger {
    pub(crate) down: i32,
    pub(crate) pending: i32,
    pub(crate) x: f32,
    pub(crate) y: f32,
}

struct Screen {
    fingers: [Finger; 16],
    gesture_fingers: [GestureFinger; 16],
    gestures: Gestures,
    sample: i64,
    last_ns: u64,
    log_budget: Option<u16>,
}

fn screen() -> MutexGuard<'static, Screen> {
    // Keep the arrays and history out of a guest thread's stack on first use.
    static SCREEN: Mutex<Screen> = Mutex::new(Screen {
        fingers: [const {
            Finger {
                down: false,
                reported: false,
                pending: None,
                position: None,
            }
        }; 16],
        gesture_fingers: [const {
            GestureFinger {
                down: 0,
                pending: 0,
                x: 0.,
                y: 0.,
            }
        }; 16],
        gestures: Gestures::new(),
        sample: 0,
        last_ns: 0,
        log_budget: None,
    });
    SCREEN.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn pixel(v: f32, size: u32) -> u32 {
    ((v * size as f32) as u32).min(size - 1)
}

impl Screen {
    unsafe fn apply(&mut self, input: *const Touch, n: i32) {
        let mut seen = 0u16;
        for i in 0..n {
            // SAFETY: The caller supplies n points, possibly unaligned.
            let point = unsafe { input.add(i as usize).read_unaligned() };
            let id = point.id as usize;
            if id >= 16 {
                continue;
            }
            seen |= 1 << id;
            let gesture = &mut self.gesture_fingers[id];
            if gesture.down == 0 {
                gesture.pending = 1;
            }
            gesture.down = 1;
            (gesture.x, gesture.y) = (point.x, point.y);
            let finger = &mut self.fingers[id];
            if !finger.down && finger.reported {
                // Keep the old End until a read consumes it, then emit
                // the new Start on the following read.
                finger.pending = Some((point.x, point.y));
            } else {
                finger.down = true;
                finger.position = Some((point.x, point.y));
            }
        }
        for (i, finger) in self.fingers.iter_mut().enumerate() {
            if seen & (1 << i) == 0 {
                self.gesture_fingers[i].down = 0;
                finger.down = false;
                finger.pending = None;
            }
        }
    }

    fn points(&mut self, records: &mut [[u8; 40]], delta: u64) -> usize {
        let mut used = 0;
        for (id, finger) in self.fingers.iter_mut().enumerate() {
            let Some((x, y)) = finger.position else {
                continue;
            };
            let attribute = if !finger.reported {
                finger.reported = true;
                1
            } else if !finger.down {
                finger.position = finger.pending.take();
                finger.down = finger.position.is_some();
                finger.reported = false;
                2
            } else {
                0
            };
            let fields = [
                delta as u32,
                (delta >> 32) as u32,
                attribute,
                id as u32,
                pixel(x, 1280),
                pixel(y, 720),
                30,
                30,
                0,
                0,
            ];
            records[used].copy_from_slice(fields.map(u32::to_le_bytes).as_flattened());
            used += 1;
            if used == records.len() {
                break;
            }
        }
        used
    }
}

// hle_hid.c publishes a nullable function pointer through a C _Atomic.
#[unsafe(export_name = "dm_touch_observer")]
static OBSERVER: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
type Observer = unsafe extern "C" fn(*const Touch, i32);

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_touch_set(input: *const Touch, n: i32) {
    if input.is_null() && n > 0 {
        return;
    }
    unsafe { screen().apply(input, n) };
    // Notify after releasing the screen lock. Recording may reenter the host.
    let callback = OBSERVER.load(Ordering::Relaxed);
    if !callback.is_null() {
        // SAFETY: hle_hid.c installs only a process-lifetime Observer. Function
        // and data pointers have the same representation on arm64 macOS.
        let observe = unsafe { std::mem::transmute::<*mut c_void, Observer>(callback) };
        unsafe { observe(input, n) };
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_touch_script(input: *const Touch, n: i32) {
    if !input.is_null() || n <= 0 {
        unsafe { screen().apply(input, n) };
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_touch_mode_change() {
    let mut state = screen();
    // A press released while the screen was out of reach must not surface
    // later. Preserve active fingers and any End the game is waiting for.
    for finger in &mut state.fingers {
        if !finger.down && !finger.reported {
            finger.position = None;
        }
    }
    let mut down = false;
    for gesture in &mut state.gesture_fingers {
        if gesture.down != 0 {
            down = true;
        } else {
            gesture.pending = 0;
        }
    }
    state.gestures.mode_change(down);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gesture_fill(out: *mut u8, n: i32, now_ns: u64) -> i32 {
    let Screen {
        gesture_fingers,
        gestures,
        ..
    } = &mut *screen();
    unsafe { gestures.fill(gesture_fingers, out, n, now_ns) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn touch_fill(out: *mut u8, now_ns: u64) -> i32 {
    unsafe { touch_fill_n(out, 16, now_ns, 1) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn touch_fill_n(out: *mut u8, max: i32, now_ns: u64, points: i32) -> i32 {
    if out.is_null() {
        return 0;
    }
    let max = max.clamp(1, 16) as usize;
    // SAFETY: TouchScreenState<max> contains a 16-byte header followed by
    // max 40-byte records. Initialize the caller's storage before borrowing
    // it as bytes. No alignment beyond that of a byte is required.
    let len = 16 + 40 * max;
    unsafe { out.write_bytes(0, len) };
    let bytes = unsafe { std::slice::from_raw_parts_mut(out, len) };
    let (header, records) = bytes.split_at_mut(16);
    let records = records.as_chunks_mut::<40>().0;
    let mut state = screen();
    // Docked reads also advance the clock, without consuming pending edges.
    state.sample = state.sample.wrapping_add(1);
    let sample = state.sample;
    let delta = if state.last_ns == 0 {
        0
    } else {
        now_ns.wrapping_sub(state.last_ns)
    };
    state.last_ns = now_ns;
    let count = if points == 0 {
        0
    } else {
        state.points(records, delta)
    };
    header[..8].copy_from_slice(&sample.to_le_bytes());
    header[8..12].copy_from_slice(&(count as i32).to_le_bytes());

    let budget = state.log_budget.get_or_insert_with(|| {
        if std::env::var_os("DM_TOUCH_LOG").is_some() {
            500
        } else {
            0
        }
    });
    if *budget > 0 && count > 0 {
        *budget -= 1;
        let last = *budget == 0;
        drop(state);
        log_sample(sample, &records[..count], last);
    }
    count as i32
}

unsafe extern "C" {
    fn dm_log(format: *const c_char, ...);
}

#[cold]
fn log_sample(sample: i64, records: &[[u8; 40]], last: bool) {
    let mut buf = [0u8; 256];
    let mut line = &mut buf[..];
    let _ = write!(line, "touch read sample {sample} points {}", records.len());
    for record in records {
        if line.len() <= 40 {
            break;
        }
        let fields = record.as_chunks::<4>().0;
        let word = |i: usize| u32::from_le_bytes(fields[i]);
        let _ = write!(
            line,
            " | #{} ({},{}) attribute {}",
            word(3),
            word(4),
            word(5),
            word(2)
        );
    }
    // SAFETY: Each suffix takes fewer than 40 bytes even at the largest
    // finger ID and coordinates, leaving a trailing NUL in the buffer.
    unsafe {
        dm_log(c"[dm] %s".as_ptr(), buf.as_ptr().cast::<c_char>());
        if last {
            dm_log(c"[dm] DM_TOUCH_LOG reached 500 lines, logging stopped".as_ptr());
        }
    }
}
