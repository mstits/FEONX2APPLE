// SPDX-License-Identifier: MIT
//! Run the same Joy-Con sessions against the pinned header and Rust transport.
//! All HID callbacks run on this thread. Queues advance only when pumped here.
use std::{cell::RefCell, collections::HashMap, ffi::c_char, ptr::null_mut, rc::Rc};

#[path = "../metal_library.rs"]
mod metal_library;
use metal_library::{Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string};

#[cfg(not(reference))]
#[path = "../input.rs"]
mod input;
#[cfg(not(reference))]
#[path = "../pad_jc1_proto.rs"]
mod pad_jc1_proto;
#[cfg(not(reference))]
#[path = "../pad_pro_proto.rs"]
pub mod pad_pro_proto;
#[cfg(not(reference))]
#[path = "../switch2_proto.rs"]
pub mod switch2_proto;
#[cfg(not(reference))]
#[path = "../pad_jc1.rs"]
mod transport;
use transport::*;

// Adapt the pinned implementation's private list and pad fields to the same
// accessors exposed by native/pad_jc1.rs. Keep pads opaque outside this module.
#[cfg(reference)]
mod transport {
    use super::{Id, c_char};
    use std::ffi::c_void;
    #[repr(C)]
    struct DevicePrefix {
        hid: Id,
        pid: i32,
        right: i32,
        id: u64,
        report: [u8; 512],
        counter: u8,
        last: [u8; 49],
        have: i32,
    }
    #[repr(C)]
    struct Pad {
        side: [*const DevicePrefix; 2],
        name: [c_char; 32],
        player: i32,
        alone: i32,
        told: u32,
        next: *mut Pad,
    }

    unsafe extern "C" {
        static mut g_jc1_manager: Id;
        static mut g_jc1_pads: *mut Pad;
        fn jc1_pad_home(p: Id) -> i32;
        fn jc1_pad_ab(p: Id, a: *mut i32, b: *mut i32);
        fn jc1_pad_sync(p: *mut Pad);
        pub(super) fn jc1_pad_state(p: Id, buttons: *mut u64, sticks: *mut i32) -> i32;
        pub(super) fn jc1_gc_unread(controller: Id) -> i32;
        pub(super) fn dm_jc1_start(merge: i32);
        pub(super) fn dm_jc1_active(on: i32);
        pub(super) fn dm_jc1_rumble(snapshot: *const c_void);
        pub(super) fn jc1_rumble_clear_all();
    }

    pub(super) unsafe fn jc1_manager_active() -> i32 {
        unsafe { (!g_jc1_manager.is_null()).into() }
    }
    pub(super) unsafe fn jc1_sync_all() {
        unsafe {
            let mut pad = g_jc1_pads;
            while !pad.is_null() {
                jc1_pad_sync(pad);
                pad = (*pad).next;
            }
        }
    }
    pub(super) unsafe fn jc1pad_name(p: Id) -> *const c_char {
        unsafe { (&raw const (*p.cast::<Pad>()).name).cast() }
    }
    pub(super) unsafe fn jc1pad_buttons(
        p: Id,
        home: &mut i32,
        a: &mut i32,
        b: &mut i32,
        can: &mut i32,
    ) {
        unsafe {
            *home = jc1_pad_home(p);
            *a = 0;
            *b = 0;
            jc1_pad_ab(p, a, b);
            let right = (*p.cast::<Pad>()).side[1];
            *can = (!right.is_null() && (*right).have != 0).into();
        }
    }
}

type Match = unsafe extern "C" fn(Id, i32, Id, Id);
type Report = unsafe extern "C" fn(Id, i32, Id, u32, u32, *mut u8, isize);
type Task = Rc<dyn Fn()>;
const SECOND: u64 = 1_000_000_000;
const RUMBLE: u64 = 15_000_000;
const STEP: u64 = 60_000_000;
const ERROR: i32 = 0xe00002bc_u32 as i32;
const NOT_OPEN: i32 = 0xe00002cd_u32 as i32;

