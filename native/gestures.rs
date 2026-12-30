// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Handheld gesture history. The touch mutex protects both this recognizer
//! and the pending finger edges consumed by each gesture read.
use crate::touch::{GestureFinger, pixel};
use core::ffi::c_char;

const HISTORY: usize = 16;
const SLOP: i32 = 8;
const NEW_TOUCH: u32 = 1 << 4;
const DOUBLE_TAP: u32 = 1 << 8;

#[repr(i32)]
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Idle,
    Complete,
    Cancel,
    Touch,
    Press,
    Tap,
    Pan,
    Swipe,
    Pinch,
    Rotate,
}

#[repr(i32)]
#[derive(Clone, Copy)]
enum Direction {
    None,
    Left,
    Up,
    Right,
    Down,
}

type Point = [i32; 2];

// Guest GestureState layout, including all four points even on a single tap.
#[repr(C)]
#[derive(Clone, Copy)]
struct Record {
    sample: i64,
    context: i64,
    kind: Kind,
    direction: Direction,
    center: Point,
    delta: Point,
    velocity: [f32; 2],
    attributes: u32,
    scale: f32,
    rotation: f32,
    count: i32,
    points: [Point; 4],
}
const _: () = {
    assert!(size_of::<Record>() == 0x60);
    assert!(core::mem::offset_of!(Record, points) == 0x40);
};

impl Record {
    const EMPTY: Self = Self {
        sample: 0,
        context: 0,
        kind: Kind::Idle,
        direction: Direction::None,
        center: [0; 2],
        delta: [0; 2],
        velocity: [0.; 2],
        attributes: 0,
        scale: 0.,
        rotation: 0.,
        count: 0,
        points: [[0; 2]; 4],
    };

    fn motion(&mut self, current: &Contacts, previous: &Contacts, dt: f32) {
        self.kind = Kind::Pan;
        self.delta = [
            current.center[0] - previous.center[0],
            current.center[1] - previous.center[1],
        ];
        if dt > 0. {
            self.velocity = self.delta.map(|v| v as f32 / dt);
        }
        if (current.spread - previous.spread).abs() > 0.5 {
            self.kind = Kind::Pinch;
            self.scale = if previous.spread > 0. {
                current.spread / previous.spread
            } else {
                1.
            };
        }
        // The arm64 host contracts the multiply and add before atanf.
        // Rotation takes precedence over a simultaneous pinch.
        let turn =
            ((current.angle - previous.angle) / current.angle.mul_add(previous.angle, 1.)).atan();
        if turn.abs() > 0.015 {
            self.kind = Kind::Rotate;
            self.scale = 0.;
            self.rotation = turn * 180. / core::f32::consts::PI;
        }
    }

    fn end_pan(&mut self, delta: Point, interval: f32) {
        self.kind = Kind::Complete;
        if interval <= 0. {
            return;
        }
        let [vx, vy] = delta.map(|v| v as f32 / interval);
        if vx.hypot(vy) <= 400. {
            return;
        }
        self.kind = Kind::Swipe;
        self.velocity = [vx, vy];
        self.delta = delta;
        let [dx, dy] = delta;
        self.direction = if dx.abs() > dy.abs() {
            if dx > 0 {
                Direction::Right
            } else {
                Direction::Left
            }
        } else if dy > 0 {
            Direction::Down
        } else {
            Direction::Up
        };
    }

    fn log(&self) {
        unsafe extern "C" {
            fn dm_log(format: *const c_char, ...);
        }
        // SAFETY: the literal is NUL-terminated and the variadic argument
        // widths and signedness match the host's printf format.
        unsafe {
            dm_log(
                c"[dm] gesture #%lld context %lld type %d (%d,%d) delta (%d,%d) points %d attributes %#x direction %d".as_ptr(),
                self.sample, self.context, self.kind as i32, self.center[0], self.center[1],
                self.delta[0], self.delta[1], self.count, self.attributes, self.direction as i32,
            );
        }
    }
}

#[derive(Clone, Copy)]
struct Contacts {
    count: usize,
    points: [Point; 4],
    center: Point,
    spread: f32,
    angle: f32,
}

impl Contacts {
    const EMPTY: Self = Self {
        count: 0,
        points: [[0; 2]; 4],
        center: [0; 2],
        spread: 0.,
        angle: 0.,
    };

    fn read(fingers: &mut [GestureFinger; 16]) -> Self {
        let mut t = Self::EMPTY;
        for f in fingers {
            if (f.down != 0 || f.pending != 0) && t.count < t.points.len() {
                t.points[t.count] = [pixel(f.x, 1280) as i32, pixel(f.y, 720) as i32];
                t.count += 1;
            }
            // Consume even the edges that didn't fit in the four-point sample.
            f.pending = 0;
        }
        // Each point's contribution is rounded down separately by the host.
        for &[x, y] in &t.points[..t.count] {
            t.center[0] += x / t.count as i32;
            t.center[1] += y / t.count as i32;
        }
        for (i, &[x, y]) in t.points[..t.count].iter().enumerate() {
            let dx = (t.center[0] - x) as f32;
            let dy = (t.center[1] - y) as f32;
            t.spread += dx.hypot(dy) / t.count as f32;
            if i == 0 {
                t.angle = dy.atan2(dx);
            }
        }
        t
    }
}

