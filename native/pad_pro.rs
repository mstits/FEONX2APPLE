// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Passive macOS HID motion and Switch Pro stick fallback (motion_pro_mac.h).
//! HID callbacks, GameController and the expiry timer share the main run loop.
//! Never hold a registry borrow across a callback into the controller registry.
use crate::{
    metal_library::{Id, objc_getClass, objc_msgSend, sel_registerName, send, string},
    pad_pro_proto::{PadPro, ProMotion, STALE_NS, STICK_MAX, pro_live},
};
use std::{
    cell::RefCell,
    ffi::{CStr, CString, c_char, c_void},
    ptr::{self, null, null_mut},
};

type Text = *const c_char;
type Ref = *const c_void;
type Found = unsafe extern "C" fn(Id, i32, Id, Id);
type Report = unsafe extern "C" fn(Id, i32, Id, u32, u32, *mut u8, isize);
type Changed = unsafe extern "C" fn();
type GcSticks = unsafe extern "C" fn(i32, *mut i32) -> i32;
type StickChanged = unsafe extern "C" fn(i32);

unsafe extern "C" {
    fn now_ns() -> u64;
    fn dm_log(fmt: Text, ...);
    fn dm_motion_clear_hid(player: i32);
    fn dm_motion_set_hid(player: i32, acc: *const f32, rot: *const f32, ns: u64);
    fn atoi(value: Text) -> i32;
    static _dispatch_main_q: u8;
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_after_f(when: u64, queue: Id, ctx: Id, callback: unsafe extern "C" fn(Id));
    static kCFRunLoopCommonModes: Ref;
    static kCFBooleanTrue: Ref;
    fn CFRunLoopGetMain() -> Id;
    fn CFRelease(value: Ref);
    fn CFRetain(value: Ref) -> Ref;
    fn CFGetTypeID(value: Ref) -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFNumberGetValue(value: Ref, ty: isize, dst: Id) -> u8;
    fn IOHIDManagerCreate(allocator: Ref, options: u32) -> Id;
    fn IOHIDManagerSetDeviceMatchingMultiple(manager: Id, keys: Ref);
    fn IOHIDManagerRegisterDeviceMatchingCallback(manager: Id, cb: Option<Found>, context: Id);
    fn IOHIDManagerRegisterDeviceRemovalCallback(manager: Id, cb: Option<Found>, context: Id);
    fn IOHIDManagerScheduleWithRunLoop(manager: Id, run: Id, mode: Ref);
    fn IOHIDManagerUnscheduleFromRunLoop(manager: Id, run: Id, mode: Ref);
    fn IOHIDManagerOpen(manager: Id, options: u32) -> i32;
    fn IOHIDDeviceGetProperty(hid: Ref, key: Ref) -> Ref;
    fn IOHIDDeviceRegisterInputReportCallback(
        hid: Id,
        buf: *mut u8,
        len: isize,
        cb: Option<Report>,
        ctx: Id,
    );
}
fn log(line: &str) {
    if let Ok(line) = CString::new(line) {
        unsafe { dm_log(c"[dm] %s".as_ptr(), line.as_ptr()) };
    }
}
fn now() -> u64 {
    unsafe { now_ns() }
}

struct Model {
    name: &'static str,
    vendor: i32,
    products: &'static [i32],
    report: u8,
    length: usize,
}
const PRO: usize = 0;
const DS4: usize = 1;
const U2W: usize = 2;
const MODELS: [Model; 3] = [
    Model {
        name: "Pro Controller",
        vendor: 0x057e,
        products: &[0x2009],
        report: 0x30,
        length: 49,
    },
    Model {
        name: "DualShock 4",
        vendor: 0x054c,
        products: &[0x05c4, 0x09cc],
        report: 0x11,
        length: 78,
    },
    Model {
        name: "8BitDo Ultimate 2 Wireless",
        vendor: 0x2dc8,
        products: &[0x6012],
        report: 1,
        length: 34,
    },
];

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn pro_model_of_controller(category: Text, vendor: Text) -> i32 {
    if !category.is_null() {
        match unsafe { CStr::from_ptr(category) }.to_bytes() {
            b"Switch Pro Controller" => return PRO as i32,
            b"DualShock 4" => return DS4 as i32,
            _ => {}
        }
    }
    if !vendor.is_null()
        && unsafe { CStr::from_ptr(vendor) }.to_bytes() == MODELS[U2W].name.as_bytes()
    {
        U2W as i32
    } else {
        -1
    }
}

