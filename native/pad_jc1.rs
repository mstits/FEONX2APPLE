// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Original Joy-Cons over nonexclusive macOS Bluetooth Classic HID.
//! IOHID callbacks, pad membership and timers share the main run loop. The
//! serial writer owns its packets and device retains. Only haptics use a lock.
use crate::metal_library::{Id, objc_getClass, objc_msgSend, sel_registerName, send, string};
use crate::pad_jc1_proto::*;
use crate::pad_pro_proto::PadPro;
use std::{
    cell::{Cell, RefCell, UnsafeCell},
    ffi::{c_char, c_void},
    ptr::{null, null_mut},
    rc::{Rc, Weak},
    sync::{LazyLock, Mutex},
};

type Text = *const c_char;
type Object = *const c_void;
type Task = unsafe extern "C" fn(Id);
type Match = unsafe extern "C" fn(Id, i32, Id, Id);
type Report = unsafe extern "C" fn(Id, i32, Id, u32, u32, *mut u8, isize);
const SECOND: u64 = 1_000_000_000;
const PLAYERS: usize = 8;
const RAILS: [u64; 2] = [3 << 24, 3 << 26];

unsafe extern "C" {
    fn now_ns() -> u64;
    fn dm_log(format: Text, ...);
    fn getenv(key: Text) -> *mut c_char;
    fn atoi(text: Text) -> i32;
    fn jc1pad_player(p: Id) -> i32;
    fn jc1pad_read(p: Id);
    fn jc1pad_attach(p: Id);
    fn jc1pad_detach(p: Id);
    fn jc1pad_blocked() -> i32;
    fn jc1_models_changed();
    fn dm_joy_attach(player: i32, sides: u32);
    fn dm_joy_set(player: i32, side: i32, b: u64, x: i32, y: i32);
    fn dm_joy_npad(player: i32, side: i32) -> u32;
    fn dm_motion_clear_hid(player: i32);
    fn dm_motion_clear_joy(player: i32, side: i32);
    fn dm_motion_set_joy(player: i32, side: i32, acc: *const f32, rot: *const f32, t: u64);
    fn dm_motion_set_hid(player: i32, acc: *const f32, rot: *const f32, t: u64);

    fn CFRetain(object: Object) -> Object;
    fn CFRelease(object: Object);
    static kCFBooleanTrue: Object;
    static kCFRunLoopCommonModes: Object;
    fn CFRunLoopGetMain() -> Id;
    fn IOHIDManagerCreate(allocator: Object, options: u32) -> Id;
    fn IOHIDManagerSetDeviceMatchingMultiple(manager: Id, matching: Object);
    fn IOHIDManagerRegisterDeviceMatchingCallback(manager: Id, cb: Option<Match>, ctx: Id);
    fn IOHIDManagerRegisterDeviceRemovalCallback(manager: Id, cb: Option<Match>, ctx: Id);
    fn IOHIDManagerScheduleWithRunLoop(manager: Id, run_loop: Id, mode: Object);
    fn IOHIDManagerUnscheduleFromRunLoop(manager: Id, run_loop: Id, mode: Object);
    fn IOHIDManagerOpen(manager: Id, options: u32) -> i32;
    fn IOHIDDeviceGetProperty(dev: Object, key: Object) -> Object;
    fn IOHIDDeviceOpen(dev: Object, flags: u32) -> i32;
    fn IOHIDDeviceClose(dev: Object, flags: u32) -> i32;
    fn IOHIDDeviceSetReport(dev: Object, kind: u32, id: isize, bytes: *const u8, n: isize) -> i32;
    fn IOHIDDeviceRegisterInputReportCallback(
        dev: Id,
        bytes: *mut u8,
        n: isize,
        cb: Option<Report>,
        ctx: Id,
    );

    static _dispatch_main_q: u8;
    static _dispatch_source_type_timer: u8;
    fn dispatch_queue_create(label: Text, attr: Id) -> Id;
    fn dispatch_async_f(queue: Id, ctx: Id, task: Task);
    fn dispatch_sync_f(queue: Id, ctx: Id, task: Task);
    fn dispatch_after_f(when: u64, queue: Id, ctx: Id, task: Task);
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_source_create(kind: *const u8, handle: usize, mask: usize, queue: Id) -> Id;
    fn dispatch_source_set_timer(timer: Id, when: u64, interval: u64, leeway: u64);
    fn dispatch_source_set_event_handler_f(timer: Id, handler: Task);
    fn dispatch_resume(source: Id);
    fn dispatch_suspend(source: Id);
}

