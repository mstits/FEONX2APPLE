// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Raw macOS gamepads. IOHID delivers reports and GameController changes on
//! the main run loop. A serial output queue owns copies of reports, never
//! pointers into the live controller state. See pad_hid_mac.h in nxnative.
use crate::metal_library::{
    Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string,
};
use crate::pad_jc1_proto as jc;
use crate::pad_pro_proto::{PadPro, ProMotion, pad_pro_buttons, pad_pro_spi_read, pro_live};
use std::{
    cell::{Cell, RefCell, UnsafeCell},
    ffi::{CStr, CString, c_char, c_void},
    ptr::{null, null_mut},
    rc::Rc,
    sync::{LazyLock, Mutex, OnceLock},
};

type Text = *const c_char;
type Object = *const c_void;
type Callback = unsafe extern "C" fn(Id);
type Match = unsafe extern "C" fn(Id, i32, Id, Id);
type Report = unsafe extern "C" fn(Id, i32, Id, u32, u32, *mut u8, isize);
type Input = (u64, [i32; 4]);
const NIL: Id = null_mut();
const SECOND: i64 = 1_000_000_000;
const STEP: i64 = 60_000_000;
const PLAYERS: usize = 8;
const PRO: (i32, i32) = (0x057e, 0x2009);
const DS3: (i32, i32) = (0x054c, 0x0268);
const STEAM: i32 = 0x28de;
const BLE: i32 = 0x1106;
const RECEIVER: i32 = 0x1142;
const WIRED: i32 = 0x1102;
const SYNTH: &CStr = c"GCSyntheticDevice";
unsafe extern "C" {
    fn hidpad_can_compare(c: Id) -> i32;
    fn hidpad_available(hid: Id) -> i32;
    fn hidpad_attach(p: Id);
    fn hidpad_detach(p: Id);
    fn hidpad_read(p: Id);
    fn hidpad_motion(p: Id, acc: *const f32, rot: *const f32, ns: u64);
    fn hidpad_models_changed();
    fn hidpad_player(p: Id) -> i32;
    fn now_ns() -> u64;
    fn dm_log(fmt: Text, ...);
    fn stick_deadzone_env(right: i32) -> i32;
    fn stick_deadzone_apply_f(x: f32, y: f32, dz: f32, ox: *mut f32, oy: *mut f32);
    fn atoi(s: Text) -> i32;
    fn strtoul(s: Text, end: *mut *mut c_char, base: i32) -> u64;
    fn atexit(f: extern "C" fn()) -> i32;
    fn objc_retain(o: Id) -> Id;
    static GCProductCategoryDualSense: Id;
    static GCProductCategoryDualShock4: Id;
    static GCProductCategoryXboxOne: Id;
    static kCFBooleanTrue: Object;
    static kCFRunLoopCommonModes: Object;
    fn CFRunLoopGetMain() -> Id;
    fn CFRetain(o: Object) -> Object;
    fn CFRelease(o: Object);
    fn CFGetTypeID(o: Object) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFStringGetCString(o: Object, buf: *mut c_char, len: isize, enc: u32) -> u8;
    fn IOHIDManagerCreate(alloc: Object, opts: u32) -> Id;
    fn IOHIDManagerSetDeviceMatchingMultiple(m: Id, arr: Object);
    fn IOHIDManagerRegisterDeviceMatchingCallback(m: Id, cb: Option<Match>, ctx: Id);
    fn IOHIDManagerRegisterDeviceRemovalCallback(m: Id, cb: Option<Match>, ctx: Id);
    fn IOHIDManagerScheduleWithRunLoop(m: Id, rl: Id, mode: Object);
    fn IOHIDDeviceGetProperty(d: Object, k: Object) -> Object;
    fn IOHIDDeviceCopyMatchingElements(d: Object, match_dict: Object, opts: u32) -> Id;
    fn IOHIDDeviceGetService(d: Id) -> u32;
    fn IOHIDDeviceOpen(d: Object, opts: u32) -> i32;
    fn IOHIDDeviceClose(d: Object, opts: u32) -> i32;
    fn IOHIDDeviceScheduleWithRunLoop(d: Id, rl: Id, mode: Object);
    fn IOHIDDeviceUnscheduleFromRunLoop(d: Id, rl: Id, mode: Object);
    fn IOHIDDeviceRegisterInputValueCallback(d: Object, cb: Option<Match>, ctx: Id);
    fn IOHIDDeviceRegisterInputReportCallback(
        d: Id,
        buf: *mut u8,
        n: isize,
        cb: Option<Report>,
        ctx: Id,
    );
    fn IOHIDDeviceSetReport(d: Object, kind: u32, id: isize, p: *const u8, n: isize) -> i32;
    fn IOHIDDeviceGetReport(d: Object, kind: u32, id: isize, p: *mut u8, n: *mut isize) -> i32;
    fn IOHIDCheckAccess(request: u32) -> u32;
    fn IOHIDValueGetElement(v: Id) -> Id;
    fn IOHIDValueGetIntegerValue(v: Id) -> isize;
    fn IOHIDElementGetUsagePage(e: Id) -> u32;
    fn IOHIDElementGetUsage(e: Id) -> u32;
    fn IOHIDElementGetType(e: Id) -> u32;
    fn IOHIDElementGetReportID(e: Id) -> u32;
    fn IOHIDElementGetReportSize(e: Id) -> u32;
    fn IOHIDElementGetParent(e: Id) -> Id;
    fn IOHIDElementIsRelative(e: Id) -> u8;
    fn IOHIDElementGetLogicalMin(e: Id) -> isize;
    fn IOHIDElementGetLogicalMax(e: Id) -> isize;
    fn IORegistryEntryGetRegistryEntryID(service: u32, out: *mut u64) -> i32;
    fn IORegistryEntryGetChildIterator(service: u32, plane: Text, iter: *mut u32) -> i32;
    fn IORegistryEntryCreateCFProperty(
        entry: u32,
        key: Object,
        alloc: Object,
        flags: u32,
    ) -> Object;
    fn IOIteratorNext(iter: u32) -> u32;
    fn IOObjectRelease(obj: u32) -> i32;
    static _dispatch_main_q: u8;
    static _dispatch_source_type_timer: u8;
    fn dispatch_queue_create(label: Text, attr: Id) -> Id;
    fn dispatch_async_f(queue: Id, context: Id, run: Callback);
    fn dispatch_sync_f(queue: Id, context: Id, run: Callback);
    fn dispatch_after_f(when: u64, queue: Id, context: Id, run: Callback);
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_source_create(kind: *const u8, handle: usize, mask: usize, queue: Id) -> Id;
    fn dispatch_source_set_timer(source: Id, when: u64, interval: u64, leeway: u64);
    fn dispatch_source_set_event_handler_f(source: Id, run: Callback);
    fn dispatch_resume(obj: Id);
    fn dispatch_suspend(obj: Id);
}
macro_rules! note {
    ($($arg:tt)*) => {{
        if let Ok(s) = CString::new(format!($($arg)*)) {
            unsafe{ dm_log(c"[dm] %s".as_ptr(),s.as_ptr()) };
        }
    }};
}

fn env(key: &str) -> Option<CString> {
    CString::new(std::env::var_os(key)?.as_encoded_bytes()).ok()
}
fn enabled(key: &str, default: bool) -> bool {
    env(key).map_or(default, |s| unsafe { atoi(s.as_ptr()) != 0 })
}
fn letters() -> bool {
    static LETTERS: OnceLock<bool> = OnceLock::new();
    *LETTERS.get_or_init(|| env("DM_PAD_LETTERS").is_some_and(|s| unsafe { atoi(s.as_ptr()) > 0 }))
}
fn sticks([x, y, rx, ry]: [f32; 4]) -> [i32; 4] {
    let mut out = [0; 4];
    for (i, (a, b)) in [(x, y), (rx, ry)].into_iter().enumerate() {
        let pct = unsafe { stick_deadzone_env(i as i32) };
        let dz = if pct < 0 { 0.12 } else { pct as f32 / 100. };
        let (mut u, mut v) = (0., 0.);
        unsafe { stick_deadzone_apply_f(a, b, dz, &mut u, &mut v) };
        out[i * 2] = (u * 32767.).round_ties_even() as i32;
        out[i * 2 + 1] = (v * 32767.).round_ties_even() as i32;
    }
    out
}