pub(crate) struct Gestures {
    history: [Record; HISTORY],
    written: usize,
    last: Contacts,
    origin: [Point; 4],
    moved: bool,
    force: bool,
    tap_allowed: bool,
    updated_ns: u64,
    tap_ns: u64,
    pan_dt: f32,
    log_budget: Option<u16>,
}

impl Gestures {
    pub(crate) const fn new() -> Self {
        Self {
            history: [Record::EMPTY; HISTORY],
            written: 0,
            last: Contacts::EMPTY,
            origin: [[0; 2]; 4],
            moved: false,
            force: false,
            tap_allowed: false,
            updated_ns: 0,
            tap_ns: 0,
            pan_dt: 0.,
            log_budget: None,
        }
    }

    pub(crate) fn mode_change(&mut self, down: bool) {
        if !down {
            self.tap_allowed = false;
        }
    }

    fn sample(&mut self, fingers: &mut [GestureFinger; 16], now: u64) {
        let mut current = Contacts::read(fingers);
        let last = self.history[self.written.wrapping_sub(1) % HISTORY];
        let dt = if self.updated_ns == 0 {
            0.
        } else {
            now.wrapping_sub(self.updated_ns) as f32 / 1e9
        };
        if current.count != 0 && current.count == self.last.count && !self.moved {
            self.moved = current.points[..current.count]
                .iter()
                .zip(&self.origin)
                .any(|([x, y], [ox, oy])| (x - ox).abs() > SLOP || (y - oy).abs() > SLOP);
            if !self.moved {
                current = self.last;
            }
        }
        let changed = current.points != self.last.points || current.count != self.last.count;
        let press = last.kind == Kind::Touch && last.count == 1 && dt > 0.5 && self.tap_allowed;
        if !self.force && !changed && !press {
            return;
        }

        let mut entry = Record {
            sample: last.sample.wrapping_add(1),
            context: last.context,
            ..Record::EMPTY
        };
        self.force = false;
        if current.count != 0 {
            if self.last.count == 0 {
                entry.context = entry.context.wrapping_add(1);
                entry.kind = Kind::Touch;
                self.origin = current.points;
                self.moved = false;
                if last.kind != Kind::Cancel {
                    entry.attributes = NEW_TOUCH;
                    self.tap_allowed = true;
                }
            } else if current.count != self.last.count {
                // Force another sample even if the remaining fingers lift
                // before the next read. A fresh tap must follow an Idle.
                entry.kind = Kind::Cancel;
                self.force = true;
                self.tap_allowed = false;
                current = Contacts::EMPTY;
            } else if changed {
                entry.motion(&current, &self.last, dt);
                self.pan_dt = dt;
            } else if last.kind == Kind::Touch {
                entry.kind = Kind::Press;
            }
        } else if self.last.count != 0 {
            match last.kind {
                Kind::Touch if !self.tap_allowed => entry.kind = Kind::Cancel,
                Kind::Touch => {
                    entry.kind = Kind::Tap;
                    current = self.last;
                    if self.tap_ns != 0 && now.wrapping_sub(self.tap_ns) < 350_000_000 {
                        entry.attributes = DOUBLE_TAP;
                    }
                    self.tap_ns = now;
                }
                Kind::Pan => {
                    entry.end_pan(last.delta, self.pan_dt + dt);
                    if entry.kind == Kind::Swipe {
                        current = self.last;
                    }
                }
                Kind::Press | Kind::Tap | Kind::Swipe | Kind::Pinch | Kind::Rotate => {
                    entry.kind = Kind::Complete
                }
                Kind::Idle | Kind::Cancel | Kind::Complete => {}
            }
            self.force = entry.kind != Kind::Idle;
        } else if matches!(last.kind, Kind::Complete | Kind::Cancel) {
            entry.context = entry.context.wrapping_add(1);
        }

        entry.center = current.center;
        entry.count = current.count as i32;
        entry.points = current.points;
        self.last = current;
        self.updated_ns = now;
        self.history[self.written % HISTORY] = entry;
        self.written = self.written.wrapping_add(1);

        let budget = self.log_budget.get_or_insert_with(|| {
            if std::env::var_os("DM_TOUCH_LOG").is_some() {
                500
            } else {
                0
            }
        });
        if *budget > 0 {
            entry.log();
            *budget -= 1;
        }
    }

    /// The caller provides space for min(n, 16) possibly unaligned records.
    pub(crate) unsafe fn fill(
        &mut self,
        fingers: &mut [GestureFinger; 16],
        out: *mut u8,
        n: i32,
        now_ns: u64,
    ) -> i32 {
        if n <= 0 || out.is_null() {
            return 0;
        }
        self.sample(fingers, now_ns);
        let count = self.written.min(HISTORY).min(n as usize);
        for i in 0..count {
            let record = self.history[(self.written - 1 - i) % HISTORY];
            // SAFETY: i < count and the 96-byte Record contains no padding.
            unsafe { out.cast::<Record>().add(i).write_unaligned(record) }
        }
        count as i32
    }
}