macro_rules! log {
    ($fmt:literal $(,$arg:expr)* $(,)?) => {{
        let fmt = concat!("[dm] ", $fmt, "\0");
        unsafe { dm_log(fmt.as_ptr().cast() $(, $arg)*) }
    }};
}

fn main_queue() -> Id {
    (&raw const _dispatch_main_q).cast_mut().cast()
}
fn timer(interval: u64, leeway: u64, task: Task) -> Id {
    unsafe {
        let t = dispatch_source_create(&raw const _dispatch_source_type_timer, 0, 0, main_queue());
        dispatch_source_set_timer(t, dispatch_time(0, interval as i64), interval, leeway);
        dispatch_source_set_event_handler_f(t, task);
        t
    }
}

#[derive(Default)]
struct Host {
    devices: RefCell<Vec<Rc<Device>>>,
    pads: RefCell<Vec<Rc<Pad>>>,
    manager: Cell<Id>,
    writer: Cell<Id>,
    rumble_timer: Cell<Id>,
    watchdog_timer: Cell<Id>,
    next: Cell<usize>,
    prefer: Cell<usize>,
    log: Cell<i32>,
    merge: Cell<bool>,
    inactive: Cell<bool>,
}
thread_local! { static HOST: Host = Host::default(); }
impl Host {
    fn lookup(&self, ctx: Id) -> Option<Rc<Device>> {
        self.devices
            .borrow()
            .iter()
            .find(|d| d.id == ctx as usize)
            .cloned()
    }
    fn new_pad(&self) -> Rc<Pad> {
        let p = Rc::new(Pad {
            player: Cell::new(-1),
            ..Pad::default()
        });
        self.pads.borrow_mut().insert(0, p.clone());
        if self.pads.borrow().len() == 1 {
            unsafe { dispatch_resume(self.rumble_timer.get()) };
        }
        p
    }
    fn release(&self, player: i32, side: i32) {
        if !self.merge.get() && player >= 0 {
            unsafe {
                dm_joy_set(player, side, 0, 0, 0);
                dm_motion_clear_joy(player, side);
            }
        }
    }
}

#[derive(Default)]
struct Pad {
    sides: RefCell<[Option<Rc<Device>>; 2]>,
    player: Cell<i32>,
    alone: Cell<bool>,
    told: Cell<u32>,
}

#[derive(Default, Copy, Clone, PartialEq, Eq)]
enum Gesture {
    #[default]
    None,
    Split,
    Join,
}
#[derive(Default, Copy, Clone)]
struct Hold {
    kind: Gesture,
    since: u64,
    done: bool,
}
impl Hold {
    fn ready(self, kind: Gesture, now: u64) -> bool {
        self.kind == kind && !self.done && now.wrapping_sub(self.since) >= 3 * SECOND
    }
}

struct Device {
    hid: Object,
    id: usize,
    side: usize,
    // IOHID writes only to this buffer, until callback unregistration.
    report: UnsafeCell<[u8; 512]>,
    pad: RefCell<Weak<Pad>>,
    counter: Cell<u8>,
    have: Cell<bool>,
    home: Cell<bool>,
    buttons: Cell<u64>,
    axes: Cell<[i32; 2]>,
    unit: RefCell<Unit>,
    stick: RefCell<PadPro>,
    steps: Cell<usize>,
    asked: Cell<u64>,
    wait: Cell<u64>,
    logged: Cell<u64>,
    quiet_said: Cell<bool>,
    lights: Cell<Option<u8>>,
    rumble_off: Cell<u8>,
    hold: Cell<Hold>,
}

impl Drop for Device {
    fn drop(&mut self) {
        unsafe { CFRelease(self.hid) };
    }
}

struct Packet {
    hid: Object,
    pid: i32,
    log: bool,
    report: [u8; 49],
}

unsafe extern "C" fn write_packet(ctx: Id) {
    // Queued from Device::write. The device may have been removed since.
    let p = unsafe { Box::from_raw(ctx.cast::<Packet>()) };
    let r = &p.report;
    let result = unsafe { IOHIDDeviceSetReport(p.hid, 1, r[0].into(), r.as_ptr(), 49) };
    if result != 0 && p.log {
        log!(
            "[jc1] output report 0x%02x (subcommand 0x%02x) on pid 0x%04x failed: 0x%x",
            r[0] as i32,
            r[10] as i32,
            p.pid,
            result
        );
    }
    unsafe { CFRelease(p.hid) };
}