#[derive(Clone, Copy, PartialEq, Default)]
enum Layout {
    #[default]
    Generic,
    Nintendo,
    Xbox,
    Wired,
}
const NIN_MAP: [u8; 16] = [2, 1, 4, 3, 11, 12, 5, 6, 7, 8, 10, 9, 0, 0, 0, 0];
fn axis(page: u32, usage: u32) -> Option<usize> {
    match (page, usage) {
        (1, 0x30..=0x35) => Some((usage - 0x30) as usize),
        (2, 0xc5) => Some(6),
        (2, 0xc4) => Some(7),
        _ => None,
    }
}
impl Layout {
    fn remap(self, a: usize) -> usize {
        match (self, a) {
            (Self::Xbox, 2) => 6,
            (Self::Xbox, 5) => 7,
            _ => a,
        }
    }
}
#[derive(Default)]
struct Elements {
    layout: Layout,
    map: [u8; 16],
    has: [bool; 8],
    axis: [f32; 8],
    rest: [Option<f32>; 8],
    reach: [[f32; 2]; 8],
    buttons: u32,
    hat: usize,
    back: bool,
}
impl Elements {
    fn new(layout: Layout, has: [bool; 8]) -> Self {
        let mut map = match layout {
            Layout::Generic => [2, 1, 5, 4, 14, 15, 7, 8, 9, 10, 12, 11, 0, 0, 0, 0],
            Layout::Nintendo => NIN_MAP,
            Layout::Xbox => [2, 1, 4, 3, 7, 8, 5, 6, 0, 0, 9, 10, 14, 12, 15, 13],
            Layout::Wired => [3, 2, 4, 1, 11, 12, 5, 6, 7, 8, 10, 9, 0, 0, 0, 0],
        };
        if matches!(layout, Layout::Generic | Layout::Xbox) && letters() {
            map.swap(0, 1);
            map.swap(2, 3)
        }
        if let Some(spec) = env("DM_HID_MAP") {
            const NAMES: [&str; 16] = [
                "A", "B", "X", "Y", "LS", "RS", "L", "R", "ZL", "ZR", "PLUS", "MINUS", "LEFT",
                "UP", "RIGHT", "DOWN",
            ];
            for item in spec.to_bytes().split(|&b| b == b',') {
                if let Some(eq) = item.iter().position(|&b| b == b'=')
                    && let Some(b) = NAMES
                        .iter()
                        .position(|k| k.as_bytes().eq_ignore_ascii_case(&item[..eq]))
                {
                    // The byte following '=' is inside the NUL-terminated spec.
                    let u = unsafe { atoi(item.as_ptr().add(eq + 1).cast()) };
                    if (0..=32).contains(&u) {
                        map[b] = u as u8
                    }
                }
            }
        }
        Self {
            layout,
            map,
            has,
            axis: [0., 0., 0., 0., 0., 0., -1., -1.],
            reach: [[0.7; 2]; 8],
            hat: 8,
            ..Default::default()
        }
    }
    fn set_axis(&mut self, a: usize, x: isize, lo: isize, hi: isize, bits: u32) {
        let a = self.layout.remap(a);
        let mut n = if (2..32).contains(&bits) && matches!((lo, hi), (-1, 0) | (0, -1)) {
            let mask = (1u32 << bits) - 1;
            (2. * (x as u32 & mask) as f64 / mask as f64 - 1.) as f32
        } else if hi > lo {
            (2. * (x as i128 - lo as i128) as f64 / (hi as i128 - lo as i128) as f64 - 1.) as f32
        } else {
            0.
        };
        if self.layout == Layout::Nintendo {
            n -= *self.rest[a].get_or_insert(if n.abs() < 0.25 { n } else { 0. });
            let reach = &mut self.reach[a][usize::from(n > 0.)];
            *reach = reach.max(n.abs());
            n /= *reach;
        }
        self.axis[a] = n;
    }
    fn map(&self, bits: u32) -> u64 {
        let mut m = 0;
        for (b, &usage) in self.map.iter().enumerate() {
            if usage > 0 && bits >> (usage - 1) & 1 != 0 {
                m |= 1 << b
            }
        }
        m
    }
    fn full_buttons(&self, buttons: u64, system: u8) -> u64 {
        let mut bits = ((system as u32) & 0x30) << 8;
        for (i, &b) in NIN_MAP[..12].iter().enumerate() {
            if buttons >> i & 1 != 0 {
                bits |= 1 << (b - 1)
            }
        }
        self.map(bits) | (buttons & 0xf000)
    }
    fn state(&self) -> Input {
        let mut m = self.map(self.buttons) | [2, 6, 4, 12, 8, 9, 1, 3, 0][self.hat] << 12;
        if self.back {
            m |= 1 << 11
        }
        for a in [6, 7] {
            if self.has[a] && self.axis[a] > 0. {
                m |= 1 << (a + 2)
            }
        }
        let [x, y, z, rx, ry, rz, _, _] = self.axis;
        (
            m,
            sticks(if self.has[2] {
                [x, -y, z, -rz]
            } else {
                [x, -y, rx, -ry]
            }),
        )
    }
}
// Ignore separate keyboard/mouse collections on composite devices. A
// Pointer collection beneath a gamepad may contain its absolute sticks.
fn collection(e: Id) -> u8 {
    let mut f = 0;
    unsafe {
        let mut p = IOHIDElementGetParent(e);
        while !p.is_null() {
            f |= match (IOHIDElementGetUsagePage(p), IOHIDElementGetUsage(p)) {
                (1, 4 | 5 | 8) => 1,
                (1, 2 | 6 | 7) => 2,
                (12, 1) => 4,
                _ => 0,
            };
            p = IOHIDElementGetParent(p)
        }
    }
    f
}
fn describe(hid: Id, model: (i32, i32)) -> (Elements, u8, bool, bool) {
    let mut has = [false; 8];
    let mut nin = 0;
    let mut composite = false;
    let mut buttons = false;
    let elements = Owned(unsafe { IOHIDDeviceCopyMatchingElements(hid, null(), 0) });
    for e in items(elements.0) {
        if collection(e) & 3 == 2 {
            composite = true;
            continue;
        }
        let page = unsafe { IOHIDElementGetUsagePage(e) };
        let kind = unsafe { IOHIDElementGetType(e) };
        if page == 9 && matches!(kind, 1 | 2) {
            buttons |= matches!(unsafe { IOHIDElementGetUsage(e) }, 1..=32)
        }
        if unsafe { IOHIDElementIsRelative(e) } == 0
            && let Some(a) = axis(page, unsafe { IOHIDElementGetUsage(e) })
        {
            has[a] = true
        }
        nin |= match (kind == 129, unsafe { IOHIDElementGetReportID(e) }, page) {
            (true, 1, _) => 8,
            (true, 0x10, _) => 16,
            (false, 0x3f, 9) => 1,
            (false, 0x21, _) => 2,
            (false, 0x30, _) => 4,
            _ => 0,
        }
    }
    let layout = match model {
        _ if nin & 1 != 0 => Layout::Nintendo,
        (0x45e, 0x28e) if has == [true, true, true, true, true, true, false, false] => Layout::Xbox,
        (0xf0d, 0xf0) | (0xe6f, 0x185) | (0x20d6, 0xa711) => Layout::Wired,
        _ => Layout::Generic,
    };
    let mut mapped = [false; 8];
    for (a, present) in has.into_iter().enumerate() {
        if present {
            mapped[layout.remap(a)] = true
        }
    }
    (Elements::new(layout, mapped), nin, composite, buttons)
}

fn mapped(bits: u32, from: &[u8]) -> u64 {
    let mut m = 0;
    for (i, &b) in from.iter().enumerate() {
        if bits >> b & 1 != 0 {
            m |= 1 << i
        }
    }
    m
}
#[derive(Default)]
struct DualShock {
    seen: bool,
    analog: bool,
    ps: u8,
}
impl DualShock {
    fn decode(&mut self, r: &[u8], prev: Input) -> Option<Input> {
        if r.len() < 20
            || r[0] != 1
            || (!self.seen && [2, 3, 4, 6, 7, 8, 9, 18, 19].iter().all(|&i| r[i] == 0))
        {
            return None;
        }
        let mut m = mapped(
            u16::from_le_bytes([r[2], r[3]]) as u32,
            &[13, 14, 12, 15, 1, 2, 10, 11, 31, 31, 3, 0, 7, 4, 5, 6],
        );
        self.analog |= r[18] | r[19] != 0;
        for i in 0..2 {
            if r[18 + i] > 63 || (!self.analog && r[3] >> i & 1 != 0) {
                m |= 1 << (8 + i)
            }
        }
        let a = |x: u8| (x as f32 - 128.) / if x >= 128 { 127. } else { 128. };
        let state = (m, sticks([a(r[6]), -a(r[7]), a(r[8]), -a(r[9])]));
        let changed = !self.seen || prev != state || self.ps != r[4] & 1;
        self.ps = r[4] & 1;
        self.seen = true;
        changed.then_some(state)
    }
}
fn ds3_lights(player: i32) -> [u8; 49] {
    let mut b = [0; 49];
    b[0] = 1;
    b[10] = [2, 4, 8, 16, 18, 20, 24, 30]
        .get(player as usize)
        .copied()
        .unwrap_or(0);
    for led in b[11..31].as_chunks_mut::<5>().0 {
        *led = [255, 39, 16, 0, 50]
    }
    b
}