unsafe extern "C" {
    fn dm_log(fmt: *const c_char, ...);
    fn objc_allocateClassPair(parent: Id, name: *const c_char, extra: usize) -> Id;
    fn objc_registerClassPair(class: Id);
    fn class_addMethod(
        class: Id,
        selector: Id,
        imp: extern "C" fn(Id, Id) -> Id,
        types: *const c_char,
    ) -> bool;
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    static _dispatch_main_q: u8;
    static kCFBooleanTrue: Id;
    static kCFRunLoopCommonModes: Id;
    fn CFRunLoopGetMain() -> Id;
}

fn object() -> Id {
    unsafe { send!(objc_getClass(c"NSObject".as_ptr()), c"new"; Id) }
}

#[derive(Default)]
struct Timer {
    action: Option<Task>,
    interval: u64,
    active: bool,
}

#[derive(Default)]
struct Hid {
    pid: i32,
    opened: bool,
    fail: bool,
    synthetic: bool,
    buffer: *mut u8,
    callback: Option<Report>,
    ctx: Id,
}

#[derive(Default)]
struct State {
    trial: i32,
    mode: i32,
    blocked: bool,
    schedule: i32,
    swap: i32,
    tick: u64,
    delayed: Vec<Task>,
    writes: Vec<Task>,
    changes: Vec<Task>,
    timers: HashMap<Id, Timer>,
    devices: HashMap<Id, Hid>,
    add: Option<Match>,
    remove: Option<Match>,
    pads: [Id; 8],
    players: [i32; 8],
    controller: Id,
    category: Id,
}
impl State {
    fn index(&self, pad: Id) -> usize {
        self.pads.iter().position(|&p| p == pad).unwrap()
    }
    fn active_timers(&self) -> usize {
        self.timers.values().filter(|t| t.active).count()
    }
}
thread_local! { static STATE: RefCell<State> = RefCell::default(); }

// Release the state borrow before invoking any transport callback. These can
// synchronously register devices, read pads, or enqueue another callback.
fn state<T>(f: impl FnOnce(&mut State) -> T) -> T {
    STATE.with_borrow_mut(f)
}

#[unsafe(no_mangle)]
extern "C" fn now_ns() -> u64 {
    state(|s| s.tick)
}

fn advance(ns: u64) {
    state(|s| s.tick += ns);
}

fn drain(queue: fn(&mut State) -> &mut Vec<Task>) {
    for task in state(|s| std::mem::take(queue(s))) {
        task();
    }
}

fn flush() {
    drain(|s| &mut s.writes);
    drain(|s| &mut s.changes);
}

fn handshake() {
    flush();
    for _ in 0..7 {
        advance(STEP);
        drain(|s| &mut s.delayed);
        flush();
    }
    assert!(state(|s| s.delayed.is_empty()));
}

fn fire(interval: u64) {
    let actions = state(|s| {
        s.timers
            .values()
            .filter(|t| t.active && t.interval == interval)
            .map(|t| t.action.clone().unwrap())
            .collect::<Vec<_>>()
    });
    for action in actions {
        action();
    }
}

fn running(timer: Id, on: bool) {
    state(|s| {
        let t = s.timers.get_mut(&timer).unwrap();
        assert_ne!(t.active, on);
        assert!(t.action.is_some() && matches!(t.interval, RUMBLE | SECOND));
        eprintln!("timer {} {}", t.interval, i32::from(on));
        t.active = on;
    });
}

#[unsafe(no_mangle)]
extern "C" fn dispatch_source_create(kind: Id, handle: usize, mask: usize, queue: Id) -> Id {
    assert!(!kind.is_null() && handle == 0 && mask == 0 && !queue.is_null());
    let timer = object();
    state(|s| assert!(s.timers.insert(timer, Timer::default()).is_none()));
    timer
}

#[unsafe(no_mangle)]
extern "C" fn dispatch_source_set_timer(timer: Id, when: u64, interval: u64, slack: u64) {
    assert_eq!(when, interval);
    assert_eq!(
        slack,
        if interval == RUMBLE {
            1_000_000
        } else {
            100_000_000
        }
    );
    state(|s| s.timers.get_mut(&timer).unwrap().interval = interval);
}

#[unsafe(no_mangle)]
extern "C" fn dispatch_resume(timer: Id) {
    running(timer, true);
}
#[unsafe(no_mangle)]
extern "C" fn dispatch_suspend(timer: Id) {
    running(timer, false);
}
#[unsafe(no_mangle)]
extern "C" fn dispatch_time(base: u64, offset: i64) -> u64 {
    base.wrapping_add_signed(offset)
}