const TRIGGER: i32 = STICK_MAX / 2;
const HOLD_NS: u64 = 150_000_000;
#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum Owner {
    #[default]
    GameController,
    Hid,
    Pinned,
}

#[derive(Default)]
struct Sticks {
    raw: [i32; 4],
    live: [bool; 4],
    since: [u64; 4],
    owner: [Owner; 2],
    reclaimed: [bool; 2],
    sent: [i32; 4],
    mask: i32,
}

impl Sticks {
    fn all_live(&self) -> bool {
        self.owner == [Owner::GameController; 2] && self.live == [true; 4]
    }
    fn reset_sent(&mut self) {
        self.sent = [0; 4];
        self.mask = 0;
    }
    fn nonzero_sent(&self) -> bool {
        self.mask != 0 && self.sent != [0; 4]
    }
    fn substitute(&self, axes: &mut [i32; 4]) -> i32 {
        let mut mask = 0;
        for (s, side) in axes.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            if self.owner[s] != Owner::GameController {
                mask |= 1 << s;
                *side = [self.raw[2 * s], self.raw[2 * s + 1]];
            }
        }
        mask
    }
    // Ask GameController only when a hold has matured, or to return a
    // recoverable stick. Neither idle nor fully pinned devices need polling.
    fn poll(&mut self, now: u64) -> Option<[bool; 4]> {
        let mut ready = [false; 4];
        for (a, hold) in ready.iter_mut().enumerate() {
            if self.live[a] || self.owner[a / 2] != Owner::GameController {
                continue;
            }
            if self.raw[a].abs() < TRIGGER {
                self.since[a] = 0
            } else if self.since[a] == 0 {
                self.since[a] = now
            } else {
                *hold = now.saturating_sub(self.since[a]) >= HOLD_NS
            }
        }
        (self.owner.contains(&Owner::Hid) || ready.contains(&true)).then_some(ready)
    }

    // None means a GameController read. A release re-arms that axis without
    // disturbing an ongoing hold on its partner. Reports can latch both axes
    // of a stick together, even when only one of them is silent.
    fn observe(&mut self, nz: [i32; 4], ready: Option<[bool; 4]>, seen: bool) {
        for (a, v) in nz.iter().enumerate() {
            if *v != 0 {
                self.live[a] = true;
                self.since[a] = 0;
            } else if ready.is_none() {
                self.live[a] = false;
            }
        }
        for s in 0..2 {
            let x = 2 * s;
            let y = x + 1;
            let side = ["left", "right"][s];
            let active = nz[x] != 0 || nz[y] != 0;
            let disagrees = seen
                && [x, y]
                    .into_iter()
                    .any(|a| nz[a] == 0 && self.raw[a].abs() >= TRIGGER);
            match self.owner[s] {
                Owner::Hid if active && !disagrees => {
                    self.owner[s] = Owner::GameController;
                    self.reclaimed[s] = true;
                    if ready.is_none() {
                        self.mask &= !(1 << s);
                        self.sent[x] = 0;
                        self.sent[y] = 0;
                    }
                    log(&format!(
                        "[hid] Pro Controller {side} stick: GameController active again; returning to GameController"
                    ));
                }
                Owner::GameController
                    if ready.is_some_and(|r| (r[x] && nz[x] == 0) || (r[y] && nz[y] == 0)) =>
                {
                    let pin = self.reclaimed[s] || active;
                    self.owner[s] = if pin { Owner::Pinned } else { Owner::Hid };
                    self.since[x] = 0;
                    self.since[y] = 0;
                    let message = if pin {
                        "keeping report 0x30 for this connection"
                    } else {
                        "reading from report 0x30"
                    };
                    log(&format!(
                        "[hid] Pro Controller {side} stick: GameController reads zero while HID moves; {message} (DM_PRO_STICKS=0 keeps GameController)"
                    ));
                }
                _ => {}
            }
        }
    }
    fn publish(&mut self) -> bool {
        let mut value = [0; 4];
        let mask = self.substitute(&mut value);
        if mask == self.mask && value == self.sent {
            return false;
        }
        self.mask = mask;
        self.sent = value;
        true
    }
}