#[derive(Default)]
struct Steam {
    stick: [i16; 2],
    bits: u32,
    left: [i16; 2],
    trig: [u8; 2],
    right: [i16; 2],
    packet: [[u8; 18]; 8],
    next: usize,
    logged: u8,
}
fn xy(bytes: &[u8]) -> [i16; 2] {
    [
        i16::from_le_bytes([bytes[0], bytes[1]]),
        i16::from_le_bytes([bytes[2], bytes[3]]),
    ]
}
fn bits24(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0])
}
impl Steam {
    fn usb(&mut self, r: &[u8]) -> Option<Input> {
        if r.len() < 24 || r[..3] != [1, 0, 1] {
            return None;
        }
        let mut bits = bits24(&r[8..]);
        if bits & (1 << 19) == 0 {
            self.stick = xy(&r[16..])
        } else {
            self.left = xy(&r[16..]);
            if bits & (1 << 23) == 0 {
                self.stick = [0; 2]
            }
        }
        self.bits = if bits & (1 << 23) != 0 {
            bits | (1 << 19)
        } else {
            bits
        };
        self.trig = [r[11], r[12]];
        self.right = xy(&r[20..]);
        if bits & (1 << 17) != 0 && bits & ((1 << 19) | (1 << 23)) == 0 {
            bits = (bits & !(1 << 17)) | (1 << 22)
        }
        Some(self.state(bits))
    }
    fn ble(&mut self, r: &[u8]) -> Option<Input> {
        if r.len() < 20 || r[0] != 3 || r[1] & 0x80 == 0 {
            return None;
        }
        let k = (r[1] & 7) as usize;
        if self.next != k {
            self.next = 0;
            if k != 0 {
                return None;
            }
        }
        self.packet[k].copy_from_slice(&r[2..20]);
        if r[1] & 64 == 0 {
            self.next = k + 1;
            return None;
        }
        self.next = 0;
        let bytes = self.packet[..=k].as_flattened();
        if bytes[0] & 15 != 4 {
            return None;
        }
        let mask = u16::from_le_bytes([bytes[0], bytes[1]]);
        let mut cursor = 2;
        let mut chunks = [&[][..]; 9];
        for (i, n) in [3, 2, 3, 4, 4, 4, 6, 6, 8].into_iter().enumerate() {
            if mask & (16 << i) != 0 {
                chunks[i] = bytes.get(cursor..cursor + n)?;
                cursor += n;
            }
        }
        if !chunks[0].is_empty() {
            self.bits = bits24(chunks[0]);
        }
        if !chunks[1].is_empty() {
            self.trig.copy_from_slice(chunks[1]);
        }
        for (buf, dst) in [
            (chunks[3], &mut self.stick),
            (chunks[4], &mut self.left),
            (chunks[5], &mut self.right),
        ] {
            if !buf.is_empty() {
                *dst = xy(buf)
            }
        }
        Some(self.state(self.bits))
    }
    fn state(&self, bits: u32) -> Input {
        let mut m = mapped(bits, &[5, 7, 4, 6, 22, 18, 3, 2, 1, 0, 14, 12]);
        if letters() {
            m = (m & !15) | ((m & 5) << 1) | ((m & 10) >> 1)
        }
        for (i, t) in self.trig.iter().enumerate() {
            if *t >= 128 {
                m |= 1 << (8 + i)
            }
        }
        if bits & (1 << 17) != 0 {
            m |= mapped(bits, &[10, 8, 9, 11]) << 12
        }
        let axis = |v: i16| v.max(-32767) as f32 / 32767.;
        let [x, y] = self.stick.map(axis);
        let [rx, ry] = if bits & (1 << 20) != 0 {
            self.right.map(axis)
        } else {
            [0.; 2]
        };
        (m, sticks([x, y, rx, ry]))
    }
}
fn ns(s: &CStr) -> Id {
    unsafe { string(s) }
}
fn class(s: &CStr) -> Id {
    unsafe { objc_getClass(s.as_ptr()) }
}
fn items(a: Id) -> impl Iterator<Item = Id> {
    let count = unsafe { send!(a,c"count";usize) };
    (0..count).map(move |i| unsafe { send!(a,c"objectAtIndex:",usize=>i;Id) })
}
fn controllers() -> impl Iterator<Item = Id> {
    items(unsafe { send!(class(c"GCController"),c"controllers";Id) })
}
fn has_pad(c: Id) -> bool {
    !unsafe { send!(c,c"extendedGamepad";Id) }.is_null()
}
fn equal(s: Id, name: &CStr) -> bool {
    let p = unsafe { send!(s,c"UTF8String";Text) };
    !p.is_null() && unsafe { CStr::from_ptr(p) } == name
}
fn property(hid: Id, key: &CStr) -> Id {
    unsafe { IOHIDDeviceGetProperty(hid, ns(key)).cast_mut() }
}
fn number(hid: Id, key: &CStr) -> i32 {
    unsafe { send!(property(hid,key),c"intValue";i32) }
}
fn entry(hid: Id) -> u64 {
    let mut n = 0;
    unsafe { IORegistryEntryGetRegistryEntryID(IOHIDDeviceGetService(hid), &mut n) };
    n
}
fn main_queue() -> Id {
    (&raw const _dispatch_main_q).cast_mut().cast()
}
fn after<F: FnOnce() + 'static>(delay: i64, f: F) {
    unsafe extern "C" fn run<F: FnOnce()>(ctx: Id) {
        unsafe { Box::from_raw(ctx.cast::<F>())() }
    }
    let ctx = Box::into_raw(Box::new(f)).cast();
    unsafe {
        if delay == 0 {
            dispatch_async_f(main_queue(), ctx, run::<F>)
        } else {
            dispatch_after_f(dispatch_time(0, delay), main_queue(), ctx, run::<F>)
        }
    }
}
#[derive(Clone, Copy, PartialEq)]
enum Route {
    Active,
    Watching,
    Waiting,
    Idle,
    Removed,
}
use Route::*;
#[derive(Default)]
struct Registry {
    pads: RefCell<Vec<Rc<Pad>>>,
    waiting: RefCell<Vec<Owned>>,
    events: RefCell<Option<Owned>>,
    manager: Cell<Id>,
    timer: Cell<Id>,
    ticking: Cell<bool>,
    disabled: Cell<bool>,
    due: Cell<bool>,
    pending: Cell<bool>,
    recount: Cell<bool>,
    motion_off: Cell<bool>,
    steam_off: Cell<bool>,
    ds3_off: Cell<bool>,
    log: Cell<bool>,
}
// Main-thread TLS can be destroyed before atexit. Send the final reports
// before dropping the devices in either order. restore() drains its list.
impl Drop for Registry {
    fn drop(&mut self) {
        if !self.manager.get().is_null() {
            restore()
        }
    }
}
thread_local! { static HUB: Registry = Registry::default(); }
fn debug() -> bool {
    HUB.with(|h| h.log.get())
}
fn pads(route: Route) -> Vec<Rc<Pad>> {
    HUB.with(|h| {
        h.pads
            .borrow()
            .iter()
            .filter(|d| d.route.get() == route)
            .cloned()
            .collect()
    })
}
fn counting() -> impl Iterator<Item = Rc<Pad>> {
    pads(Watching)
        .into_iter()
        .chain(pads(Active).into_iter().filter(|d| d.twin.get()))
}
fn forget(hid: Id) {
    HUB.with(|h| h.waiting.borrow_mut().retain(|d| d.0 != hid))
}
fn defer(hid: Id) {
    HUB.with(|h| {
        let mut pending = h.waiting.borrow_mut();
        if !pending.iter().any(|v| v.0 == hid) {
            pending.push(Owned(unsafe { objc_retain(hid) }))
        }
    })
}
#[derive(Default)]
struct Decoder {
    elements: Elements,
    state: Input,
    pro: PadPro,
    motion: ProMotion,
    unit: jc::Unit,
    steam: Steam,
    ds: DualShock,
}
#[derive(Clone, Copy, PartialEq)]
enum GcHint {
    Unsupported,
    Native,
    ByName,
    ByNameOrCategory(Id),
}
fn native(vid: i32) -> bool {
    matches!(vid, 0x045e | 0x054c | 0x057e)
}
struct Pad {
    hid: Id,
    model: (i32, i32),
    name: CString,
    nin: u8,
    hint: GcHint,
    auto: bool,
    bluetooth: bool,
    route: Cell<Route>,
    opened: Cell<u8>,
    listening: Cell<bool>,
    silent: RefCell<Option<Owned>>,
    observing: Cell<bool>,
    check_pending: Cell<bool>,
    observed: Cell<u64>,
    twin: Cell<bool>,
    want: Cell<bool>,
    heard: Cell<u64>,
    streams: Cell<bool>,
    shown: Cell<u8>,
    protocol: Cell<bool>,
    talks: Cell<bool>,
    full: Cell<bool>,
    steps: Cell<usize>,
    tries: Cell<u8>,
    asks: Cell<u64>,
    answered: Cell<u64>,
    counter: Cell<u8>,
    lights: Cell<i32>,
    off: Cell<u8>,
    input: RefCell<Decoder>,
    // The address passed to IOKit is stable from registration to unscheduling.
    report: UnsafeCell<[u8; 512]>,
}
impl Pad {
    fn new(hid: Id, model: (i32, i32), name: CString) -> Self {
        let special = matches!(model, DS3 | (STEAM, WIRED | RECEIVER | BLE));
        let (elements, nin, other, buttons) = if special {
            Default::default()
        } else {
            describe(hid, model)
        };
        let virt = number(hid, c"HIDVirtualDevice") != 0;
        let auto = if virt { !other } else { model == PRO };
        let transport = property(hid, c"Transport");
        let bluetooth = equal(transport, c"Bluetooth");
        let hint = if special
            || !unsafe { send!(class(c"GCController"),c"supportsHIDDevice:",Id=>hid;bool) }
        {
            GcHint::Unsupported
        } else if virt || !native(model.0) {
            GcHint::ByName
        } else if buttons
            && !other
            && nin & 1 == 0
            && (bluetooth || equal(transport, c"BluetoothLowEnergy") || equal(transport, c"USB"))
        {
            // A physical pad can have a different HID product and GC name.
            // Only try HID when the profile can also be identified by category.
            // Keep Joy-Con pairs and the Pro Controller's report reader intact.
            match model {
                (0x045e, _) => GcHint::ByNameOrCategory(unsafe { GCProductCategoryXboxOne }),
                (0x054c, 0x05c4 | 0x09cc | 0x0ba0) => {
                    GcHint::ByNameOrCategory(unsafe { GCProductCategoryDualShock4 })
                }
                (0x054c, 0x0ce6 | 0x0df2) => {
                    GcHint::ByNameOrCategory(unsafe { GCProductCategoryDualSense })
                }
                _ => GcHint::Native,
            }
        } else {
            GcHint::Native
        };
        Self {
            hid: unsafe { CFRetain(hid).cast_mut() },
            model,
            name,
            nin,
            hint,
            auto,
            bluetooth,
            route: Cell::new(Removed),
            opened: Cell::default(),
            listening: Cell::default(),
            silent: Default::default(),
            observing: Cell::default(),
            check_pending: Cell::default(),
            observed: Cell::default(),
            twin: Cell::default(),
            want: Cell::default(),
            heard: Cell::default(),
            streams: Cell::default(),
            shown: Cell::default(),
            protocol: Cell::default(),
            talks: Cell::default(),
            full: Cell::default(),
            steps: Cell::default(),
            tries: Cell::default(),
            asks: Cell::default(),
            answered: Cell::default(),
            counter: Cell::default(),
            lights: Cell::new(-2),
            off: Cell::default(),
            input: RefCell::new(Decoder {
                elements,
                ..Default::default()
            }),
            report: UnsafeCell::new([0; 512]),
        }
    }
    fn id(&self) -> Id {
        std::ptr::from_ref(self).cast_mut().cast()
    }
    fn label(&self) -> std::borrow::Cow<'_, str> {
        self.name.to_string_lossy()
    }
    fn available(&self) -> bool {
        unsafe { hidpad_available(self.hid) != 0 }
    }
    fn player(&self) -> i32 {
        unsafe { hidpad_player(self.id()) }
    }
    fn steam(&self) -> bool {
        matches!(self.model, (STEAM, WIRED | RECEIVER | BLE))
    }
    fn eligible(&self) -> bool {
        !self.steam() && (self.model == PRO || !native(self.model.0))
    }
    fn active_pro(&self) -> bool {
        self.model == PRO && self.special()
    }
    fn special(&self) -> bool {
        self.twin.get() || self.silent.borrow().is_some()
    }
    fn rumbles(&self) -> bool {
        (self.protocol.get() && self.talks.get() && self.nin & 16 != 0) || self.active_pro()
    }
    fn full(&self) -> bool {
        self.active_pro() || self.full.get() || self.steam() || self.model == DS3
    }
    fn live(&self, now: u64) -> bool {
        if self.streams.get() {
            pro_live(self.heard.get(), now)
        } else {
            self.heard.get() != 0
        }
    }
    fn location(&self) -> isize {
        unsafe { send!(property(self.hid,c"LocationID"),c"longValue";isize) }
    }
    fn next(&self) -> u8 {
        let n = self.counter.get();
        self.counter.set(n.wrapping_add(1));
        n
    }
    fn move_to(self: &Rc<Self>, route: Route) {
        self.route.set(route);
        HUB.with(|h| {
            let mut pads = h.pads.borrow_mut();
            pads.retain(|p| !Rc::ptr_eq(self, p));
            if route != Removed {
                pads.insert(0, self.clone())
            }
        });
    }
    // Weak references prevent stale timers from following a reused HID address.
    fn later(self: &Rc<Self>, route: Route, delay: i64, f: impl FnOnce(Rc<Pad>) + 'static) {
        let weak = Rc::downgrade(self);
        after(delay, move || {
            if let Some(p) = weak.upgrade()
                && p.route.get() == route
            {
                f(p)
            }
        })
    }
    fn open(&self) -> bool {
        if self.opened.get() != 0 {
            return true;
        }
        let rc = unsafe { IOHIDDeviceOpen(self.hid, 0) };
        if rc == 0 {
            self.opened.set(1);
            return true;
        }
        if rc as u32 == 0xe00002e2 {
            let access = match unsafe { IOHIDCheckAccess(1) } {
                0 => "on, yet refused",
                1 => "off",
                _ => "pending",
            };
            note!(
                "[RED] controller '{}' (HID) requires Input Monitoring ({access}). Allow the game in System Settings > Privacy & Security > Input Monitoring, then restart it. Other controllers still work.",
                self.label()
            );
        } else {
            note!(
                "[RED] controller '{}' (HID) cannot open ({rc:#x}). Other controllers still work.",
                self.label()
            )
        }
        false
    }
    fn schedule(&self) {
        if self.opened.get() == 1 {
            unsafe {
                IOHIDDeviceScheduleWithRunLoop(self.hid, CFRunLoopGetMain(), kCFRunLoopCommonModes)
            };
            self.opened.set(2);
        }
    }
    fn values(&self, on: bool) {
        unsafe {
            IOHIDDeviceRegisterInputValueCallback(
                self.hid,
                on.then_some(value),
                if on { self.id() } else { NIL },
            )
        };
    }
    fn reports(&self, on: bool) {
        unsafe {
            IOHIDDeviceRegisterInputReportCallback(
                self.hid,
                self.report.get().cast(),
                512,
                on.then_some(report),
                if on { self.id() } else { NIL },
            )
        };
    }
    fn stop(&self) {
        self.listening.set(false);
        let opened = self.opened.replace(0);
        if opened == 0 {
            return;
        }
        self.values(false);
        self.reports(false);
        disarm(self.hid);
        drain();
        unsafe {
            if opened == 2 {
                IOHIDDeviceUnscheduleFromRunLoop(
                    self.hid,
                    CFRunLoopGetMain(),
                    kCFRunLoopCommonModes,
                )
            }
            IOHIDDeviceClose(self.hid, 0);
        }
    }
}
impl Drop for Pad {
    fn drop(&mut self) {
        self.stop();
        unsafe { CFRelease(self.hid) }
    }
}
// Reentrant controller callbacks can disconnect a pad. Keep a local strong
// reference while handling input, without borrowing the registry across calls.
fn current(id: Id) -> Option<Rc<Pad>> {
    HUB.with(|h| h.pads.borrow().iter().find(|d| d.id() == id).cloned())
}