unsafe extern "C" fn next_step(ctx: Id) {
    HOST.with(|h| {
        if let Some(d) = h.lookup(ctx) {
            d.step(h)
        }
    });
}
impl Device {
    fn pid(&self) -> i32 {
        0x2006 + self.side as i32
    }
    fn name(&self) -> Text {
        if self.side == 1 {
            c"right".as_ptr()
        } else {
            c"left".as_ptr()
        }
    }
    fn pad(&self) -> Option<Rc<Pad>> {
        self.pad.borrow().upgrade()
    }
    fn next_counter(&self) -> u8 {
        self.counter.replace(self.counter.get().wrapping_add(1))
    }
    fn write(&self, h: &Host, report: [u8; 49]) {
        let packet = Box::new(Packet {
            hid: unsafe { CFRetain(self.hid) },
            pid: self.pid(),
            log: h.log.get() != 0,
            report,
        });
        unsafe {
            dispatch_async_f(h.writer.get(), Box::into_raw(packet).cast(), write_packet);
        }
    }
    fn lights(&self, h: &Host) {
        let pl = self.pad().map_or(-1, |p| p.player());
        let id = if pl < 0 {
            u32::MAX
        } else {
            unsafe { dm_joy_npad(pl, self.side as i32) }
        };
        let pattern = led_pattern(if id < 8 { id as i32 } else { pl });
        if self.lights.replace(Some(pattern)) != Some(pattern) {
            self.write(h, output_report(self.next_counter(), 0x30, &[pattern]));
        }
    }
    fn step(&self, h: &Host) {
        let n = self.steps.get();
        if n == 0 {
            return;
        }
        self.steps.set(n - 1);
        // The light step consumes a counter of its own before the send.
        if let Some(report) = handshake_report(HANDSHAKE_SUBS + 1 - n, self.next_counter()) {
            self.write(h, report);
            // Pass the monotonically increasing id, never a borrowed pointer.
            unsafe {
                dispatch_after_f(
                    dispatch_time(0, 60_000_000),
                    main_queue(),
                    self.id as Id,
                    next_step,
                );
            }
        } else {
            self.lights.set(None);
            self.lights(h);
        }
    }
    fn handshake(&self, h: &Host) {
        if self.steps.get() != 0 {
            return;
        }
        self.steps.set(HANDSHAKE_SUBS + 1);
        self.asked.set(unsafe { now_ns() });
        if h.log.get() != 0 {
            log!(
                "[jc1] %s Joy-Con (pid 0x%04x): standard full mode, the 6-axis sensor, the vibration and the calibrations asked for",
                self.name(),
                self.pid()
            );
        }
        self.step(h);
    }
    fn leave(&self, h: &Host) {
        let Some(p) = self.pad.take().upgrade() else {
            return;
        };
        p.sides.borrow_mut()[self.side] = None;
        if p.bits() != 0 {
            p.sync(h);
            unsafe { jc1pad_read(p.id()) };
            return;
        }
        let pl = p.player.get();
        if pl >= 0 {
            if !h.merge.get() {
                h.release(pl, self.side as i32);
                unsafe { dm_joy_attach(pl, 0) };
            }
            unsafe { dm_motion_clear_hid(pl) };
        }
        h.pads.borrow_mut().retain(|other| !Rc::ptr_eq(other, &p));
        if h.pads.borrow().is_empty() {
            unsafe { dispatch_suspend(h.rumble_timer.get()) };
        }
        unsafe { jc1pad_detach(p.id()) };
    }
    fn enter(self: &Rc<Self>, p: &Rc<Pad>) {
        p.sides.borrow_mut()[self.side] = Some(self.clone());
        self.pad.replace(Rc::downgrade(p));
    }
    fn gesture(self: &Rc<Self>, p: &Pad, h: &Host, now: u64) {
        let b = self.buttons.get();
        let rails = RAILS[self.side];
        let kind = match p.bits() == 3 {
            true if b & rails == rails => Gesture::Split,
            false if b & rails == 0 && b & (1 << (6 + self.side)) != 0 => Gesture::Join,
            _ => Gesture::None,
        };
        if self.hold.get().kind != kind {
            self.hold.set(Hold {
                kind,
                since: now,
                done: false,
            });
        }
        if kind == Gesture::None || !self.hold.get().ready(kind, now) {
            return;
        }
        if kind == Gesture::Split {
            self.hold.set(Hold {
                done: true,
                ..self.hold.get()
            });
            let was = p.player();
            let new = h.new_pad();
            p.alone.set(true);
            new.alone.set(true);
            self.leave(h);
            self.enter(&new);
            unsafe { jc1pad_attach(new.id()) };
            new.sync(h);
            let suffix = if new.player() < 0 {
                c", once a button is pressed"
            } else {
                c""
            };
            log!(
                "[jc1] %s Joy-Con plays alone now (SL + SR held)%s; the other one stays player %d",
                self.name(),
                suffix.as_ptr(),
                was + 1
            );
            return;
        }
        let other = h
            .devices
            .borrow()
            .iter()
            .find(|d| {
                d.side != self.side
                    && d.pad().is_some_and(|pad| pad.bits() != 3)
                    && d.hold.get().ready(Gesture::Join, now)
            })
            .cloned();
        let Some(other) = other else {
            return;
        };
        for d in [self, &other] {
            d.hold.set(Hold {
                done: true,
                ..d.hold.get()
            });
        }
        let Some(partner) = other.pad() else {
            return;
        };
        let rank = |p: i32| if p < 0 { PLAYERS as i32 } else { p };
        let (mover, stay) = if rank(p.player()) > rank(partner.player()) {
            (self, partner)
        } else if let Some(p) = self.pad() {
            (&other, p)
        } else {
            return;
        };
        stay.alone.set(false);
        mover.leave(h);
        mover.enter(&stay);
        stay.sync(h);
        unsafe { jc1pad_read(stay.id()) };
        log!(
            "[jc1] left and right Joy-Con play as one pair now (L + R held): player %d",
            stay.player() + 1
        );
    }
}