struct Device {
    hid: Id,
    // Separately allocated so the registered address survives Vec growth.
    buffer: Vec<u8>,
    model: usize,
    warned: bool,
    heard: u64,
    motion: ProMotion,
    calibration: PadPro,
    sticks: Sticks,
}
impl Device {
    fn fresh(&self, t: u64) -> bool {
        self.calibration.seen && t >= self.heard && t - self.heard < STALE_NS
    }
}
#[derive(Clone, Copy)]
struct Pairing {
    bound: Id,
    player: i32,
    controllers: i32,
    slot: i32,
    seen: [i32; 2],
}
impl Pairing {
    const EMPTY: Self = Self {
        bound: null_mut(),
        player: -1,
        controllers: 0,
        slot: -1,
        seen: [-1; 2],
    };
}
struct State {
    devices: Vec<Device>,
    pair: [Pairing; 3],
    manager: Id,
    active: bool,
    gyro: bool,
    sticks: bool,
    timer: bool,
    changed: Option<Changed>,
    gc: Option<GcSticks>,
    notify: Option<StickChanged>,
}
impl State {
    fn device(&mut self, hid: Id) -> Option<&mut Device> {
        self.devices.iter_mut().find(|d| d.hid == hid)
    }
}
thread_local! {
    static STATE: RefCell<State> = const { RefCell::new(State {
        devices: Vec::new(),
        pair: [Pairing::EMPTY; 3],
        manager: null_mut(),
        active: true,
        gyro: true,
        sticks: true,
        timer: false,
        changed: None,
        gc: None,
        notify: None,
    }) };
}