fn set_handler(timer: Id, task: Task) {
    state(|s| s.timers.get_mut(&timer).unwrap().action = Some(task));
}
fn after(when: u64, queue: Id, task: Task) {
    assert!(when == STEP && !queue.is_null());
    state(|s| s.delayed.push(task));
}
fn enqueue(queue: Id, task: Task) {
    assert!(!queue.is_null());
    state(|s| {
        if queue == (&raw const _dispatch_main_q).cast_mut().cast() {
            s.changes.push(task);
        } else {
            s.writes.push(task);
        }
    });
}
fn sync(queue: Id, task: Task) {
    assert!(!queue.is_null());
    drain(|s| &mut s.writes);
    task();
}

#[cfg(not(reference))]
mod tasks {
    use super::*;
    type Function = unsafe extern "C" fn(Id);

    fn task(ctx: Id, f: Function) -> Task {
        Rc::new(move || unsafe { f(ctx) })
    }
    #[unsafe(no_mangle)]
    extern "C" fn dispatch_source_set_event_handler_f(timer: Id, f: Function) {
        set_handler(timer, task(null_mut(), f));
    }
    #[unsafe(no_mangle)]
    extern "C" fn dispatch_after_f(when: u64, queue: Id, ctx: Id, f: Function) {
        after(when, queue, task(ctx, f));
    }
    #[unsafe(no_mangle)]
    extern "C" fn dispatch_async_f(queue: Id, ctx: Id, f: Function) {
        enqueue(queue, task(ctx, f));
    }
    #[unsafe(no_mangle)]
    extern "C" fn dispatch_sync_f(queue: Id, ctx: Id, f: Function) {
        sync(queue, task(ctx, f));
    }
}

#[cfg(reference)]
mod tasks {
    use super::*;
    // Apple Blocks ABI prefix for the pinned header's void (^)(void).
    // Copy stack blocks before the enqueuing call returns and keep any
    // captures alive until the main thread has finished running the block.
    #[repr(C)]
    struct Header {
        isa: Id,
        flags: i32,
        reserved: i32,
        invoke: unsafe extern "C" fn(*const Header),
    }
    unsafe extern "C" {
        fn _Block_copy(block: Id) -> *const Header;
        fn _Block_release(block: *const Header);
    }
    struct Block(*const Header);
    impl Drop for Block {
        fn drop(&mut self) {
            unsafe { _Block_release(self.0) }
        }
    }
    impl Block {
        fn run(&self) {
            unsafe { ((*self.0).invoke)(self.0) }
        }
    }
    fn task(block: Id) -> Task {
        let copy = Block(unsafe { _Block_copy(block) });
        assert!(!copy.0.is_null());
        Rc::new(move || copy.run())
    }
    #[unsafe(no_mangle)]
    extern "C" fn dispatch_source_set_event_handler(timer: Id, block: Id) {
        set_handler(timer, task(block));
    }
    #[unsafe(no_mangle)]
    extern "C" fn dispatch_after(when: u64, queue: Id, block: Id) {
        after(when, queue, task(block));
    }
    #[unsafe(no_mangle)]
    extern "C" fn dispatch_async(queue: Id, block: Id) {
        enqueue(queue, task(block));
    }
    #[unsafe(no_mangle)]
    extern "C" fn dispatch_sync(queue: Id, block: Id) {
        sync(queue, task(block));
    }
}

// Use real Foundation object identities for HID handles, since both
// implementations retain them until all pending output has completed.
#[unsafe(no_mangle)]
extern "C" fn IOHIDManagerCreate(allocator: Id, flags: u32) -> Id {
    assert!(allocator.is_null() && flags == 0);
    object()
}