impl Pad {
    fn id(&self) -> Id {
        std::ptr::from_ref(self).cast_mut().cast()
    }
    fn player(&self) -> i32 {
        unsafe { jc1pad_player(self.id()) }
    }
    fn bits(&self) -> u32 {
        let s = self.sides.borrow();
        u32::from(s[0].is_some()) | u32::from(s[1].is_some()) << 1
    }
    fn sync(&self, h: &Host) {
        let pl = self.player();
        let sides = self.bits();
        let flags = sides | if self.alone.get() { 8 } else { 0 };
        let old = self.player.get();
        let told = self.told.get();
        if pl != old || flags != told {
            if !h.merge.get() {
                if old >= 0 && old != pl {
                    unsafe { dm_joy_attach(old, 0) };
                }
                if pl >= 0 {
                    unsafe { dm_joy_attach(pl, flags) };
                }
                for k in 0..2 {
                    if told & !sides & (1 << k) != 0 {
                        h.release(pl, k);
                    }
                }
            }
            self.player.set(pl);
            self.told.set(flags);
        }
        for d in self.sides.borrow().iter().flatten() {
            if d.steps.get() == 0 {
                d.lights(h);
            }
        }
    }
    fn state(&self) -> (bool, u64, [i32; 4]) {
        let sides = self.sides.borrow();
        let [l, r] = sides
            .each_ref()
            .map(|d| d.as_ref().filter(|d| d.have.get()));
        match (l, r) {
            (Some(l), Some(r)) => {
                let [lx, ly] = l.axes.get();
                let [rx, ry] = r.axes.get();
                (
                    true,
                    (l.buttons.get() | r.buttons.get()) & 0xffff,
                    [lx, ly, rx, ry],
                )
            }
            (Some(d), None) | (None, Some(d)) => {
                let [x, y] = d.axes.get();
                let b = d.buttons.get();
                let mut m = b & 0xfc0;
                // Left Down/Left/Right/Up or right X/A/Y/B become A/B/X/Y.
                let order = if d.side == 1 {
                    [2, 0, 3, 1]
                } else {
                    [15, 12, 14, 13]
                };
                for (i, bit) in order.into_iter().enumerate() {
                    m |= ((b >> bit) & 1) << i;
                }
                if b & 0x0500_0000 != 0 {
                    m |= 1 << 6;
                }
                if b & 0x0a00_0000 != 0 {
                    m |= 1 << 7;
                }
                if b & 0x30 != 0 {
                    m |= 1 << 4;
                }
                (
                    true,
                    m,
                    if d.side == 1 {
                        [y, -x, 0, 0]
                    } else {
                        [-y, x, 0, 0]
                    },
                )
            }
            _ => (false, 0, [0; 4]),
        }
    }
}