fn notify(player: i32) {
    if let Some(cb) = STATE.with_borrow(|s| s.notify) {
        unsafe { cb(player) }
    }
}
fn arm(delay: u64) {
    if STATE.with_borrow_mut(|s| {
        if s.manager.is_null() || s.timer {
            return false;
        }
        s.timer = true;
        true
    }) {
        unsafe {
            dispatch_after_f(
                dispatch_time(0, delay as i64),
                (&raw const _dispatch_main_q).cast_mut().cast(),
                null_mut(),
                expire,
            )
        }
    }
}
unsafe extern "C" fn expire(_: Id) {
    enum Expiry {
        Rearm(u64),
        Release(i32),
    }
    let action = STATE.with_borrow_mut(|s| {
        s.timer = false;
        let g = s.pair[PRO];
        if !s.active || !s.sticks || g.player < 0 {
            return None;
        }
        let d = s.device(g.bound)?;
        if !d.sticks.nonzero_sent() {
            return None;
        }
        let t = now();
        if d.fresh(t) {
            return Some(Expiry::Rearm(STALE_NS - (t - d.heard)));
        }
        d.sticks.reset_sent();
        Some(Expiry::Release(g.player))
    });
    match action {
        Some(Expiry::Rearm(delay)) => arm(delay),
        Some(Expiry::Release(player)) => notify(player),
        None => {}
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn pro_sticks_enabled() -> i32 {
    STATE.with_borrow(|s| s.sticks.into())
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_pro_sticks(
    player: i32,
    nonzero: *const i32,
    st: *mut i32,
) -> i32 {
    STATE.with_borrow_mut(|s| {
        let g = s.pair[PRO];
        if !s.sticks || !s.active || g.player != player {
            return 0;
        }
        let Some(d) = s.device(g.bound) else { return 0 };
        if !nonzero.is_null() {
            let nz = unsafe { nonzero.cast::<[i32; 4]>().read() };
            d.sticks.observe(nz, None, d.calibration.seen);
        }
        if !d.fresh(now()) || st.is_null() {
            return 0;
        }
        d.sticks.substitute(unsafe { &mut *st.cast::<[i32; 4]>() })
    })
}
fn stick_update(hid: Id, player: i32, t: u64) {
    let Some((gc, ready)) = STATE.with_borrow_mut(|s| {
        let gc = s.gc?;
        let d = s.device(hid)?;
        (!d.sticks.all_live()).then(|| (gc, d.sticks.poll(t)))
    }) else {
        return;
    };
    let mut nz = [0; 4];
    if ready.is_some() && unsafe { gc(player, nz.as_mut_ptr()) } == 0 {
        return;
    }
    let change = STATE.with_borrow_mut(|s| {
        if s.pair[PRO].bound != hid || !s.active {
            return None;
        }
        let d = s.device(hid)?;
        if ready.is_some() {
            d.sticks.observe(nz, ready, d.calibration.seen)
        }
        d.sticks.publish().then(|| d.sticks.nonzero_sent())
    });
    if let Some(moving) = change {
        if moving {
            arm(STALE_NS)
        }
        notify(player);
    }
}

struct RoutingChange {
    gyro: bool,
    old: i32,
    player: i32,
    release: bool,
}

fn rebind(s: &mut State, m: usize, t: u64, taken: &mut u32) -> Option<RoutingChange> {
    let model = &MODELS[m];
    let g = s.pair[m];
    let mut n = 0;
    let mut bound = null_mut();
    for d in &s.devices {
        if d.model == m && pro_live(d.heard, t) {
            n += 1;
            bound = d.hid
        }
    }
    let mut p = if n == 1 && g.controllers == 1 {
        g.slot
    } else {
        -1
    };
    if s.gyro && (0..32).contains(&p) {
        if *taken & (1 << p) != 0 {
            p = -1
        } else {
            *taken |= 1 << p
        }
    }
    if p < 0 {
        bound = null_mut();
        if n != 0 && g.controllers != 0 && g.seen != [n, g.controllers] {
            let (name, c) = (model.name, g.controllers);
            if s.gyro {
                log(&format!(
                    "[hid] {name} raw motion: {n} HID devices sending reports / {c} controllers; cannot pair them uniquely, keeping GameController motion"
                ));
            } else if m == PRO && s.sticks {
                log(&format!(
                    "[hid] Pro Controller HID sticks: {n} HID devices sending reports / {c} controllers; cannot pair them uniquely, keeping GameController sticks"
                ));
            }
        }
    }
    s.pair[m].seen = [n, g.controllers];
    if g.bound == bound && g.player == p {
        return None;
    }
    let mut release = false;
    if m == PRO
        && let Some(old) = s.device(g.bound)
    {
        release = old.sticks.mask != 0;
        old.sticks = Sticks::default();
    }
    s.pair[m].bound = bound;
    s.pair[m].player = p;
    if let Some(d) = s.device(bound) {
        d.motion = ProMotion::default();
        if m == PRO {
            d.sticks = Sticks::default()
        }
    }
    Some(RoutingChange {
        gyro: s.gyro,
        old: g.player,
        player: p,
        release,
    })
}

// Only recently reporting devices count. Earlier models own a merged
// player's motion until they go silent, even if another model keeps sending.
fn route() {
    let t = now();
    let mut taken = 0u32;
    for (m, model) in MODELS.iter().enumerate() {
        let action = STATE.with_borrow_mut(|s| rebind(s, m, t, &mut taken));
        if let Some(RoutingChange {
            gyro,
            old,
            player: p,
            release,
        }) = action
        {
            if gyro && old >= 0 {
                unsafe { dm_motion_clear_hid(old) }
            }
            if gyro && p >= 0 {
                log(&format!(
                    "[hid] {} raw motion: player {} (passive HID 0x{:02x})",
                    model.name,
                    i64::from(p) + 1,
                    model.report
                ))
            }
            if release && old >= 0 {
                notify(old)
            }
        }
    }
}
fn changed() {
    if let Some(cb) = STATE.with_borrow(|s| s.changed) {
        unsafe { cb() }
    } else {
        route()
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_motion_pro_players(count: *const i32, player: *const i32) {
    STATE.with_borrow_mut(|s| {
        for (i, g) in s.pair.iter_mut().enumerate() {
            (g.controllers, g.slot) = unsafe { (*count.add(i), *player.add(i)) };
        }
    });
    route();
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_motion_pro_active(on: i32) {
    let clear = STATE.with_borrow_mut(|s| {
        s.active = on != 0;
        for (m, g) in s.pair.into_iter().enumerate() {
            if let Some(d) = s.device(g.bound) {
                d.motion = ProMotion::default();
                if m == PRO {
                    if on == 0 {
                        d.sticks.live = [false; 4]
                    }
                    d.sticks.since = [0; 4];
                    d.sticks.reset_sent();
                }
            }
        }
        (on == 0 && s.gyro).then_some(s.pair)
    });
    if let Some(pairs) = clear {
        for g in pairs {
            if g.player >= 0 {
                unsafe { dm_motion_clear_hid(g.player) }
            }
        }
    }
}

unsafe extern "C" fn report(
    hid: Id,
    result: i32,
    _: Id,
    kind: u32,
    id: u32,
    bytes: *mut u8,
    len: isize,
) {
    if result != 0 || kind != 0 || bytes.is_null() || len < 1 {
        return;
    }
    let Some(m) = STATE.with_borrow_mut(|s| s.device(hid).map(|d| d.model)) else {
        return;
    };
    let model = &MODELS[m];
    if id != u32::from(model.report) || unsafe { *bytes } != model.report {
        return;
    }
    if len < model.length as isize {
        if m == U2W
            && STATE.with_borrow_mut(|s| {
                s.device(hid)
                    .is_some_and(|d| !std::mem::replace(&mut d.warned, true))
            })
        {
            log(&format!(
                "[hid] {} raw motion: {len}-byte report 0x{:02x} has no sensor data (firmware before 1.03?)",
                model.name, model.report
            ));
        }
        return;
    }
    // Snapshot only the fields we consume. A nested change notification may
    // replace the pairing, or unregister and free the original HID buffer.
    let mut data = [0u8; 78];
    let r = &mut data[..model.length];
    unsafe { ptr::copy_nonoverlapping(bytes, r.as_mut_ptr(), r.len()) };
    let t = now();
    let (was, want) = STATE.with_borrow_mut(|s| {
        let sticks = s.sticks;
        let d = s.device(hid).unwrap();
        let was = pro_live(d.heard, t);
        let want = m == PRO && sticks && !d.sticks.all_live();
        if want {
            if !was {
                d.calibration = PadPro::default()
            }
            if let Some((_, axes)) = d.calibration.decode(r) {
                d.sticks.raw = axes
            }
        }
        d.heard = t;
        (was, want)
    });
    if !was {
        changed()
    } else {
        route()
    }
    let Some(player) =
        STATE.with_borrow(|s| (s.active && s.pair[m].bound == hid).then_some(s.pair[m].player))
    else {
        return;
    };
    if want {
        stick_update(hid, player, t)
    }
    let samples = STATE.with_borrow_mut(|s| {
        if !s.gyro || !s.active || s.pair[m].bound != hid {
            return None;
        }
        Some(s.device(hid)?.motion.decode(r, t))
    });
    if let Some(samples) = samples {
        for x in samples {
            unsafe { dm_motion_set_hid(player, x.acc.as_ptr(), x.rot.as_ptr(), x.ns) }
        }
    }
}
fn property(hid: Id, key: &CStr) -> i32 {
    let mut n: i32 = 0;
    unsafe {
        let value = IOHIDDeviceGetProperty(hid, string(key));
        if !value.is_null() && CFGetTypeID(value) == CFNumberGetTypeID() {
            CFNumberGetValue(value, 9, ptr::from_mut(&mut n).cast());
        }
    }
    n
}
unsafe extern "C" fn found(_: Id, result: i32, _: Id, hid: Id) {
    if result != 0
        || hid.is_null()
        || unsafe { IOHIDDeviceGetProperty(hid, string(c"GCSyntheticDevice")) == kCFBooleanTrue }
        || STATE.with_borrow_mut(|s| s.device(hid).is_some())
    {
        return;
    }
    let vendor = property(hid, c"VendorID");
    let product = property(hid, c"ProductID");
    let Some(model) = MODELS
        .iter()
        .position(|m| m.vendor == vendor && m.products.contains(&product))
    else {
        return;
    };
    if model == U2W
        && (property(hid, c"PrimaryUsagePage") != 1
            || !matches!(property(hid, c"PrimaryUsage"), 4 | 5))
    {
        return;
    }
    if model != PRO && !STATE.with_borrow(|s| s.gyro) {
        return;
    }
    let mut buffer = Vec::new();
    if buffer.try_reserve_exact(512).is_err()
        || STATE.with_borrow_mut(|s| s.devices.try_reserve(1).is_err())
    {
        log(&format!(
            "[RED] {} raw HID: cannot allocate device state",
            MODELS[model].name
        ));
        return;
    }
    buffer.resize(512, 0);
    let buf = buffer.as_mut_ptr();
    unsafe { CFRetain(hid) };
    STATE.with_borrow_mut(|s| {
        s.devices.push(Device {
            hid,
            buffer,
            model,
            heard: 0,
            warned: false,
            motion: ProMotion::default(),
            calibration: PadPro::default(),
            sticks: Sticks::default(),
        })
    });
    unsafe { IOHIDDeviceRegisterInputReportCallback(hid, buf, 512, Some(report), hid) };
    if let Some(cb) = STATE.with_borrow(|s| s.changed) {
        unsafe { cb() }
    }
}
unsafe extern "C" fn removed(_: Id, _: i32, _: Id, hid: Id) {
    // Exclude the device from live counts but keep its previous stick mask
    // until routing has released it. Unregister before freeing its buffer.
    let Some(buf) = STATE.with_borrow_mut(|s| {
        let d = s.device(hid)?;
        d.heard = 0;
        Some(d.buffer.as_mut_ptr())
    }) else {
        return;
    };
    unsafe { IOHIDDeviceRegisterInputReportCallback(hid, buf, 512, None, null_mut()) }
    changed();
    STATE.with_borrow_mut(|s| s.devices.retain(|d| d.hid != hid));
    unsafe { CFRelease(hid) };
}

fn matching(gyro: bool) -> Id {
    unsafe {
        let numbers = objc_getClass(c"NSNumber".as_ptr());
        let array = send!(objc_getClass(c"NSMutableArray".as_ptr()), c"array"; Id);
        let dict = objc_getClass(c"NSMutableDictionary".as_ptr());
        for (m, model) in MODELS.iter().enumerate() {
            if !gyro && m != PRO {
                continue;
            }
            for &product in model.products {
                let usages: &[i32] = if m == U2W { &[5, 4] } else { &[0] };
                for &usage in usages {
                    let entry = send!(dict, c"dictionary"; Id);
                    let put = |key: &CStr, value: i32| {
                        let number = send!(numbers, c"numberWithInt:", i32 => value; Id);
                        send!(entry, c"setObject:forKey:", Id => number, Id => string(key); ());
                    };
                    put(c"VendorID", model.vendor);
                    put(c"ProductID", product);
                    if usage != 0 {
                        put(c"DeviceUsagePage", 1);
                        put(c"DeviceUsage", usage);
                    }
                    send!(array, c"addObject:", Id => entry; ());
                }
            }
        }
        array
    }
}
fn enabled(name: &str) -> bool {
    std::env::var_os(name).is_none_or(|v| {
        CString::new(v.as_encoded_bytes()).is_ok_and(|s| unsafe { atoi(s.as_ptr()) != 0 })
    })
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_motion_pro_start(
    changed: Changed,
    gc_sticks: GcSticks,
    stick_changed: StickChanged,
) {
    let gyro = enabled("DM_MOTION") && enabled("DM_MOTION_HID");
    let sticks = enabled("DM_PRO_STICKS");
    STATE.with_borrow_mut(|s| {
        s.gyro = gyro;
        s.sticks = sticks;
        s.changed = Some(changed);
        s.gc = Some(gc_sticks);
        s.notify = Some(stick_changed);
    });
    if !gyro && !sticks {
        return;
    }
    // One process-lifetime, nonexclusive manager. The OS driver owns
    // calibration and report-mode commands on this passive connection.
    unsafe {
        let m = IOHIDManagerCreate(null(), 0);
        if m.is_null() {
            return;
        }
        STATE.with_borrow_mut(|s| s.manager = m);
        IOHIDManagerSetDeviceMatchingMultiple(m, matching(gyro));
        IOHIDManagerRegisterDeviceMatchingCallback(m, Some(found), null_mut());
        IOHIDManagerRegisterDeviceRemovalCallback(m, Some(removed), null_mut());
        IOHIDManagerScheduleWithRunLoop(m, CFRunLoopGetMain(), kCFRunLoopCommonModes);
        let error = IOHIDManagerOpen(m, 0);
        if error != 0 {
            log(&format!(
                "[RED] Controller passive HID: cannot open HID (0x{error:x}); keeping GameController input"
            ));
            IOHIDManagerUnscheduleFromRunLoop(m, CFRunLoopGetMain(), kCFRunLoopCommonModes);
            CFRelease(m);
            STATE.with_borrow_mut(|s| s.manager = null_mut());
        }
    }
}