// Each output message owns the device and bytes through the write. Exit may
// run off the main thread, so the final neutral/Steam restore packets live in
// a separate synchronized list, independent of the main controller registry.
static QUEUE: std::sync::atomic::AtomicPtr<c_void> = std::sync::atomic::AtomicPtr::new(NIL);
static FINAL: Mutex<Vec<Message>> = Mutex::new(Vec::new());
fn queue() -> Id {
    QUEUE.load(std::sync::atomic::Ordering::Acquire)
}
unsafe extern "C" fn noop(_: Id) {}
fn drain() {
    if !queue().is_null() {
        unsafe { dispatch_sync_f(queue(), NIL, noop) }
    }
}
struct Message {
    hid: Object,
    bytes: [u8; 64],
    n: usize,
    feature: bool,
    ble: bool,
    log: bool,
}
// SAFETY: IOHIDDeviceSetReport permits off-main writes and the retained
// device is not closed until all pending reports have drained.
unsafe impl Send for Message {}
impl Drop for Message {
    fn drop(&mut self) {
        unsafe { CFRelease(self.hid) }
    }
}
impl Message {
    fn send(&self) -> i32 {
        if !self.feature {
            return unsafe {
                IOHIDDeviceSetReport(
                    self.hid,
                    1,
                    self.bytes[0] as isize,
                    self.bytes.as_ptr(),
                    self.n as isize,
                )
            };
        }
        if !self.ble {
            return unsafe { IOHIDDeviceSetReport(self.hid, 2, 0, self.bytes.as_ptr(), 64) };
        }
        let n = (2 + self.bytes[1] as usize).min(64);
        for (i, chunk) in self.bytes[..n].chunks(18).enumerate() {
            let mut report = [0u8; 20];
            report[0] = 3;
            report[1] = 128 | i as u8 | if (i + 1) * 18 >= n { 64 } else { 0 };
            report[2..2 + chunk.len()].copy_from_slice(chunk);
            let rc = unsafe { IOHIDDeviceSetReport(self.hid, 2, 3, report.as_ptr(), 20) };
            if rc != 0 {
                return rc;
            }
        }
        0
    }
    fn submit(self) {
        unsafe extern "C" fn write(ctx: Id) {
            let msg = unsafe { Box::from_raw(ctx.cast::<Message>()) };
            let mut rc = 0;
            for _ in 0..if msg.feature { 10 } else { 1 } {
                rc = msg.send();
                if rc == 0 {
                    return;
                }
                if msg.feature {
                    if matches!(rc as u32, 0xe00002d9 | 0xe00002c0 | 0x10000003) {
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
            if msg.feature || msg.log {
                note!(
                    "[hid] output report 0x{:02x} failed ({rc:#x})",
                    msg.bytes[0]
                )
            }
        }
        let ctx = Box::into_raw(Box::new(self)).cast();
        unsafe {
            if queue().is_null() {
                write(ctx)
            } else {
                dispatch_async_f(queue(), ctx, write)
            }
        }
    }
}
fn disarm(hid: Id) {
    FINAL.lock().unwrap().retain(|m| m.hid != hid)
}
extern "C" fn restore() {
    let mut final_reports = FINAL.lock().unwrap();
    drain();
    for m in final_reports.drain(..) {
        m.send();
    }
}
impl Pad {
    fn message(&self, bytes: &[u8], n: usize) -> Message {
        let mut m = Message {
            hid: unsafe { CFRetain(self.hid) },
            bytes: [0; 64],
            n,
            feature: self.steam(),
            ble: self.model.1 == BLE,
            log: debug(),
        };
        m.bytes[..bytes.len()].copy_from_slice(bytes);
        m
    }
    fn write(&self, bytes: &[u8]) {
        self.message(bytes, bytes.len()).submit()
    }
    fn out_len(&self) -> usize {
        if self.model == PRO && !self.bluetooth {
            64
        } else {
            49
        }
    }
    fn lights(&self, p: i32) {
        if self.model == DS3 {
            if self.lights.replace(p) != p {
                self.write(&ds3_lights(p))
            }
            return;
        }
        if self.twin.get() || self.active_pro() || self.nin & 11 != 11 || self.steps.get() != 0 {
            return;
        }
        let pattern = jc::led_pattern(p);
        if self.lights.replace(pattern as i32) != pattern as i32 {
            self.write(&jc::output_report(self.next(), 0x30, &[pattern]));
        }
    }
    fn rumble(&self, motors: [jc::Vibration; 2]) {
        let [left, right] = motors.map(|v| if v.on() { v.encode() } else { jc::NEUTRAL });
        let packet = jc::rumble_report(self.next(), left, right);
        self.message(&packet, self.out_len()).submit();
        disarm(self.hid);
        if self.off.get() > 0 {
            let neutral = jc::rumble_report(self.counter.get(), jc::NEUTRAL, jc::NEUTRAL);
            FINAL
                .lock()
                .unwrap()
                .push(self.message(&neutral, self.out_len()));
        }
    }
}
static MOTORS: LazyLock<Mutex<[jc::RumbleHold; PLAYERS]>> =
    LazyLock::new(|| Mutex::new(Default::default()));
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_hidpad_rumble(s: Object) {
    if let Some(s) = unsafe { s.cast::<jc::Snapshot>().as_ref() }
        && let Some(hold) = MOTORS.lock().unwrap().get_mut(s.player as usize)
    {
        hold.set(s.motor)
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn hidpad_rumble_clear_all() {
    *MOTORS.lock().unwrap() = Default::default()
}
unsafe extern "C" fn tick(_: Id) {
    let mut taken = [None; PLAYERS];
    for d in pads(Active) {
        if !d.rumbles() || d.steps.get() != 0 {
            continue;
        }
        let p = d.player() as usize;
        let motors = if let Some(v) = taken.get_mut(p) {
            *v.get_or_insert_with(|| MOTORS.lock().unwrap()[p].take())
        } else {
            Default::default()
        };
        if motors.iter().any(|v| v.on()) {
            d.off.set(3)
        } else if d.off.get() > 0 {
            d.off.set(d.off.get() - 1)
        } else {
            continue;
        }
        d.rumble(motors);
    }
}
fn sync_rumble() {
    let on = pads(Active).iter().any(|d| d.rumbles());
    HUB.with(|h| {
        if !h.timer.get().is_null() && h.ticking.replace(on) != on {
            unsafe {
                if on {
                    dispatch_resume(h.timer.get())
                } else {
                    dispatch_suspend(h.timer.get())
                }
            }
        }
    })
}
// GameController arbitration. A supported device gets a grace period. A
// silent profile is replaced only when both pad and profile are unambiguous.
fn changed() {
    unsafe { hidpad_models_changed() }
}
fn gc_seen(c: Id) -> bool {
    HUB.with(|h| {
        h.events
            .borrow()
            .as_ref()
            .is_some_and(|v| unsafe { send!(v.0,c"containsObject:",Id=>c;bool) })
    })
}
impl Pad {
    fn name_or_category(&self, c: Id) -> bool {
        equal(unsafe { send!(c,c"vendorName";Id) }, &self.name)
            || matches!(self.hint, GcHint::ByNameOrCategory(category)
                if unsafe { send!(send!(c,c"productCategory";Id),c"isEqualToString:",Id=>category;bool) })
    }
    fn listed(&self) -> bool {
        controllers().any(|c| has_pad(c) && self.name_or_category(c))
    }
    fn matches(&self, c: Id) -> bool {
        has_pad(c)
            && if self.model == PRO {
                equal(
                    unsafe { send!(c,c"productCategory";Id) },
                    c"Switch Pro Controller",
                )
            } else {
                self.name_or_category(c)
            }
    }
    fn unique(&self) -> Option<Id> {
        let now = unsafe { now_ns() };
        if HUB.with(|h| {
            h.pads.borrow().iter().any(|o| {
                o.id() != self.id()
                    && o.route.get() != Idle
                    && if self.model == PRO {
                        o.model == PRO && o.live(now)
                    } else {
                        o.name == self.name
                    }
            })
        }) {
            return None;
        }
        let mut profiles = controllers().filter(|&c| self.matches(c));
        let c = profiles.next()?;
        profiles.next().is_none().then_some(c)
    }
    fn unobserve(&self) {
        if !self.observing.replace(false) {
            return;
        }
        self.check_pending.set(false);
        self.observed.set(0);
        self.values(false);
        if !self.listening.get() {
            self.stop()
        }
    }
    fn observe(&self) {
        if !self.auto
            || self.observing.get()
            || self.unique().is_some_and(gc_seen)
            || !self.available()
            || !self.open()
        {
            return;
        }
        self.observing.set(true);
        self.observed.set(0);
        if self.model == PRO {
            self.reports(true)
        } else {
            self.values(true)
        }
        self.schedule();
    }
    fn compare(self: &Rc<Self>) {
        if self.check_pending.get() {
            return;
        }
        let Some(c) = self.unique() else { return };
        if gc_seen(c) {
            self.unobserve();
            return;
        }
        if unsafe { hidpad_can_compare(c) } == 0 {
            return;
        }
        self.check_pending.set(true);
        let profile = Owned(unsafe { objc_retain(c) });
        self.later(Watching, 200_000_000, move |p| {
            let c = profile.0;
            if !p.check_pending.replace(false)
                || p.unique() != Some(c)
                || unsafe { hidpad_can_compare(c) } == 0
            {
                return;
            }
            if gc_seen(c) {
                p.unobserve();
                return;
            }
            p.silent.replace(Some(profile));
            p.observing.set(false);
            p.observed.set(0);
            note!(
                "[hid] '{}': button input while GameController was silent, switching readers",
                p.label()
            );
            changed();
            if p.route.get() != Watching {
                return;
            }
            p.move_to(Removed);
            if p.model != PRO {
                p.use_pad()
            } else if p.open() {
                p.move_to(Active);
                p.begin_pro()
            }
        });
    }
    fn keep(self: &Rc<Self>) {
        if self.opened.get() != 0 {
            if self.off.get() > 0 && self.rumbles() {
                self.off.set(0);
                self.rumble(Default::default())
            }
            self.stop();
        }
        self.silent.replace(None);
        self.observing.set(false);
        self.check_pending.set(false);
        self.observed.set(0);
        self.twin.set(false);
        self.want.set(false);
        self.protocol.set(false);
        self.talks.set(false);
        self.full.set(false);
        self.steps.set(0);
        self.move_to(Watching);
        sync_listeners(self.model);
        self.observe();
        sync_rumble();
    }
    fn use_pad(self: &Rc<Self>) {
        if !self.available() {
            defer(self.hid);
            return;
        }
        forget(self.hid);
        if !self.open() {
            return;
        }
        self.move_to(Active);
        self.values(true);
        self.protocol.set(self.nin & 15 == 15);
        self.lights.set(-1);
        self.input.borrow_mut().unit = Default::default();
        if self.protocol.get() {
            self.reports(true)
        }
        self.schedule();
        unsafe { hidpad_attach(self.id()) };
        if self.protocol.get() {
            self.ask()
        } else {
            self.lights(self.player())
        }
        let msg = match self.input.borrow().elements.layout {
            Layout::Nintendo if self.protocol.get() => {
                "Nintendo report descriptor, asking for device info"
            }
            Layout::Nintendo => "Nintendo report 0x3F button numbering",
            Layout::Xbox => "Xbox 360 layout (Z / Rz triggers, Rx / Ry right stick)",
            Layout::Wired => "Switch wired layout (1 Y, 2 B, 3 A, 4 X)",
            Layout::Generic if self.model.0 != 0x2dc8 && env("DM_HID_MAP").is_none() => {
                "8BitDo numbering. DM_HID_LOG=1 logs button numbers for DM_HID_MAP"
            }
            _ => return,
        };
        note!(
            "controller '{}' (HID, {:04x}:{:04x}): {msg}",
            self.label(),
            self.model.0,
            self.model.1
        )
    }
    fn heard(self: &Rc<Self>, id: u8) {
        let now = unsafe { now_ns() };
        let was = self.live(now);
        if self.model == PRO && id == 0x30 {
            self.streams.set(true)
        }
        self.heard.set(now);
        if was {
            return;
        }
        if !HUB.with(|h| h.recount.replace(true)) {
            after(0, || {
                HUB.with(|h| h.recount.set(false));
                changed()
            })
        }
        if self.model != PRO && !self.protocol.get() {
            self.later(Watching, 0, |p| {
                if p.heard.get() != 0 {
                    p.stop()
                }
            })
        }
    }
}
fn sync_listeners(model: (i32, i32)) {
    let many = counting().filter(|p| p.model == model).nth(1).is_some();
    for p in pads(Watching).into_iter().filter(|p| p.model == model) {
        if !many
            || HUB.with(|h| h.disabled.get())
            || !p.eligible()
            || (model != PRO && p.heard.get() != 0)
            || !p.available()
        {
            let listening = p.listening.replace(false);
            if !p.observing.get() {
                p.stop()
            } else if listening {
                p.reports(false)
            }
        } else if !p.listening.get() && p.open() {
            p.reports(true);
            p.listening.set(true);
            p.schedule();
        }
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn hidpad_gc_event(c: Id) {
    if c.is_null() || gc_seen(c) {
        return;
    }
    HUB.with(|h| {
        let mut events = h.events.borrow_mut();
        let table = events.get_or_insert_with(|| {
            Owned(unsafe { objc_retain(send!(class(c"NSHashTable"),c"weakObjectsHashTable";Id)) })
        });
        unsafe { send!(table.0,c"addObject:",Id=>c;()) }
    });
    for p in pads(Watching) {
        if p.observing.get() && p.unique() == Some(c) {
            p.unobserve()
        }
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn hidpad_gc_disconnected(c: Id) {
    HUB.with(|h| {
        if !c.is_null()
            && let Some(events) = h.events.borrow().as_ref()
        {
            unsafe { send!(events.0,c"removeObject:",Id=>c;()) }
        }
    })
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn hidpad_gc_connected(c: Id) {
    if !has_pad(c) {
        return;
    }
    for p in pads(Active) {
        if p.silent
            .borrow()
            .as_ref()
            .is_some_and(|profile| controllers().any(|v| v == profile.0))
        {
            continue;
        }
        if p.hint != GcHint::Unsupported && !p.twin.get() && p.matches(c) {
            p.move_to(Removed);
            unsafe { hidpad_detach(p.id()) };
            p.keep();
        }
    }
    for p in pads(Watching) {
        if p.auto && p.matches(c) {
            p.observe()
        }
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn hidpad_gc_unread(c: Id) -> i32 {
    if c.is_null() {
        return 0;
    }
    let silent = HUB.with(|h| {
        h.pads
            .borrow()
            .iter()
            .any(|p| p.silent.borrow().as_ref().is_some_and(|v| v.0 == c))
    });
    i32::from(silent || counting().any(|p| p.want.get() && p.eligible() && p.matches(c)))
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn hidpad_twins_eval(gone: Id) {
    let now = unsafe { now_ns() };
    let mut wait = false;
    let (off, due) = HUB.with(|h| (h.disabled.get(), h.due.get()));
    let peers: Vec<_> = pads(Watching)
        .into_iter()
        .chain(pads(Active).into_iter().filter(|p| p.special()))
        .collect();
    for p in counting() {
        p.want.set(false);
        if off || !p.eligible() {
            continue;
        }
        let (mut count, mut all, mut taken) = (0, 0, false);
        for peer in &peers {
            if peer.model == p.model {
                all += 1;
                if peer.live(now) {
                    count += 1;
                    taken |= peer.twin.get()
                }
            }
        }
        let live = p.live(now);
        let shown = 1 + u8::from(live);
        if all >= 2 && p.shown.get() != shown && (!live || p.shown.get() != 0) {
            note!(
                "[hid] '{}' at location {:#x}, entry {:#x}: {}",
                p.label(),
                p.location(),
                entry(p.hid),
                if live {
                    "sending reports, counted"
                } else {
                    "no live reports, not counted"
                }
            );
            p.shown.set(shown);
        } else if live {
            p.shown.set(shown)
        }
        if live
            && count >= 2
            && count > controllers().filter(|&c| c != gone && p.matches(c)).count()
        {
            if taken || due {
                p.want.set(true)
            } else {
                wait = true
            }
        }
    }
    if wait && !HUB.with(|h| h.pending.replace(true)) {
        after(3 * SECOND, || {
            HUB.with(|h| {
                h.pending.set(false);
                h.due.set(true)
            });
            changed();
            HUB.with(|h| h.due.set(false))
        });
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn hidpad_twins_release() {
    for p in pads(Active) {
        if p.twin.get() && !p.want.get() {
            p.move_to(Removed);
            unsafe { hidpad_detach(p.id()) };
            p.keep();
        }
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn hidpad_twins_take(_gone: Id) {
    // Location order makes player assignments stable across restarts.
    while let Some(p) = pads(Watching)
        .into_iter()
        .filter(|p| p.want.get())
        .min_by_key(|p| p.location())
    {
        p.move_to(Removed);
        p.observing.set(false);
        p.check_pending.set(false);
        p.observed.set(0);
        p.stop();
        if !p.open() {
            continue;
        }
        p.twin.set(true);
        p.move_to(Active);
        if p.model == PRO {
            p.begin_pro()
        } else {
            {
                let e = &mut p.input.borrow_mut().elements;
                *e = Elements::new(e.layout, e.has)
            }
            p.values(true);
            p.schedule();
            unsafe { hidpad_attach(p.id()) };
        }
    }
}

// Nintendo subcommands, calibration reads and motion decoding.
impl Pad {
    fn begin_pro(self: &Rc<Self>) {
        {
            let mut i = self.input.borrow_mut();
            i.pro = Default::default();
            i.state = Default::default();
            i.motion = Default::default();
        }
        self.off.set(0);
        self.values(false);
        self.reports(true);
        self.message(&jc::output_report(self.next(), 0x48, &[1]), self.out_len())
            .submit();
        sync_rumble();
        self.schedule();
        unsafe { hidpad_attach(self.id()) };
        self.later(Active, STEP, |p| p.ask_calibration(3));
    }
    fn ask_calibration(self: &Rc<Self>, remaining: u8) {
        if !self.active_pro() || self.input.borrow().pro.cal != [0, 0] {
            return;
        }
        if remaining == 0 {
            note!(
                "[hid] '{}': no stick calibration answer, measuring reach",
                self.label()
            );
            return;
        }
        let factory = pad_pro_spi_read(self.next(), false);
        let user = pad_pro_spi_read(self.next(), true);
        for r in [factory, user] {
            let rc = unsafe { IOHIDDeviceSetReport(self.hid, 1, r[0] as isize, r.as_ptr(), 16) };
            if rc != 0 {
                note!(
                    "[hid] '{}': stick calibration request failed ({rc:#x}), measuring reach",
                    self.label()
                );
                return;
            }
        }
        self.later(Active, SECOND, move |p| p.ask_calibration(remaining - 1))
    }
    fn ask(self: &Rc<Self>) {
        self.tries.set(self.tries.get() + 1);
        self.steps.set(0);
        let ask = self.asks.get() + 1;
        self.asks.set(ask);
        self.write(&jc::handshake_report(0, self.next()).unwrap());
        self.later(Active, SECOND, move |p| {
            if !p.protocol.get() || p.answered.get() >= ask || p.asks.get() != ask {
                return;
            }
            if p.tries.get() < 3 {
                p.ask();
                return;
            }
            p.lights(p.player());
            note!(
                "[hid] '{}': no device info answer. Reading report 0x3F",
                p.label()
            );
        })
    }
    fn step(self: Rc<Self>) {
        let remaining = self.steps.get();
        if !self.protocol.get() || remaining == 0 {
            return;
        }
        self.steps.set(remaining - 1);
        if let Some(out) = jc::handshake_report(jc::HANDSHAKE_SUBS + 1 - remaining, self.next()) {
            self.write(&out);
        } else {
            self.lights.set(-1);
            self.lights(self.player())
        }
        if self.steps.get() > 0 {
            self.later(Active, STEP, Self::step)
        } else {
            self.later(Active, SECOND, |p| {
                if p.protocol.get() && !p.full.get() && p.steps.get() == 0 {
                    note!(
                        "[hid] '{}': no report 0x30 after handshake. Reading report 0x3F",
                        p.label()
                    )
                }
            });
        }
    }
    fn reply(self: &Rc<Self>, r: &[u8]) {
        if self.protocol.get() {
            if jc::reply_sub(r) == 2 {
                self.answered.set(self.asks.get());
                if self.steps.get() == 0 && (!self.talks.get() || !self.full.get()) {
                    self.talks.set(true);
                    self.steps.set(jc::HANDSHAKE_SUBS);
                    self.off.set(0);
                    disarm(self.hid);
                    sync_rumble();
                    self.later(Active, STEP, Self::step);
                    return;
                }
            }
            if self.input.borrow_mut().unit.calibrate(r) {
                note!("[hid] '{}': received IMU calibration", self.label());
                return;
            }
        }
        let pro = &mut self.input.borrow_mut().pro;
        let set = pro.spi_reply(r);
        for k in 0..2 {
            if set >> k & 1 != 0 {
                note!(
                    "[hid] '{}': {} stick, {} calibration. Rest {} {} reach {:?} {:?}",
                    self.label(),
                    if k == 0 { "left" } else { "right" },
                    if pro.cal[k] == 2 { "user" } else { "factory" },
                    pro.rest[2 * k],
                    pro.rest[2 * k + 1],
                    pro.reach[2 * k],
                    pro.reach[2 * k + 1]
                )
            }
        }
    }
    fn nintendo(self: &Rc<Self>, r: &[u8]) {
        self.heard(r[0]);
        if self.observing.get() && self.model == PRO && r[0] == 0x30 && r.len() >= 12 {
            let b = pad_pro_buttons(r);
            if b & !self.observed.get() != 0 {
                self.compare()
            }
            self.observed.set(b)
        }
        if !self.protocol.get() && !self.active_pro() {
            return;
        }
        if r[0] == 0x21 {
            self.reply(r);
            return;
        }
        if self.protocol.get() {
            if r[0] == 0x3f && self.full.replace(false) {
                note!(
                    "[hid] '{}': back in report 0x3F, asking for full mode again",
                    self.label()
                );
                if self.steps.get() == 0 {
                    self.tries.set(0);
                    self.ask()
                }
                return;
            }
            if r[0] == 0x30 && r.len() >= 49 && !self.full.replace(true) {
                note!(
                    "[hid] '{}': in full mode, reading report 0x30",
                    self.label()
                )
            }
            if !self.full.get() {
                return;
            }
        }
        {
            let mut input = self.input.borrow_mut();
            let Some((mut m, s)) = input.pro.decode(r) else {
                return;
            };
            if self.protocol.get() {
                m = input.elements.full_buttons(m, r[4])
            }
            input.state = (m, s);
        }
        unsafe { hidpad_read(self.id()) };
        if HUB.with(|h| h.motion_off.get()) {
            return;
        }
        let now = unsafe { now_ns() };
        if self.protocol.get() {
            let mut samples = [jc::Sample::default(); 3];
            let n = self
                .input
                .borrow_mut()
                .unit
                .input(r, true, now, &mut samples);
            for s in &samples[..n] {
                unsafe { hidpad_motion(self.id(), s.acc.as_ptr(), s.rot.as_ptr(), s.ns) }
            }
        } else {
            let samples = self.input.borrow_mut().motion.decode(r, now);
            for s in samples {
                unsafe { hidpad_motion(self.id(), s.acc.as_ptr(), s.rot.as_ptr(), s.ns) }
            }
        }
    }
}
// First-generation Steam Controller. Do not claim a client already used
// by Steam Input. Receiver interfaces stay idle until a controller appears.
fn steam_held(hid: Id) -> bool {
    unsafe {
        let mut it = 0;
        if IORegistryEntryGetChildIterator(
            IOHIDDeviceGetService(hid),
            c"IOService".as_ptr(),
            &mut it,
        ) != 0
        {
            return false;
        }
        let mut held = false;
        while !held {
            let child = IOIteratorNext(it);
            if child == 0 {
                break;
            }
            let prop =
                IORegistryEntryCreateCFProperty(child, ns(c"IOUserClientCreator"), null(), 0);
            let mut s = [0; 128];
            if !prop.is_null() {
                held = CFGetTypeID(prop) == CFStringGetTypeID()
                    && CFStringGetCString(prop, s.as_mut_ptr(), 128, 0x08000100) != 0
                    && CStr::from_ptr(s.as_ptr())
                        .to_bytes()
                        .ends_with(b", steam_osx");
                CFRelease(prop)
            }
            IOObjectRelease(child);
        }
        IOObjectRelease(it);
        held
    }
}
fn steam_ignored((vid, pid): (i32, i32)) -> bool {
    let Some(list) = env("SDL_GAMECONTROLLER_IGNORE_DEVICES") else {
        return false;
    };
    for part in list.to_bytes().split(|&b| b == b',') {
        let mut end = null_mut();
        // strtoul stops at a comma, slash or the list's NUL terminator.
        unsafe {
            if strtoul(part.as_ptr().cast(), &mut end, 16) as i32 == vid
                && *end == b'/' as c_char
                && strtoul(end.add(1), null_mut(), 16) as i32 == pid
            {
                return true;
            }
        }
    }
    false
}
impl Pad {
    fn steam_live(self: &Rc<Self>, live: bool) {
        if live == (self.route.get() == Active) {
            return;
        }
        if live {
            self.move_to(Active);
            let restore = [[0x85, 0, 0, 0, 0], [0x8e, 0, 0, 0, 0], [0x87, 3, 8, 0, 0]];
            FINAL
                .lock()
                .unwrap()
                .extend(restore.map(|r| self.message(&r, 64)));
            self.write(&[0x81]);
            self.write(&[0x87, 12, 49, 2, 0, 7, 7, 0, 8, 7, 0, 24, 0, 0]);
            note!(
                "Steam Controller in gamepad mode. Keyboard and mouse mappings return when the game quits."
            );
            unsafe { hidpad_attach(self.id()) }
        } else {
            disarm(self.hid);
            {
                let mut i = self.input.borrow_mut();
                i.steam = Default::default();
                i.state = Default::default()
            }
            unsafe { hidpad_read(self.id()) }
            self.move_to(Idle);
            unsafe { hidpad_detach(self.id()) }
        }
    }
    fn steam_report(self: &Rc<Self>, r: &[u8]) {
        let ble = self.model.1 == BLE;
        if !ble && r.len() >= 5 && r[..3] == [1, 0, 3] && matches!(r[4], 1 | 2) {
            self.steam_live(r[4] == 2);
            return;
        }
        {
            let mut i = self.input.borrow_mut();
            let s = &mut i.steam;
            if debug()
                && ble
                && r.len() >= 20
                && r[0] == 3
                && s.logged < 16
                && (r[1] & 7 != 0 || r[2] & 15 != 5)
            {
                note!("[hid] Steam Controller Bluetooth report {:02x?}", &r[..20]);
                s.logged += 1;
            }
            let was = s.bits;
            let Some(state) = (if ble { s.ble(r) } else { s.usb(r) }) else {
                return;
            };
            if debug() && was != s.bits {
                note!(
                    "[hid] Steam Controller bits {:#08x}, left pad {:?}, Switch buttons {:#x}",
                    s.bits,
                    s.left,
                    state.0
                )
            }
            i.state = state;
        }
        self.steam_live(true);
        unsafe { hidpad_read(self.id()) }
    }
    fn find_steam(self: &Rc<Self>) {
        if steam_ignored(self.model) {
            note!("Steam Input is providing the Steam Controller as a virtual gamepad");
            return;
        }
        if steam_held(self.hid) {
            note!(
                "Steam owns the Steam Controller. Start the game from Steam or quit Steam first."
            );
            return;
        }
        if !self.open() {
            return;
        }
        self.move_to(Idle);
        self.reports(true);
        self.schedule();
        if self.model.1 == RECEIVER {
            self.write(&[0xb4])
        } else {
            self.steam_live(true)
        }
    }
    fn find_ds3(self: &Rc<Self>) {
        if self.bluetooth {
            note!("DualShock 3 over Bluetooth is unsupported. Connect it by USB.");
            return;
        }
        if !self.open() {
            return;
        }
        self.reports(true);
        self.schedule();
        for id in [0xf2, 0xf5] {
            let mut buf = [0; 64];
            let mut n = 64;
            let rc = unsafe { IOHIDDeviceGetReport(self.hid, 2, id, buf.as_mut_ptr(), &mut n) };
            if id == 0xf2 && rc != 0 {
                note!("[RED] DualShock 3 could not enter operational mode ({rc:#x})");
                return;
            }
        }
        self.move_to(Active);
        unsafe { hidpad_attach(self.id()) };
        self.lights(self.player());
    }
}
unsafe extern "C" fn report(
    ctx: Id,
    status: i32,
    _: Id,
    kind: u32,
    _: u32,
    buf: *mut u8,
    len: isize,
) {
    if status != 0 || kind != 0 || buf.is_null() || !(1..=512).contains(&len) {
        return;
    }
    let Some(p) = current(ctx) else { return };
    let bytes = unsafe { std::slice::from_raw_parts(buf, len as usize) };
    if p.steam() {
        p.steam_report(bytes)
    } else if p.model == DS3 {
        {
            let mut i = p.input.borrow_mut();
            let prev = i.state;
            let Some(state) = i.ds.decode(bytes, prev) else {
                return;
            };
            i.state = state;
            if debug() {
                note!(
                    "[hid] DualShock 3 buttons {:#x}, sticks {:?}, triggers {} {}",
                    state.0,
                    state.1,
                    bytes[18],
                    bytes[19]
                )
            }
        }
        p.heard.set(unsafe { now_ns() });
        unsafe { hidpad_read(ctx) }
    } else {
        p.nintendo(bytes)
    }
}
unsafe extern "C" fn value(ctx: Id, status: i32, _: Id, v: Id) {
    if status != 0 || v.is_null() {
        return;
    }
    let Some(p) = current(ctx) else { return };
    if p.full.get() {
        return;
    }
    let e = unsafe { IOHIDValueGetElement(v) };
    let col = collection(e);
    if col & 3 == 2 {
        return;
    }
    let (page, usage, x, lo, hi) = unsafe {
        (
            IOHIDElementGetUsagePage(e),
            IOHIDElementGetUsage(e),
            IOHIDValueGetIntegerValue(v),
            IOHIDElementGetLogicalMin(e),
            IOHIDElementGetLogicalMax(e),
        )
    };
    let mut compare = false;
    {
        let st = &mut p.input.borrow_mut().elements;
        match (page, usage) {
            (9, 1..=32) => {
                let bit = 1 << (usage - 1);
                let pressed = x != 0 && st.buttons & bit == 0;
                if x != 0 {
                    st.buttons |= bit
                } else {
                    st.buttons &= !bit
                }
                compare = p.observing.get() && pressed;
                if pressed && debug() {
                    note!("[hid] {}: button usage {usage}", p.label())
                }
            }
            (12, 0x224) if col & 5 != 4 => {
                if debug() && x != 0 && !st.back {
                    note!("[hid] {}: consumer AC Back (0x224)", p.label())
                }
                st.back = x != 0;
            }
            (1, 0x39) => {
                st.hat = if x >= lo && x <= hi {
                    x.abs_diff(lo).min(8)
                } else {
                    8
                }
            }
            _ => {
                if unsafe { IOHIDElementIsRelative(e) } != 0 {
                    return;
                }
                let Some(a) = axis(page, usage) else { return };
                st.set_axis(a, x, lo, hi, unsafe { IOHIDElementGetReportSize(e) });
            }
        }
    }
    if compare {
        p.compare()
    }
    if !p.observing.get() {
        unsafe { hidpad_read(ctx) }
    }
}
unsafe extern "C" fn found(_: Id, status: i32, _: Id, hid: Id) {
    if status != 0
        || hid.is_null()
        || property(hid, SYNTH).cast_const() == unsafe { kCFBooleanTrue }
    {
        return;
    }
    let key = entry(hid);
    if HUB.with(|h| {
        h.pads
            .borrow()
            .iter()
            .any(|d| d.hid == hid || (key != 0 && entry(d.hid) == key))
    }) {
        return;
    }
    let model = (number(hid, c"VendorID"), number(hid, c"ProductID"));
    let name = if matches!(model, (STEAM, WIRED | RECEIVER | BLE)) {
        c"Steam Controller".to_owned()
    } else {
        let name = unsafe { send!(property(hid,c"Product"),c"UTF8String";Text) };
        if name.is_null() {
            c"HID gamepad".to_owned()
        } else {
            let s = unsafe { CStr::from_ptr(name) }.to_bytes();
            CString::new(&s[..s.len().min(63)]).unwrap()
        }
    };
    let p = Rc::new(Pad::new(hid, model, name));
    if p.steam() {
        if !HUB.with(|h| h.steam_off.get()) {
            p.find_steam()
        }
        return;
    }
    if model == DS3 {
        if !HUB.with(|h| h.ds3_off.get()) {
            p.find_ds3()
        }
        return;
    }
    if p.hint == GcHint::Unsupported {
        p.use_pad();
        return;
    }
    if p.hint == GcHint::Native || p.listed() {
        p.keep();
        changed();
        return;
    }
    p.move_to(Waiting);
    p.later(Waiting, 2 * SECOND, |p| {
        p.move_to(Removed);
        if p.listed() {
            p.keep();
            changed()
        } else if !p.available() {
            defer(p.hid)
        } else if matches!(p.hint, GcHint::ByNameOrCategory(_))
            && (steam_ignored(p.model) || steam_held(p.hid))
        {
            note!("[hid] Leaving '{}' to Steam Input", p.label())
        } else {
            note!(
                "[hid] '{}': GameController has not listed this device after 2 s. Reading as HID",
                p.label()
            );
            p.use_pad()
        }
    });
}
unsafe extern "C" fn removed(_: Id, _: i32, _: Id, hid: Id) {
    forget(hid);
    let Some(p) = HUB.with(|h| h.pads.borrow().iter().find(|d| d.hid == hid).cloned()) else {
        return;
    };
    let old = p.route.get();
    let counted = old == Watching || (old == Active && p.special());
    p.move_to(Removed);
    if old == Active {
        unsafe { hidpad_detach(p.id()) }
    }
    p.stop();
    sync_rumble();
    if counted {
        sync_listeners(p.model);
        changed()
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn hidpad_retry() {
    let waiting: Vec<_> = HUB.with(|h| {
        h.waiting
            .borrow()
            .iter()
            .map(|d| Owned(unsafe { objc_retain(d.0) }))
            .collect()
    });
    for hid in waiting {
        unsafe { found(NIL, 0, NIL, hid.0) }
    }
}
// The controller registry borrows the stable Rc allocation from attach
// through detach, including during the final player cleanup callbacks.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn hidpad_name(p: Id) -> Text {
    unsafe { (*p.cast::<Pad>()).name.as_ptr() }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn hidpad_state(p: Id, buttons: *mut u64, sticks: *mut i32) {
    let d = unsafe { &*p.cast::<Pad>() };
    let input = d.input.borrow();
    let (b, s) = if d.full() {
        input.state
    } else {
        input.elements.state()
    };
    unsafe {
        buttons.write(b);
        sticks.cast::<[i32; 4]>().write(s)
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn hidpad_full(p: Id) -> i32 {
    unsafe { (*p.cast::<Pad>()).full().into() }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn hidpad_twin_or_virtual(p: Id) -> i32 {
    unsafe { (*p.cast::<Pad>()).special().into() }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn hidpad_lights(p: Id, player: i32) {
    unsafe { (*p.cast::<Pad>()).lights(player) }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn hidpad_rumbles(p: Id) -> i32 {
    unsafe { (*p.cast::<Pad>()).rumbles().into() }
}
fn matching() -> Id {
    unsafe {
        let array = send!(class(c"NSMutableArray"),c"array";Id);
        for (vid, pid) in [
            (0, 5),
            (0, 4),
            PRO,
            DS3,
            (STEAM, WIRED),
            (STEAM, RECEIVER),
            (STEAM, BLE),
        ] {
            let dict = send!(class(c"NSMutableDictionary"),c"dictionary";Id);
            let put =
                |key: &CStr, value: Id| send!(dict,c"setObject:forKey:",Id=>value,Id=>ns(key);());
            let n = |value: i32| send!(class(c"NSNumber"),c"numberWithInt:",i32=>value;Id);
            if vid == 0 {
                put(
                    SYNTH,
                    send!(class(c"NSNumber"),c"numberWithBool:",bool=>false;Id),
                );
                put(c"DeviceUsagePage", n(1));
                put(c"DeviceUsage", n(pid));
            } else {
                put(c"VendorID", n(vid));
                put(c"ProductID", n(pid));
                if vid == STEAM {
                    put(c"DeviceUsagePage", n(0xff00))
                }
            }
            send!(array,c"addObject:",Id=>dict;());
        }
        array
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn hidpad_start() {
    if !enabled("DM_HID_PADS", true) || HUB.with(|h| !h.manager.get().is_null()) {
        return;
    }
    // Independent devices are opened only after admission. One refused
    // collection must not prevent access to the other gamepads.
    let manager = unsafe { IOHIDManagerCreate(null(), 8) };
    if manager.is_null() {
        return;
    }
    HUB.with(|h| {
        h.manager.set(manager);
        h.log.set(enabled("DM_HID_LOG", false));
        h.disabled.set(!enabled("DM_PAD_IDENTICAL", true));
        h.motion_off
            .set(!enabled("DM_MOTION", true) || !enabled("DM_MOTION_HID", true));
        h.steam_off.set(!enabled("DM_STEAM_PAD", true));
        h.ds3_off.set(!enabled("DM_DS3", true));
    });
    unsafe {
        QUEUE.store(
            dispatch_queue_create(c"dm.hidpad.out".as_ptr(), NIL),
            std::sync::atomic::Ordering::Release,
        );
        atexit(restore);
        let timer =
            dispatch_source_create(&raw const _dispatch_source_type_timer, 0, 0, main_queue());
        if !timer.is_null() {
            HUB.with(|h| h.timer.set(timer));
            dispatch_source_set_timer(timer, dispatch_time(0, 15_000_000), 15_000_000, 1_000_000);
            dispatch_source_set_event_handler_f(timer, tick);
        }
        IOHIDManagerSetDeviceMatchingMultiple(manager, matching());
        IOHIDManagerRegisterDeviceMatchingCallback(manager, Some(found), NIL);
        IOHIDManagerRegisterDeviceRemovalCallback(manager, Some(removed), NIL);
        IOHIDManagerScheduleWithRunLoop(manager, CFRunLoopGetMain(), kCFRunLoopCommonModes);
    }
}