// The controller registry borrows these opaque handles from attach through
// detach, on the same run loop. A callback may read state synchronously.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn jc1pad_name(p: Id) -> Text {
    match unsafe { &*p.cast::<Pad>() }.bits() {
        3 => c"Joy-Con (L/R)".as_ptr(),
        2 => c"Joy-Con (R)".as_ptr(),
        _ => c"Joy-Con (L)".as_ptr(),
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn jc1_pad_state(p: Id, buttons: *mut u64, sticks: *mut i32) -> i32 {
    let (have, b, s) = unsafe { &*p.cast::<Pad>() }.state();
    unsafe {
        buttons.write(b);
        sticks.cast::<[i32; 4]>().write(s);
    }
    have.into()
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn jc1pad_buttons(
    p: Id,
    home: *mut i32,
    a: *mut i32,
    b: *mut i32,
    can: *mut i32,
) {
    let sides = unsafe { &*p.cast::<Pad>() }.sides.borrow();
    let right = sides[1].as_ref().filter(|d| d.have.get());
    let m = right.map_or(0, |d| d.buttons.get());
    unsafe {
        home.write(sides.iter().flatten().any(|d| d.home.get()).into());
        can.write(right.is_some().into());
        a.write((m & 1) as i32);
        b.write(((m >> 1) & 1) as i32);
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn jc1_sync_all() {
    HOST.with(|h| {
        for p in h.pads.borrow().clone() {
            p.sync(h)
        }
    });
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_jc1_active(on: i32) {
    HOST.with(|h| {
        h.inactive.set(on == 0);
        if on == 0 {
            for p in h.pads.borrow().iter() {
                let pl = p.player();
                if pl >= 0 {
                    unsafe { dm_motion_clear_hid(pl) };
                    h.release(pl, 0);
                    h.release(pl, 1);
                }
            }
        }
    });
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn jc1_manager_active() -> i32 {
    HOST.with(|h| (!h.manager.get().is_null()).into())
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn jc1_gc_unread(c: Id) -> i32 {
    HOST.with(|h| {
        if h.manager.get().is_null() {
            return 0;
        }
        let mask = unsafe {
            let k = send!(c, c"productCategory"; Id);
            if !send!(k, c"hasPrefix:", Id => string(c"Nintendo Switch Joy-Con ("); bool) {
                return 0;
            }
            if send!(k, c"hasSuffix:", Id => string(c"(L)"); bool) {
                1
            } else if send!(k, c"hasSuffix:", Id => string(c"(R)"); bool) {
                2
            } else {
                3
            }
        };
        h.devices
            .borrow()
            .iter()
            .any(|d| d.have.get() && mask & (1 << d.side) != 0)
            .into()
    })
}

static RUMBLE: LazyLock<Mutex<[RumbleHold; PLAYERS]>> = LazyLock::new(Mutex::default);
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_jc1_rumble(s: Object) {
    let Some(s) = (unsafe { s.cast::<Snapshot>().as_ref() }) else {
        return;
    };
    if let Some(hold) = RUMBLE.lock().unwrap().get_mut(s.player as usize) {
        hold.set(s.motor);
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn jc1_rumble_clear_all() {
    *RUMBLE.lock().unwrap() = Default::default();
}
unsafe extern "C" fn rumble_tick(_: Id) {
    HOST.with(|h| {
        let mut taken = [None; PLAYERS];
        for p in h.pads.borrow().iter() {
            let pl = p.player() as usize;
            let motors = taken
                .get_mut(pl)
                .map(|v| *v.get_or_insert_with(|| RUMBLE.lock().unwrap()[pl].take()));
            for d in p.sides.borrow().iter().flatten() {
                if d.steps.get() != 0 {
                    continue;
                }
                let v = motors
                    .map(|m| Vibration::pick(m, d.side, p.bits() == 3))
                    .unwrap_or_default();
                if v.on() {
                    d.rumble_off.set(3);
                } else if d.rumble_off.get() != 0 {
                    d.rumble_off.set(d.rumble_off.get() - 1);
                } else {
                    continue;
                }
                let encoded = v.encode();
                let mut report = [0; 49];
                report[..10].copy_from_slice(&rumble_report(d.next_counter(), encoded, encoded));
                d.write(h, report);
            }
        }
    });
}

unsafe extern "C" fn models_changed(_: Id) {
    unsafe { jc1_models_changed() };
}

impl Device {
    fn calibrate(&self, h: &Host, r: &[u8]) {
        let mut u = self.unit.borrow_mut();
        if u.calibrate(r) {
            if h.log.get() != 0 {
                let [x, y, z] = u.gyro_scale.map(f64::from);
                let [a, b, c] = u.origin.map(f64::from);
                log!(
                    "[jc1] %s Joy-Con: factory IMU calibration read (gyro %.4f/%.4f/%.4f deg/s per count, origin %.0f/%.0f/%.0f counts)",
                    self.name(),
                    x,
                    y,
                    z,
                    a,
                    b,
                    c
                );
            }
        } else {
            let mut stick = self.stick.borrow_mut();
            let k = self.side;
            if stick.spi_reply(r) & (1 << k) != 0 && h.log.get() != 0 {
                let source = if stick.cal[k] == 2 {
                    c"user's"
                } else {
                    c"factory's"
                };
                let [x0, x1] = stick.reach[2 * k];
                let [y0, y1] = stick.reach[2 * k + 1];
                log!(
                    "[jc1] %s Joy-Con: stick calibration from the %s: rest %d %d, reach %d-%d %d-%d",
                    self.name(),
                    source.as_ptr(),
                    stick.rest[2 * k],
                    stick.rest[2 * k + 1],
                    x0,
                    x1,
                    y0,
                    y1
                );
            }
        }
    }
    fn input(self: &Rc<Self>, h: &Host, r: &[u8]) {
        let now = unsafe { now_ns() };
        if !self.have.replace(true) {
            log!(
                "[jc1] %s Joy-Con (pid 0x%04x): reports arriving, read here (buttons, stick, motion, rumble, lights)",
                self.name(),
                self.pid()
            );
            unsafe { dispatch_async_f(main_queue(), null_mut(), models_changed) };
        }
        self.home.set(r[4] & 16 != 0);
        // The full report has Pro Controller positions plus SL/SR. Keep
        // only the buttons and axes belonging to this physical half.
        let k = self.side;
        if let Some((b, axes)) = self.stick.borrow_mut().decode(r) {
            let rail = r[5 - 2 * k];
            let mut buttons = b & [0xf950, 0x06af][k];
            buttons |= u64::from(rail & 0x10) << (21 + 2 * k);
            buttons |= u64::from(rail & 0x20) << (19 + 2 * k);
            self.buttons.set(buttons);
            self.axes.set([axes[2 * k], axes[2 * k + 1]]);
        }
        let mut samples = [Sample::default(); 3];
        let n = self.unit.borrow_mut().input(r, k == 0, now, &mut samples);
        if n > 0 {
            self.quiet_said.set(false);
            if self.unit.borrow().calibrated {
                self.wait.set(SECOND);
            }
        }
        if h.log.get() >= 3 && now.wrapping_sub(self.logged.get()) > SECOND {
            self.logged.set(now);
            let [ax, ay, az, gx, gy, gz] = counts::<6>(&r[37..]).map(i32::from);
            let u = self.unit.borrow();
            let [x, y, z] = u.origin.map(f64::from);
            let [a, b, c] = u.bias().map(f64::from);
            log!(
                "[jc1] %s Joy-Con raw: accel %d/%d/%d gyro %d/%d/%d counts (origin %.0f/%.0f/%.0f, the rest offset %.0f/%.0f/%.0f)",
                self.name(),
                ax,
                ay,
                az,
                gx,
                gy,
                gz,
                x,
                y,
                z,
                a,
                b,
                c
            );
        }
        let Some(p) = self.pad() else {
            return;
        };
        unsafe { jc1pad_read(p.id()) };
        p.sync(h);
        let pl = p.player();
        if pl >= 0 && !h.inactive.get() && unsafe { jc1pad_blocked() } == 0 {
            if !h.merge.get() {
                let [x, y] = self.axes.get();
                unsafe { dm_joy_set(pl, k as i32, self.buttons.get(), x, y) };
                for s in &samples[..n] {
                    unsafe {
                        dm_motion_set_joy(pl, k as i32, s.acc.as_ptr(), s.rot.as_ptr(), s.ns)
                    };
                }
            }
            let alone = p.bits() != 3;
            let preferred = h.prefer.get();
            let live = |side: usize| {
                p.sides.borrow()[side]
                    .as_ref()
                    .is_some_and(|d| d.unit.borrow().live(now))
            };
            let merged = if live(preferred) || !live(1 - preferred) {
                preferred
            } else {
                1 - preferred
            };
            if alone || merged == k {
                let rotate = |[x, y, z]: [f32; 3]| {
                    if !alone {
                        [x, y, z]
                    } else if k == 1 {
                        [y, -x, z]
                    } else {
                        [-y, x, z]
                    }
                };
                for s in &samples[..n] {
                    let (acc, rot) = (rotate(s.acc), rotate(s.rot));
                    unsafe { dm_motion_set_hid(pl, acc.as_ptr(), rot.as_ptr(), s.ns) };
                }
            }
            if h.log.get() == 2 && n > 0 && now.wrapping_sub(self.logged.get()) > SECOND {
                self.logged.set(now);
                let [ax, ay, az] = samples[n - 1].acc.map(f64::from);
                let [x, y, z] = samples[n - 1].rot.map(|v| f64::from(v * 57.2958));
                log!(
                    "[jc1] %s Joy-Con frame: gravity %+.2f %+.2f %+.2f G (vertical, top up = 0 -1 0), turning %+.1f %+.1f %+.1f deg/s",
                    self.name(),
                    ax,
                    ay,
                    az,
                    x,
                    y,
                    z
                );
            }
        }
        if !h.merge.get() {
            self.gesture(&p, h, now);
        }
    }
}

unsafe extern "C" fn report(
    ctx: Id,
    result: i32,
    _: Id,
    kind: u32,
    id: u32,
    bytes: *mut u8,
    n: isize,
) {
    if result != 0 || kind != 0 || n <= 0 || bytes.is_null() {
        return;
    }
    HOST.with(|h| {
        let Some(d) = h.lookup(ctx) else {
            return;
        };
        // Copy the input before calling a potentially reentrant front end.
        // Full-state reports require 49 bytes. SPI replies include their
        // declared payload (up to 255 bytes after a 20-byte prefix).
        let mut r = [0u8; 275];
        let size = (n as usize).min(r.len());
        let r = &mut r[..size];
        unsafe { bytes.copy_to_nonoverlapping(r.as_mut_ptr(), size) };
        match id {
            0x21 => d.calibrate(h, r),
            0x30 if r.len() >= 49 && r[0] == 0x30 => d.input(h, r),
            _ => {}
        }
    });
}

unsafe extern "C" fn found(_: Id, result: i32, _: Id, hid: Id) {
    if result != 0 {
        return;
    }
    let pid = unsafe {
        if IOHIDDeviceGetProperty(hid, string(c"GCSyntheticDevice")) == kCFBooleanTrue {
            return;
        }
        let v = IOHIDDeviceGetProperty(hid, string(c"ProductID"));
        send!(v.cast_mut(), c"intValue"; i32)
    };
    if !matches!(pid, 0x2006 | 0x2007) {
        return;
    }
    HOST.with(|h| connect(h, hid, pid));
}

fn connect(h: &Host, hid: Id, pid: i32) {
    if h.devices.borrow().iter().any(|d| d.hid == hid) {
        return;
    }
    let id = h.next.get().wrapping_add(1);
    h.next.set(id);
    let d = Rc::new(Device {
        hid: unsafe { CFRetain(hid) },
        id,
        side: usize::from(pid == 0x2007),
        report: UnsafeCell::new([0; 512]),
        pad: RefCell::default(),
        counter: Cell::new(0),
        have: Cell::new(false),
        home: Cell::new(false),
        buttons: Cell::new(0),
        axes: Cell::default(),
        unit: RefCell::default(),
        stick: RefCell::default(),
        steps: Cell::new(0),
        asked: Cell::new(0),
        wait: Cell::new(SECOND),
        logged: Cell::new(0),
        quiet_said: Cell::new(false),
        lights: Cell::new(None),
        rumble_off: Cell::new(0),
        hold: Cell::default(),
    });
    let result = unsafe {
        IOHIDDeviceRegisterInputReportCallback(
            hid,
            d.report.get().cast(),
            512,
            Some(report),
            id as Id,
        );
        IOHIDDeviceOpen(hid, 0)
    };
    if result != 0 {
        log!(
            "[RED] Joy-Con: IOHIDDeviceOpen failed (0x%x); pid 0x%04x stays with GameController (no motion)",
            result,
            pid
        );
        unsafe {
            IOHIDDeviceRegisterInputReportCallback(
                hid,
                d.report.get().cast(),
                512,
                None,
                null_mut(),
            )
        };
        return;
    }
    h.devices.borrow_mut().insert(0, d.clone());
    let existing = h
        .pads
        .borrow()
        .iter()
        .filter(|p| !p.alone.get())
        .take(64)
        .find(|p| !h.merge.get() && p.bits() == 2 - d.side as u32)
        .cloned();
    let paired = existing.is_some();
    let p = existing.unwrap_or_else(|| h.new_pad());
    d.enter(&p);
    let suffix = if paired {
        c": paired with the other one"
    } else {
        c""
    };
    log!("[jc1] %s Joy-Con connected%s", d.name(), suffix.as_ptr());
    if paired {
        p.sync(h);
        unsafe { jc1pad_read(p.id()) };
    } else {
        unsafe { jc1pad_attach(p.id()) };
    }
    d.handshake(h);
}

unsafe extern "C" fn drained(_: Id) {}
unsafe extern "C" fn removed(_: Id, _: i32, _: Id, hid: Id) {
    HOST.with(|h| {
        let at = h.devices.borrow().iter().position(|d| d.hid == hid);
        let Some(at) = at else {
            return;
        };
        let d = h.devices.borrow_mut().remove(at);
        log!("[jc1] %s Joy-Con gone", d.name());
        unsafe {
            IOHIDDeviceRegisterInputReportCallback(
                hid,
                d.report.get().cast(),
                512,
                None,
                null_mut(),
            );
            dispatch_sync_f(h.writer.get(), null_mut(), drained);
            IOHIDDeviceClose(hid, 0);
        }
        d.leave(h);
        drop(d);
        unsafe { jc1_models_changed() };
    });
}

unsafe extern "C" fn watchdog(_: Id) {
    let now = unsafe { now_ns() };
    HOST.with(|h| {
        for d in h.devices.borrow().iter() {
            if d.steps.get() != 0 {
                continue;
            }
            d.lights(h);
            let wait = d.wait.get();
            if d.unit.borrow().quiet(d.asked.get(), wait, now) {
                if !d.quiet_said.replace(true) || h.log.get() != 0 {
                    log!(
                        "[jc1] %s Joy-Con: no sensor data for %.0f s: asking for the sensor again",
                        d.name(),
                        wait as f64 / 1e9
                    );
                }
            } else if d.unit.borrow().calibrated || now.wrapping_sub(d.asked.get()) < wait {
                continue;
            } else if h.log.get() != 0 {
                log!(
                    "[jc1] %s Joy-Con: no calibration reply: asking again",
                    d.name()
                );
            }
            d.wait.set((wait * 2).min(8 * SECOND));
            d.handshake(h);
        }
    });
}

fn matching() -> Id {
    unsafe {
        let number = objc_getClass(c"NSNumber".as_ptr());
        let dict = objc_getClass(c"NSDictionary".as_ptr());
        let names = [string(c"VendorID"), string(c"ProductID")];
        let matches = [0x2006, 0x2007].map(|pid| {
            let values = [0x057e, pid].map(|n| send!(number, c"numberWithInt:", i32 => n; Id));
            send!(dict, c"dictionaryWithObjects:forKeys:count:",
                *const Id => values.as_ptr(), *const Id => names.as_ptr(), usize => 2; Id)
        });
        send!(objc_getClass(c"NSArray".as_ptr()), c"arrayWithObjects:count:",
            *const Id => matches.as_ptr(), usize => 2; Id)
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_jc1_start(merge: i32) {
    HOST.with(|h| start(h, merge));
}

fn start(h: &Host, merge: i32) {
    unsafe {
        let enabled = getenv(c"DM_JC1".as_ptr());
        if !enabled.is_null() && atoi(enabled) == 0 {
            return;
        }
        h.merge.set(merge != 0);
        let log = getenv(c"DM_JC1_LOG".as_ptr());
        h.log.set(if log.is_null() { 0 } else { atoi(log) });
        let side = getenv(c"DM_JC1_SIDE".as_ptr());
        h.prefer.set(usize::from(
            side.is_null() || !matches!(*side as u8, b'L' | b'l'),
        ));
        h.writer
            .set(dispatch_queue_create(c"dm.jc1.out".as_ptr(), null_mut()));
        h.rumble_timer
            .set(timer(15_000_000, 1_000_000, rumble_tick));
        let m = IOHIDManagerCreate(null(), 0);
        h.manager.set(m);
        if m.is_null() {
            return;
        }
        IOHIDManagerSetDeviceMatchingMultiple(m, matching());
        IOHIDManagerRegisterDeviceMatchingCallback(m, Some(found), null_mut());
        IOHIDManagerRegisterDeviceRemovalCallback(m, Some(removed), null_mut());
        IOHIDManagerScheduleWithRunLoop(m, CFRunLoopGetMain(), kCFRunLoopCommonModes);
        let result = IOHIDManagerOpen(m, 0);
        if result != 0 {
            dm_log(c"[dm] [RED] Joy-Con: cannot open the HID manager (0x%x); Joy-Cons play through GameController, without motion".as_ptr(),result);
            IOHIDManagerUnscheduleFromRunLoop(m, CFRunLoopGetMain(), kCFRunLoopCommonModes);
            CFRelease(m);
            h.manager.set(null_mut());
            return;
        }
        h.watchdog_timer.set(timer(SECOND, 100_000_000, watchdog));
        dispatch_resume(h.watchdog_timer.get());
    }
}