#[unsafe(no_mangle)]
extern "C" fn IOHIDManagerSetDeviceMatchingMultiple(manager: Id, matches: Id) {
    assert!(!manager.is_null());
    unsafe {
        assert_eq!(send!(matches, c"count"; usize), 2);
        for (index, pid) in [0x2006, 0x2007].into_iter().enumerate() {
            let dict = send!(matches, c"objectAtIndex:", usize => index; Id);
            assert_eq!(send!(dict, c"count"; usize), 2);
            for (key, value) in [(c"VendorID", 0x057e), (c"ProductID", pid)] {
                let actual = send!(dict, c"objectForKey:", Id => string(key); Id);
                let expected =
                    send!(objc_getClass(c"NSNumber".as_ptr()), c"numberWithInt:", i32 => value; Id);
                assert!(send!(expected, c"isEqual:", Id => actual; bool));
            }
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn IOHIDManagerRegisterDeviceMatchingCallback(manager: Id, f: Option<Match>, ctx: Id) {
    assert!(!manager.is_null() && f.is_some() && ctx.is_null());
    state(|s| s.add = f);
}

#[unsafe(no_mangle)]
extern "C" fn IOHIDManagerRegisterDeviceRemovalCallback(manager: Id, f: Option<Match>, ctx: Id) {
    assert!(!manager.is_null() && f.is_some() && ctx.is_null());
    state(|s| s.remove = f);
}

fn schedule(manager: Id, run: Id, key: Id, change: i32) {
    assert!(!manager.is_null());
    unsafe {
        assert_eq!(run, CFRunLoopGetMain());
        assert_eq!(key, kCFRunLoopCommonModes);
    }
    state(|s| s.schedule += change);
}

#[unsafe(no_mangle)]
extern "C" fn IOHIDManagerScheduleWithRunLoop(manager: Id, run: Id, key: Id) {
    schedule(manager, run, key, 1);
}

#[unsafe(no_mangle)]
extern "C" fn IOHIDManagerUnscheduleFromRunLoop(manager: Id, run: Id, key: Id) {
    schedule(manager, run, key, -1);
}

#[unsafe(no_mangle)]
extern "C" fn IOHIDManagerOpen(manager: Id, flags: u32) -> i32 {
    assert!(!manager.is_null() && flags == 0);
    state(|s| {
        assert!(s.add.is_some() && s.remove.is_some() && s.schedule == 1);
        if s.mode < 0 { ERROR } else { 0 }
    })
}

#[unsafe(no_mangle)]
extern "C" fn IOHIDDeviceGetProperty(device: Id, key: Id) -> Id {
    state(|s| unsafe {
        let d = &s.devices[&device];
        if send!(key, c"isEqual:", Id => string(c"GCSyntheticDevice"); bool) {
            return if d.synthetic {
                kCFBooleanTrue
            } else {
                null_mut()
            };
        }
        assert!(send!(key, c"isEqual:", Id => string(c"ProductID"); bool));
        send!(objc_getClass(c"NSNumber".as_ptr()), c"numberWithInt:", i32 => d.pid; Id)
    })
}

#[unsafe(no_mangle)]
extern "C" fn IOHIDDeviceRegisterInputReportCallback(
    device: Id,
    buffer: *mut u8,
    len: isize,
    callback: Option<Report>,
    ctx: Id,
) {
    state(|s| {
        let d = s.devices.get_mut(&device).unwrap();
        assert!(!buffer.is_null() && len == 512 && callback.is_none() == ctx.is_null());
        if callback.is_none() {
            assert!(d.callback.is_some() && buffer == d.buffer);
        }
        d.buffer = buffer;
        d.callback = callback;
        d.ctx = ctx;
    });
}

#[unsafe(no_mangle)]
extern "C" fn IOHIDDeviceOpen(device: Id, flags: u32) -> i32 {
    state(|s| {
        let d = s.devices.get_mut(&device).unwrap();
        assert!(!d.opened && flags == 0 && d.callback.is_some());
        if d.fail {
            return NOT_OPEN;
        }
        d.opened = true;
        0
    })
}

#[unsafe(no_mangle)]
extern "C" fn IOHIDDeviceClose(device: Id, flags: u32) -> i32 {
    state(|s| {
        let d = s.devices.get_mut(&device).unwrap();
        assert!(d.opened && flags == 0 && d.callback.is_none() && s.writes.is_empty());
        d.opened = false;
    });
    0
}

#[unsafe(no_mangle)]
extern "C" fn IOHIDDeviceSetReport(
    device: Id,
    kind: u32,
    rid: isize,
    bytes: *const u8,
    len: isize,
) -> i32 {
    state(|s| {
        let d = &s.devices[&device];
        assert!(d.opened && kind == 1 && len == 49 && !bytes.is_null());
        let bytes = unsafe { &*bytes.cast::<[u8; 49]>() };
        assert_eq!(rid, isize::from(bytes[0]));
        let hex = b"0123456789abcdef";
        let out = bytes.map(|b| [hex[usize::from(b >> 4)], hex[usize::from(b & 15)]]);
        eprintln!(
            "out {:x} {}",
            d.pid,
            std::str::from_utf8(out.as_flattened()).unwrap()
        );
        if s.trial % 17 == 0 && bytes[1] == 2 {
            ERROR
        } else {
            0
        }
    })
}

#[unsafe(no_mangle)]
extern "C" fn dm_motion_clear_hid(player: i32) {
    eprintln!("clear {player}");
}
#[unsafe(no_mangle)]
extern "C" fn dm_motion_clear_joy(player: i32, side: i32) {
    eprintln!("clear joy {player} {side}");
}
#[unsafe(no_mangle)]
extern "C" fn dm_motion_set_hid(player: i32, acc: *const f32, rot: *const f32, ns: u64) {
    // Use the host logger's hexadecimal floats for exact trace comparisons.
    unsafe {
        let [ax, ay, az] = (*acc.cast::<[f32; 3]>()).map(f64::from);
        let [rx, ry, rz] = (*rot.cast::<[f32; 3]>()).map(f64::from);
        dm_log(
            c"motion %d %llu %a %a %a %a %a %a".as_ptr(),
            player,
            ns,
            ax,
            ay,
            az,
            rx,
            ry,
            rz,
        );
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_motion_set_joy(player: i32, side: i32, acc: *const f32, rot: *const f32, ns: u64) {
    eprint!("side {side} ");
    dm_motion_set_hid(player, acc, rot, ns);
}
#[unsafe(no_mangle)]
extern "C" fn dm_joy_attach(player: i32, sides: u32) {
    eprintln!("npad {player} {sides}");
}
#[unsafe(no_mangle)]
extern "C" fn dm_joy_set(player: i32, side: i32, buttons: u64, x: i32, y: i32) {
    eprintln!("joy {player} {side} {buttons} {x} {y}");
}
#[unsafe(no_mangle)]
extern "C" fn dm_joy_npad(player: i32, side: i32) -> u32 {
    state(|s| ((player + s.trial + side * 2 + s.swap) % 10) as u32)
}

#[unsafe(no_mangle)]
extern "C" fn jc1pad_player(p: Id) -> i32 {
    state(|s| {
        if s.mode == 3 {
            0
        } else {
            s.players[s.index(p)]
        }
    })
}
#[unsafe(no_mangle)]
extern "C" fn jc1pad_blocked() -> i32 {
    state(|s| s.blocked.into())
}
#[unsafe(no_mangle)]
extern "C" fn jc1pad_read(p: Id) {
    let mut buttons = 0;
    let mut sticks = [0; 4];
    let [mut home, mut a, mut b, mut can] = [-1; 4];
    let have = unsafe { jc1_pad_state(p, &mut buttons, sticks.as_mut_ptr()) };
    unsafe { jc1pad_buttons(p, &mut home, &mut a, &mut b, &mut can) };
    let index = state(|s| {
        let i = s.index(p);
        if have != 0 && buttons != 0 && s.players[i] < 0 {
            s.players[i] = (s.trial + i as i32) % 8;
        }
        i as i32
    });
    let [lx, ly, rx, ry] = sticks;
    unsafe {
        dm_log(
            c"read %d %s %d %llu %d %d %d %d %d %d %d %d".as_ptr(),
            index,
            jc1pad_name(p),
            have,
            buttons,
            lx,
            ly,
            rx,
            ry,
            home,
            a,
            b,
            can,
        );
    }
}
#[unsafe(no_mangle)]
extern "C" fn jc1pad_attach(p: Id) {
    let index = state(|s| {
        let i = s.index(null_mut());
        s.pads[i] = p;
        s.players[i] = -1;
        i as i32
    });
    unsafe { dm_log(c"attach %d %s".as_ptr(), index, jc1pad_name(p)) };
    jc1pad_read(p);
}
#[unsafe(no_mangle)]
extern "C" fn jc1pad_detach(p: Id) {
    state(|s| {
        let i = s.index(p);
        eprintln!("detach {i}");
        s.pads[i] = null_mut();
    });
}

// Supply only the productCategory selector read by both transports.
fn controller() -> Owned {
    extern "C" fn category(_: Id, _: Id) -> Id {
        state(|s| s.category)
    }
    unsafe {
        let class = objc_allocateClassPair(
            objc_getClass(c"NSObject".as_ptr()),
            c"TestJoyCon".as_ptr(),
            0,
        );
        assert!(!class.is_null());
        assert!(class_addMethod(
            class,
            sel_registerName(c"productCategory".as_ptr()),
            category,
            c"@@:".as_ptr()
        ));
        objc_registerClassPair(class);
        Owned(send!(class, c"new"; Id))
    }
}
#[unsafe(no_mangle)]
extern "C" fn jc1_models_changed() {
    let controller = state(|s| s.controller);
    eprint!("gc");
    for name in [
        c"Nintendo Switch Joy-Con (L)",
        c"Nintendo Switch Joy-Con (R)",
        c"Nintendo Switch Joy-Con (L/R)",
        c"Other (R)",
    ] {
        state(|s| s.category = unsafe { string(name) });
        eprint!(" {}", unsafe { jc1_gc_unread(controller) });
    }
    state(|s| s.category = null_mut());
    eprintln!();
}

struct Device {
    handle: Owned,
}
impl Device {
    fn new(pid: i32) -> Self {
        let device = Owned(object());
        state(|s| {
            let hid = Hid {
                pid,
                ..Hid::default()
            };
            assert!(s.devices.insert(device.0, hid).is_none());
        });
        Self { handle: device }
    }
    fn id(&self) -> Id {
        self.handle.0
    }
    fn with<T>(&self, f: impl FnOnce(&mut Hid) -> T) -> T {
        state(|s| f(s.devices.get_mut(&self.id()).unwrap()))
    }
    fn connect(&self, result: i32) {
        let add = state(|s| s.add.unwrap());
        unsafe { add(null_mut(), result, null_mut(), self.id()) };
    }
    fn disconnect(&self) {
        let remove = state(|s| s.remove.unwrap());
        unsafe { remove(null_mut(), 0, null_mut(), self.id()) };
        self.with(|d| assert!(!d.opened && d.callback.is_none()));
    }
    fn callback(&self) -> (Report, Id, *mut u8) {
        self.with(|d| {
            assert!(d.opened);
            (d.callback.unwrap(), d.ctx, d.buffer)
        })
    }
    fn emit(&self, rid: u32, len: isize) {
        let (callback, ctx, buffer) = self.callback();
        unsafe { callback(ctx, 0, self.id(), 0, rid, buffer, len) };
    }
    fn write(&self, report: &[u8; 49]) {
        let (_, _, buffer) = self.callback();
        // Registration guarantees 512 writable bytes until close. Keep no
        // mutable slice alive when the transport reads the report back.
        unsafe { buffer.copy_from_nonoverlapping(report.as_ptr(), report.len()) };
    }
    fn malformed(&self) {
        let (callback, ctx, buffer) = self.callback();
        unsafe {
            buffer.write_bytes(0, 512);
            buffer.write(0x30);
        }
        self.emit(0x30, 48);
        self.emit(0x20, 49);
        unsafe {
            callback(ctx, ERROR, null_mut(), 0, 0x30, buffer, 49);
            callback(ctx, 0, null_mut(), 1, 0x30, buffer, 49);
            buffer.write(0x21);
        }
        self.emit(0x30, 49);
    }

    fn calibrate(&self, kind: i32) {
        let trial = state(|s| s.trial);
        let mut r = [0; 49];
        r[0] = 0x21;
        r[13] = 0x90;
        r[14] = 0x10;
        if kind == 0 {
            put16(&mut r, 15, 0x6020);
            r[19] = 24;
            let gyro_scale = if trial & 1 != 0 { 15335 } else { 13371 };
            for i in 0..3 {
                let offset = 2 * i as usize;
                put16(&mut r, 20 + offset, i + trial);
                put16(&mut r, 26 + offset, 16000 + trial - i);
                put16(&mut r, 32 + offset, 5 * i + trial % 3);
                put16(&mut r, 38 + offset, gyro_scale + i);
            }
        } else {
            put16(&mut r, 15, if kind == 1 { 0x603d } else { 0x8010 });
            r[19] = if kind == 1 { 18 } else { 22 };
            for i in 0..2 {
                let mut base = 20 + i as usize * usize::from(r[19]) / 2;
                if kind == 2 {
                    r[base..base + 2].copy_from_slice(&[0xb2, 0xa1]);
                    base += 2;
                }
                for j in 0..3 {
                    let v = if j == 1 - i {
                        2048 + trial
                    } else {
                        1200 + 30 * j + 70 * kind
                    };
                    stick_pair(&mut r, base + 3 * j as usize, v, v + 16);
                }
            }
        }
        self.write(&r);
        self.emit(0x21, 19 + isize::from(r[19]));
        self.emit(0x21, 20 + isize::from(r[19]));
    }

    fn input(&self, counter: i32, code: i32, motion: Motion) {
        let trial = state(|s| s.trial);
        let mut r = [0; 49];
        r[0] = 0x30;
        r[1] = counter as u8;
        r[3] = code as u8;
        r[4] = (trial + counter) as u8;
        r[5] = code as u8;
        stick_pair(
            &mut r,
            6,
            (trial * 83 + counter * 23) & 4095,
            2048 + trial * 3,
        );
        stick_pair(
            &mut r,
            9,
            (trial * 53 + counter * 31) & 4095,
            2096 - trial * 5,
        );
        for j in 0..18 {
            let v = match motion {
                Motion::Off => break,
                Motion::Stationary if j % 6 == 1 => 4096,
                Motion::Stationary => 17 + counter % 3,
                Motion::Moving => trial * 153 + counter * 201 + j * 3917,
            };
            put16(&mut r, 13 + 2 * j as usize, v);
        }
        self.write(&r);
        self.emit(0x30, 49);
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        state(|s| {
            let d = s.devices.remove(&self.id()).unwrap();
            assert!(!d.opened && d.callback.is_none());
        });
    }
}

enum Motion {
    Off,
    Moving,
    Stationary,
}

fn put16(bytes: &mut [u8], offset: usize, value: i32) {
    bytes[offset..offset + 2].copy_from_slice(&(value as u16).to_le_bytes());
}
fn stick_pair(bytes: &mut [u8], offset: usize, x: i32, y: i32) {
    bytes[offset] = x as u8;
    bytes[offset + 1] = ((x >> 8) | (y << 4)) as u8;
    bytes[offset + 2] = (y >> 4) as u8;
}

fn motors(pulse: bool) {
    // dm_haptic_state from hle_haptics.h. Each motor has low/high pairs
    // of amplitude and frequency, including out-of-range player probes.
    #[repr(C)]
    struct Snapshot {
        player: i32,
        epoch: u64,
        motor: [[f32; 4]; 2],
    }
    let trial = state(|s| s.trial);
    for player in -1..9 {
        let motor = [0, 1].map(|i| {
            let a = ((trial + 3 * player + i * 23) % 103) as f32 / 100.;
            [
                if pulse { a } else { 0. },
                (30 + trial * 4 + i * 20) as f32,
                if pulse { 1. - a } else { 0. },
                (81 + trial * 8 + i * 100) as f32,
            ]
        });
        let snapshot = Snapshot {
            player,
            epoch: 0,
            motor,
        };
        unsafe { dm_jc1_rumble((&raw const snapshot).cast()) };
    }
}

fn session(trial: i32, merge: bool) {
    use Motion::{Moving, Off, Stationary};

    eprintln!("trial {trial}");
    state(|s| s.trial = trial);
    advance(9 * SECOND);
    let left = Device::new(0x2006);
    let right = Device::new(0x2007);
    let bad = Device::new(0x2009);
    bad.connect(0);
    bad.with(|d| {
        d.pid = 0x2006;
        d.synthetic = true;
    });
    bad.connect(0);
    bad.with(|d| {
        d.synthetic = false;
        d.fail = true;
    });
    bad.connect(0);
    bad.with(|d| assert!(!d.opened && d.callback.is_none()));
    left.connect(ERROR);
    left.with(|d| assert!(!d.opened));

    let (first, second) = if trial % 2 != 0 {
        (&left, &right)
    } else {
        (&right, &left)
    };
    first.connect(0);
    first.connect(0);
    jc1_models_changed();
    if trial % 3 == 0 {
        first.disconnect();
        first.connect(0);
    }
    first.malformed();
    jc1_models_changed();
    first.input(1, 1, Off);
    if trial % 4 == 0 {
        handshake();
    }
    first.input(2, trial, Moving);
    second.connect(0);
    fire(RUMBLE);
    handshake();

    for device in [&left, &right] {
        if trial % 5 != 0 {
            device.calibrate(0);
        }
        if trial % 2 != 0 {
            device.calibrate(1);
        }
        if trial % 3 != 0 {
            device.calibrate(2);
        }
        if trial % 7 == 0 {
            device.calibrate(1);
        }
    }

    for j in 0..10 {
        advance(if j == 4 { 2_000_000 } else { RUMBLE });
        let device = if j % 2 != 0 { &left } else { &right };
        device.input(3 + j, trial * 9 + j * 61, Moving);
        match j {
            2 => right.input(3 + j, 0, Moving),
            3 => unsafe { dm_jc1_active(0) },
            5 => unsafe { dm_jc1_active(1) },
            _ => {}
        }
        state(|s| s.blocked = j == 6);
        flush();
    }
    if trial % 16 == 0 {
        for i in 0..140 {
            advance(RUMBLE);
            left.input(15 + i, 0, Stationary);
            if i == 70 {
                left.calibrate(0);
            }
        }
    }
    motors(true);
    motors(false);
    fire(RUMBLE);
    flush();
    motors(true);
    fire(RUMBLE);
    unsafe { jc1_rumble_clear_all() };
    for _ in 0..5 {
        fire(RUMBLE);
    }
    flush();

    // Reassign, split and rejoin the sides, then exercise watchdog backoff.
    state(|s| {
        s.swap = (trial + 1) % 7;
        if !s.pads[0].is_null() {
            s.players[0] = (trial + 3) % 8;
        }
    });
    unsafe { jc1_sync_all() };
    advance(SECOND);
    first.input(160, 0x30, Moving);
    fire(SECOND);
    handshake();
    advance(3 * SECOND);
    first.input(161, 0x30, Moving);
    if !merge {
        state(|s| assert!(!s.pads[1].is_null()));
    }
    left.input(162, 0x40, Moving);
    right.input(163, 0x40, Moving);
    advance(3 * SECOND);
    second.input(164, 0x40, Moving);
    if !merge {
        state(|s| assert_ne!(s.pads[0].is_null(), s.pads[1].is_null()));
    }
    for i in 0..4 {
        advance(SECOND << i);
        fire(SECOND);
        handshake();
    }
    first.disconnect();
    second.input(166, trial * 19, Moving);
    motors(true);
    fire(RUMBLE);
    second.disconnect();
    second.disconnect();
    unsafe { jc1_rumble_clear_all() };
    flush();
    state(|s| {
        assert_eq!(s.active_timers(), 1);
        assert!(s.delayed.is_empty());
        assert!(s.pads.iter().all(|p| p.is_null()));
    });
}

fn run(mode: i32) {
    let merge = mode == 3;
    let controller = controller();
    state(|s| {
        s.mode = mode;
        s.controller = controller.0;
    });
    unsafe { dm_jc1_start(merge.into()) };
    let active = unsafe { jc1_manager_active() != 0 };
    if mode <= 0 {
        state(|s| {
            assert!(s.schedule == 0 && !active && s.active_timers() == 0);
            if mode == 0 {
                assert!(s.add.is_none() && s.remove.is_none());
            }
        });
        return;
    }
    state(|s| assert!(active && s.schedule == 1 && s.active_timers() == 1));
    for i in 0..64 {
        let pool = unsafe { objc_autoreleasePoolPush() };
        session((mode - 1) * 64 + i, merge);
        unsafe { objc_autoreleasePoolPop(pool) };
    }
}

fn main() {
    let args = std::env::args().collect::<Vec<_>>();
    assert_eq!(args.len(), 2);
    let pool = unsafe { objc_autoreleasePoolPush() };
    run(args[1].parse().unwrap());
    unsafe { objc_autoreleasePoolPop(pool) };
}
