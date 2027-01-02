// SPDX-License-Identifier: MIT
//! Run the same controller sessions against the pinned adapter and its Rust port.
//! TestDev, TestElem, TestValue and TestGC are the pin's Foundation-only doubles.
#[cfg(rust)]
#[path = "../input.rs"]
mod input;
#[path = "../metal_library.rs"]
mod metal_library;
#[cfg(rust)]
#[allow(dead_code)]
#[path = "../pad_jc1_proto.rs"]
mod pad_jc1_proto;
#[cfg(rust)]
#[path = "../pad_pro_proto.rs"]
pub mod pad_pro_proto;
#[cfg(rust)]
#[path = "../switch2_proto.rs"]
pub mod switch2_proto;

use adapter::*;
use metal_library::{Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string};
use std::{
    cell::{Cell, RefCell},
    ffi::{CStr, c_char, c_void},
    fmt::Write,
    ptr::{self, null_mut},
};

const NIL: Id = null_mut();
type Match = unsafe extern "C" fn(Id, i32, Id, Id);
type Report = unsafe extern "C" fn(Id, i32, Id, u32, u32, *mut u8, isize);
type Job = unsafe extern "C" fn(Id);
const STEAM_VID: i32 = 0x28de;
const STEAM_RECEIVER: i32 = 0x1142;
const STEAM_BLE: i32 = 0x1106;
const STEAM_WIRED: i32 = 0x1102;
const ERROR: i32 = 0xe00002bc_u32 as i32;
const NOT_PERMITTED: i32 = 0xe00002e2_u32 as i32;

unsafe extern "C" {
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(token: Id);
    fn CFRunLoopGetMain() -> Id;
    static kCFRunLoopCommonModes: Id;
    static kCFBooleanFalse: Id;
    static kCFBooleanTrue: Id;
    fn CFEqual(a: Id, b: Id) -> u8;
    fn CFRetain(obj: *const c_void) -> *const c_void;
    fn snprintf(out: *mut c_char, n: usize, format: *const c_char, ...) -> i32;

    static _dispatch_main_q: u8;
    fn dispatch_async(queue: Id, block: Id);
    fn test_dispatch_after(when: u64, queue: Id, block: Id);
    static mut timer_now: u64;
    fn advance_timers(ns: u64);
    static mut ntimers: i32;

    fn elem(output: i32, report: u32, page: u32, usage: u32) -> Id;
    static mut g_gc: Id;
    static mut g_supports: bool;
    static mut opens: i32;
    static mut nouts: i32;
    static mut out_len: [isize; 128];
    static mut out_bytes: [[u8; 64]; 128];
    static mut nfeats: i32;
    static mut feats: [[u8; 64]; 64];
    static mut ngets: i32;
    static mut feat_gets: [isize; 64];
}

#[cfg(reference)]
mod adapter {
    use super::{Id, Job, NIL, c_char, c_void};
    // Clang provides byte offsets for members read directly by controllers_mac.
    include!(env!("FEO_HID_FIELDS"));
    unsafe extern "C" {
        pub(super) fn hidpad_start();
        pub(super) fn hidpad_retry();
        pub(super) fn hidpad_twins_eval(gone: Id);
        pub(super) fn hidpad_twins_release();
        pub(super) fn hidpad_twins_take(gone: Id);
        pub(super) fn hidpad_gc_connected(c: Id);
        pub(super) fn hidpad_gc_disconnected(c: Id);
        pub(super) fn hidpad_gc_event(c: Id);
        pub(super) fn hidpad_gc_unread(c: Id) -> i32;
        pub(super) fn hidpad_full(p: Id) -> i32;
        pub(super) fn hidpad_rumbles(p: Id) -> i32;
        pub(super) fn hidpad_lights(p: Id, player: i32);
        pub(super) fn dm_hidpad_rumble(s: *const c_void);
        pub(super) fn hidpad_rumble_clear_all();
        fn pad_hid_buttons(st: Id) -> u64;
        fn pad_hid_sticks(st: Id, sticks: *mut i32);
        fn hidpad_rumble_tick();
        fn hidpad_steam_exit();
        fn hidpad_rumble_exit();
        static mut g_hidpad_out: Id;
        fn dispatch_sync_f(queue: Id, context: Id, run: Job);
    }
    pub(super) unsafe fn hidpad_twin_or_virtual(p: Id) -> i32 {
        unsafe {
            i32::from(
                *p.byte_add(TWIN).cast::<i32>() != 0 || *p.byte_add(VIRTUAL_HID).cast::<i32>() != 0,
            )
        }
    }
    pub(super) unsafe fn hidpad_name(p: Id) -> *const c_char {
        unsafe { p.byte_add(NAME).cast() }
    }
    pub(super) unsafe fn hidpad_state(p: Id, buttons: *mut u64, sticks: *mut i32) {
        unsafe {
            if hidpad_full(p) != 0 {
                *buttons = p.byte_add(PRO_M).cast::<u64>().read();
                sticks.copy_from_nonoverlapping(p.byte_add(PRO_S).cast(), 4);
            } else {
                *buttons = pad_hid_buttons(p.byte_add(ST));
                pad_hid_sticks(p.byte_add(ST), sticks);
            }
        }
    }
    pub(super) fn test_tick() {
        unsafe { hidpad_rumble_tick() }
    }
    pub(super) fn test_drain() {
        extern "C" fn noop(_: Id) {}
        unsafe { dispatch_sync_f(g_hidpad_out, NIL, noop) }
    }
    pub(super) fn test_exit() {
        unsafe {
            hidpad_steam_exit();
            hidpad_rumble_exit();
        }
    }
}

#[cfg(rust)]
mod adapter {
    include!(env!("FEO_HID_SOURCE"));
    pub(super) fn test_tick() {
        unsafe { tick(NIL) }
    }
    pub(super) fn test_drain() {
        drain()
    }
    pub(super) fn test_exit() {
        restore()
    }
}

// Dispatch only main-queue work through the deterministic clock. Actual output
// writes are asynchronous and must be drained by the adapter before closing.
#[unsafe(no_mangle)]
unsafe extern "C" fn test_dispatch_async(queue: Id, block: Id) {
    unsafe {
        if queue == (&raw const _dispatch_main_q).cast_mut().cast() {
            test_dispatch_after(timer_now, queue, block);
        } else {
            dispatch_async(queue, block);
        }
    }
}

#[cfg(rust)]
mod jobs {
    use super::{Id, Job, test_dispatch_after, test_dispatch_async};
    unsafe extern "C" {
        static _NSConcreteStackBlock: [Id; 32];
    }
    // Both submission functions copy a stack block before returning. Its raw
    // context is owned by the adapter and is consumed once by the callback.
    #[repr(C)]
    struct Block {
        isa: *const Id,
        flags: i32,
        reserved: i32,
        invoke: unsafe extern "C" fn(*const Block),
        descriptor: *const [usize; 2],
        context: Id,
        job: Job,
    }
    unsafe extern "C" fn invoke(block: *const Block) {
        unsafe { ((*block).job)((*block).context) }
    }
    fn block(context: Id, job: Job) -> Block {
        static DESCRIPTOR: [usize; 2] = [0, size_of::<Block>()];
        Block {
            isa: (&raw const _NSConcreteStackBlock).cast(),
            flags: 0,
            reserved: 0,
            invoke,
            descriptor: &DESCRIPTOR,
            context,
            job,
        }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn test_after_f(when: u64, queue: Id, context: Id, job: Job) {
        let mut b = block(context, job);
        unsafe { test_dispatch_after(when, queue, (&raw mut b).cast()) }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn test_async_f(queue: Id, context: Id, job: Job) {
        let mut b = block(context, job);
        unsafe { test_dispatch_async(queue, (&raw mut b).cast()) }
    }
}

thread_local! {
    static ADD: Cell<Option<Match>> = const { Cell::new(None) };
    static REMOVE: Cell<Option<Match>> = const { Cell::new(None) };
    static HELD: Cell<bool> = const { Cell::new(false) };
    static AVAILABLE: Cell<bool> = const { Cell::new(true) };
    static COMPARE: Cell<bool> = const { Cell::new(true) };
    static PLAYER: Cell<i32> = const { Cell::new(0) };
    static ACTIVE: RefCell<Vec<Id>> = const { RefCell::new(Vec::new()) };
}

fn new(class: &CStr) -> Owned {
    let object = unsafe { send!(objc_getClass(class.as_ptr()), c"new"; Id) };
    assert!(!object.is_null());
    Owned(object)
}

#[unsafe(no_mangle)]
extern "C" fn IOHIDManagerCreate(allocator: Id, options: u32) -> Id {
    assert!(allocator.is_null());
    assert_eq!(options, 8); // kIOHIDManagerOptionIndependentDevices
    let manager = new(c"NSObject");
    unsafe { CFRetain(manager.0).cast_mut() }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn IOHIDManagerSetDeviceMatchingMultiple(manager: Id, list: Id) {
    assert!(!manager.is_null());
    unsafe {
        assert_eq!(send!(list, c"count"; usize), 7);
        for i in 0..7 {
            let dict = send!(list, c"objectAtIndex:", usize => i; Id);
            let get = |key| send!(dict, c"objectForKey:", Id => string(key); Id);
            let number = |key| send!(get(key), c"intValue"; i32);
            let synthetic =
                send!(get(c"GCSyntheticDevice"), c"isEqual:", Id => kCFBooleanFalse; bool);
            println!(
                "match {} {} {} {} {}",
                number(c"VendorID"),
                number(c"ProductID"),
                number(c"DeviceUsagePage"),
                number(c"DeviceUsage"),
                i32::from(synthetic)
            );
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn IOHIDManagerRegisterDeviceMatchingCallback(manager: Id, cb: Option<Match>, ctx: Id) {
    assert!(!manager.is_null() && ctx.is_null());
    ADD.set(cb);
}
#[unsafe(no_mangle)]
extern "C" fn IOHIDManagerRegisterDeviceRemovalCallback(manager: Id, cb: Option<Match>, ctx: Id) {
    assert!(!manager.is_null() && ctx.is_null());
    REMOVE.set(cb);
}
#[unsafe(no_mangle)]
extern "C" fn IOHIDManagerScheduleWithRunLoop(manager: Id, run_loop: Id, mode: Id) {
    assert!(!manager.is_null());
    unsafe {
        assert_eq!(run_loop, CFRunLoopGetMain());
        assert_eq!(mode, kCFRunLoopCommonModes);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn IORegistryEntryGetChildIterator(
    entry: u32,
    plane: *const c_char,
    it: *mut u32,
) -> i32 {
    assert_ne!(entry, 0);
    unsafe {
        assert_eq!(CStr::from_ptr(plane), c"IOService");
        *it = 1;
    }
    0
}
#[unsafe(no_mangle)]
extern "C" fn IOIteratorNext(it: u32) -> u32 {
    assert_eq!(it, 1);
    if HELD.get() { 2 } else { 0 }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn IORegistryEntryCreateCFProperty(
    entry: u32,
    key: Id,
    allocator: Id,
    options: u32,
) -> Id {
    assert_eq!(entry, 2);
    assert!(allocator.is_null() && options == 0);
    unsafe {
        assert_ne!(CFEqual(key, string(c"IOUserClientCreator")), 0);
        CFRetain(string(c"pid 123, steam_osx")).cast_mut()
    }
}
#[unsafe(no_mangle)]
extern "C" fn IOObjectRelease(object: u32) -> i32 {
    assert_ne!(object, 0);
    0
}

#[unsafe(no_mangle)]
extern "C" fn hidpad_available(hid: Id) -> i32 {
    assert!(!hid.is_null());
    AVAILABLE.get().into()
}
#[unsafe(no_mangle)]
extern "C" fn hidpad_can_compare(c: Id) -> i32 {
    i32::from(!c.is_null() && COMPARE.get())
}
#[unsafe(no_mangle)]
extern "C" fn hidpad_player(p: Id) -> i32 {
    assert!(!p.is_null());
    PLAYER.get()
}
#[unsafe(no_mangle)]
extern "C" fn hidpad_models_changed() {
    unsafe {
        hidpad_twins_eval(NIL);
        hidpad_twins_release();
        hidpad_twins_take(NIL);
    }
}

fn active_count() -> usize {
    ACTIVE.with_borrow(Vec::len)
}
fn lights(player: i32) {
    let first = ACTIVE.with_borrow(|pads| pads[0]);
    unsafe { hidpad_lights(first, player) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hidpad_attach(p: Id) {
    assert!(active_count() < 4);
    ACTIVE.with_borrow_mut(|pads| pads.push(p));
    unsafe {
        let name = CStr::from_ptr(hidpad_name(p)).to_string_lossy();
        println!(
            "add {name} {} {}",
            hidpad_full(p),
            hidpad_twin_or_virtual(p)
        );
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hidpad_detach(p: Id) {
    ACTIVE.with_borrow_mut(|pads| {
        let index = pads.iter().position(|&pad| pad == p).unwrap();
        pads.swap_remove(index);
    });
    let name = unsafe { CStr::from_ptr(hidpad_name(p)) };
    println!("drop {}", name.to_string_lossy());
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hidpad_read(p: Id) {
    let mut mask = 0;
    let mut sticks = [0; 4];
    unsafe {
        hidpad_state(p, &mut mask, sticks.as_mut_ptr());
        let [x, y, rx, ry] = sticks;
        println!(
            "read {mask:x} {x} {y} {rx} {ry} {} {}",
            hidpad_full(p),
            hidpad_rumbles(p)
        );
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hidpad_motion(p: Id, acc: *const [f32; 3], rot: *const [f32; 3], ns: u64) {
    assert!(!p.is_null());
    // Retain the original %a trace, including the sign of zero.
    let mut buf = [0; 256];
    unsafe {
        let [x, y, z] = (*acc).map(f64::from);
        let [pitch, yaw, roll] = (*rot).map(f64::from);
        let count = snprintf(
            buf.as_mut_ptr(),
            buf.len(),
            c"%a %a %a %a %a %a".as_ptr(),
            x,
            y,
            z,
            pitch,
            yaw,
            roll,
        );
        assert!((count as usize) < buf.len());
        println!(
            "motion {ns} {}",
            CStr::from_ptr(buf.as_ptr()).to_str().unwrap()
        );
    }
}

fn advance(ms: u64) {
    unsafe { advance_timers(ms * 1_000_000) }
    test_drain();
}

struct Device(Owned);
impl Device {
    fn create(vid: i32, pid: i32, entry: u64, location: u32) -> Self {
        let device = new(c"TestDev");
        unsafe {
            send!(device.0, c"setVid:", i32 => vid; ());
            send!(device.0, c"setPid:", i32 => pid; ());
            send!(device.0, c"setLoc:", isize => location as isize; ());
            send!(device.0, c"setEntry:", u64 => entry; ());
            send!(device.0, c"setName:", Id => string(c"Test gamepad"); ());
            send!(device.0, c"setTransport:", Id => string(c"USB"); ());
        }
        Self(device)
    }
    fn id(&self) -> Id {
        self.0.0
    }
    fn bluetooth(&self) {
        unsafe { send!(self.id(), c"setTransport:", Id => string(c"Bluetooth"); ()) }
    }
    fn elements(&self, elements: &[Id]) {
        unsafe {
            let array = send!(objc_getClass(c"NSArray".as_ptr()), c"arrayWithObjects:count:",
                *const Id => elements.as_ptr(), usize => elements.len(); Id);
            send!(self.id(), c"setElements:", Id => array; ());
        }
    }
    fn opened(&self) -> bool {
        unsafe { send!(self.id(), c"opened"; i32) != 0 }
    }
    fn connect(&self) {
        let add = ADD.get().unwrap();
        // Simulate one failed callback, a match and a duplicate match.
        for result in [-1, 0, 0] {
            unsafe { add(NIL, result, NIL, self.id()) }
        }
        advance(0);
    }
    fn remove(self) {
        let d = self.id();
        unsafe {
            REMOVE.get().unwrap()(NIL, 0, NIL, d);
            assert!(!self.opened());
            assert_eq!(send!(d, c"scheduled"; i32), 0);
            assert!(send!(d, c"callback"; Option<Report>).is_none());
            assert!(send!(d, c"valueCallback"; Option<Match>).is_none());
        }
    }
    fn report(&self, bytes: &[u8]) {
        let d = self.id();
        unsafe {
            let callback = send!(d, c"callback"; Option<Report>).unwrap();
            let buffer = send!(d, c"buffer"; *mut u8);
            assert!(!buffer.is_null() && send!(d, c"scheduled"; i32) != 0);
            let ctx = send!(d, c"context"; Id);
            ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, bytes.len());
            callback(
                ctx,
                0,
                d,
                0,
                u32::from(bytes[0]),
                buffer,
                bytes.len() as isize,
            );
        }
        advance(15);
    }
    fn value(&self, element: Id, value: isize) {
        let d = self.id();
        let v = new(c"TestValue");
        unsafe {
            let callback = send!(d, c"valueCallback"; Option<Match>).unwrap();
            assert_ne!(send!(d, c"scheduled"; i32), 0);
            send!(v.0, c"setElement:", Id => element; ());
            send!(v.0, c"setValue:", isize => value; ());
            callback(send!(d, c"valueContext"; Id), 0, d, v.0);
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut result = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(result, "{b:02x}").unwrap();
    }
    result
}

fn dump() {
    test_drain();
    // The real serial output queue has completed all writes to the doubles.
    unsafe {
        let (output_count, feature_count, open_count, get_count) = (nouts, nfeats, opens, ngets);
        assert!((0..=128).contains(&output_count));
        assert!((0..=64).contains(&feature_count) && (0..=64).contains(&get_count));
        for i in 0..output_count as usize {
            let n = out_len[i] as usize;
            println!("out {n} {}", hex(&out_bytes[i][..n]));
        }
        for feature in &feats[..feature_count as usize] {
            println!("feature {}", hex(feature));
        }
        println!("opens {open_count} gets {get_count}");
        for id in &feat_gets[..get_count as usize] {
            println!("get {id}");
        }
        opens = 0;
        nouts = 0;
        nfeats = 0;
        ngets = 0;
    }
}

#[repr(C)]
struct Haptics {
    player: i32,
    epoch: u64,
    motor: [[f32; 4]; 2],
}

#[cfg(rust)]
#[derive(Clone, Copy, Debug, PartialEq)]
enum PhysicalCase {
    Absent,
    NoGamepad,
    ListedAlias,
    PromptAlias,
    ListedName,
    Unrelated,
    Deferred,
    Denied,
    Keyboard,
    Mouse,
    Unplugged,
    SteamOwned,
    Synthetic,
    OutputOnly,
    VirtualTransport,
    VirtualPad,
}

struct Trials(u32);
impl Trials {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        self.0
    }
    fn fill(&mut self, bytes: &mut [u8], shift: u32) {
        for byte in bytes {
            *byte = (self.next() >> shift) as u8;
        }
    }
    fn device(&mut self, vid: i32, pid: i32, entry: u64) -> Device {
        Device::create(vid, pid, entry, self.next())
    }
    fn buzz(&mut self) {
        let mut state = Haptics {
            player: PLAYER.get(),
            epoch: 1,
            motor: [
                [(self.next() % 100) as f32 / 100., 160., 0.4, 320.],
                [0.6, 180., 0., 320.],
            ],
        };
        unsafe { dm_hidpad_rumble((&raw const state).cast()) }
        test_tick();
        test_tick();
        state.motor = [[0.; 4]; 2];
        unsafe { dm_hidpad_rumble((&raw const state).cast()) }
        for _ in 0..5 {
            test_tick();
        }
        unsafe { hidpad_rumble_clear_all() }
        test_drain();
    }
    fn generic(&mut self, i: usize) {
        const MODELS: [(i32, i32); 5] = [
            (0x2dc8, 0x301b),
            (0x45e, 0x28e),
            (0xf0d, 0xf0),
            (0xe6f, 0x185),
            (0x20d6, 0xa711),
        ];
        let (vid, pid) = MODELS[i % MODELS.len()];
        let device = self.device(vid, pid, 10);
        // No queued writes remain. Only the main thread consults this setting.
        unsafe {
            if i.is_multiple_of(3) {
                std::env::set_var("DM_HID_MAP", "A=32,minus=1,B=0,LS=4,UNK=3,RS=33");
            } else {
                std::env::remove_var("DM_HID_MAP");
            }
        }
        let count = if i % 5 == 1 { 6 } else { 8 };
        let mut elements = Vec::new();
        for j in 0..count {
            let (page, usage) = if j < 6 {
                (1, 0x30 + j)
            } else {
                (2, 0xc5 - (j - 6))
            };
            unsafe {
                let e = elem(0, 1, page, usage);
                if i % 2 == 1 {
                    send!(e, c"setMin:", isize => -1; ());
                    send!(e, c"setMax:", isize => 0; ());
                    send!(e, c"setReportSize:", u32 => 16; ());
                } else {
                    send!(e, c"setMin:", isize => -32768; ());
                    send!(e, c"setMax:", isize => 32767; ());
                }
                elements.push(e);
            }
        }
        device.elements(&elements);
        AVAILABLE.set(!i.is_multiple_of(7));
        device.connect();
        if !AVAILABLE.get() {
            assert!(!device.opened());
            AVAILABLE.set(true);
            unsafe { hidpad_retry() }
        }
        let alias = self.device(vid, pid, 10);
        alias.connect();
        assert!(!alias.opened());
        alias.remove();
        assert_eq!(active_count(), 1);
        for element in elements {
            device.value(element, self.next() as i16 as isize);
        }
        unsafe {
            let button = elem(0, 1, 9, 1 + (i % 32) as u32);
            device.value(button, 1);
            device.value(button, 0);
            send!(button, c"setParent:", Id => elem(0, 0, 1, 6); ());
            device.value(button, 1);
            let hat = elem(0, 1, 1, 0x39);
            send!(hat, c"setMin:", isize => 1; ());
            send!(hat, c"setMax:", isize => 8; ());
            device.value(hat, (i % 11) as isize);
            let back = elem(0, 1, 12, 0x224);
            let consumer = elem(0, 0, 12, 1);
            send!(back, c"setParent:", Id => consumer; ());
            device.value(back, 1);
            send!(consumer, c"setParent:", Id => elem(0, 0, 1, 5); ());
            device.value(back, 1);
        }
        device.remove();
    }
    fn nintendo(&mut self, i: usize) {
        let device = self.device(0, 0, 12);
        device.elements(&unsafe {
            [
                elem(0, 0x3f, 9, 1),
                elem(0, 0x21, 1, 0),
                elem(1, 1, 1, 0),
                elem(0, 0x30, 1, 0),
                elem(1, 0x10, 1, 0),
            ]
        });
        device.connect();
        assert_eq!(active_count(), 1);
        let x = unsafe { elem(0, 0x3f, 1, 0x30) };
        unsafe { send!(x, c"setMax:", isize => 65535; ()) }
        device.value(x, 30000);
        device.value(x, self.next() as u16 as isize);
        if i.is_multiple_of(8) {
            advance(3200);
        } else {
            let mut r = [0; 49];
            r[0] = 0x21;
            r[13..15].copy_from_slice(&[128, 2]);
            device.report(&r[..15]);
            advance(480);
            lights((PLAYER.get() + 1) % 8);
            r[0] = 0x30;
            for n in [18, 49, 49] {
                self.fill(&mut r[1..], 16);
                device.report(&r[..n]);
            }
            self.buzz();
            if i % 2 == 1 {
                r[0] = 0x3f;
                device.report(&r[..12]);
            }
        }
        device.remove();
        advance(4000);
    }
    fn steam(&mut self, i: usize) {
        let pid = [STEAM_RECEIVER, STEAM_BLE, STEAM_WIRED][i % 3];
        let device = self.device(STEAM_VID, pid, 13);
        HELD.set(i.is_multiple_of(13));
        device.connect();
        if HELD.replace(false) {
            assert!(!device.opened());
            return;
        }
        let mut r = [0; 64];
        r[..5].copy_from_slice(&[1, 0, 3, 0, 2]);
        if pid == STEAM_RECEIVER && i % 2 == 1 {
            device.report(&r);
        }
        for j in 0..4 {
            self.fill(&mut r[3..], 20);
            if pid == STEAM_BLE {
                r[..4].copy_from_slice(&[3, 128, 0xf4, 3]);
                device.report(&r[..20]);
                r[1] = if j == 0 { 194 } else { 193 };
                device.report(&r[..20]);
            } else {
                r[2] = 1;
                device.report(&r);
            }
        }
        assert_eq!(active_count(), 1);
        if pid == STEAM_RECEIVER {
            r[2] = 3;
            r[4] = 1;
            device.report(&r);
            assert_eq!(active_count(), 0);
            r[4] = 2;
            device.report(&r);
        }
        test_exit();
        device.remove();
    }
    fn dualshock(&mut self, i: usize) {
        let device = self.device(0x54c, 0x268, 14);
        if i.is_multiple_of(11) {
            unsafe { send!(device.id(), c"setRefuseGetReport:", i32 => ERROR; ()) }
        } else if i.is_multiple_of(13) {
            device.bluetooth();
        }
        device.connect();
        if device.opened() {
            let mut r = [0; 49];
            r[0] = 1;
            device.report(&r);
            for j in 0..5 {
                self.fill(&mut r[2..], 12);
                if j == 0 {
                    r[18..20].fill(0);
                }
                device.report(&r);
                device.report(&r);
            }
            lights(-1);
        }
        device.remove();
    }
    fn profiles(&mut self, i: usize) {
        let device = self.device(0x45e, 0x28e, 15);
        let profile = new(c"TestGC");
        let c = profile.0;
        unsafe {
            g_supports = true;
            send!(device.id(), c"setVirtualDevice:", Id => kCFBooleanTrue; ());
            let gamepad =
                send!(objc_getClass(c"NSNumber".as_ptr()), c"numberWithInt:", i32 => 1; Id);
            send!(c, c"setExtendedGamepad:", Id => gamepad; ());
            send!(c, c"setVendorName:", Id => send!(device.id(), c"name"; Id); ());
            if !i.is_multiple_of(4) {
                send!(g_gc, c"addObject:", Id => c; ());
            }
            device.connect();
            if i.is_multiple_of(4) {
                advance(2100);
                assert_eq!(active_count(), 1);
                send!(g_gc, c"addObject:", Id => c; ());
                hidpad_gc_connected(c);
                assert_eq!(active_count(), 0);
            } else {
                COMPARE.set(i % 4 != 1);
                device.value(elem(0, 1, 9, 2), 1);
                if i % 4 == 2 {
                    hidpad_gc_event(c);
                }
                advance(250);
                println!("virtual {} {}", hidpad_gc_unread(c), active_count());
                COMPARE.set(true);
            }
            device.remove();
            hidpad_gc_disconnected(c);
            send!(g_gc, c"removeAllObjects"; ());
        }
        let a = self.device(0x57e, 0x2009, 16);
        let b = self.device(0x57e, 0x2009, 17);
        b.bluetooth();
        unsafe {
            send!(c, c"setProductCategory:", Id => string(c"Switch Pro Controller"); ());
            send!(g_gc, c"addObject:", Id => c; ());
        }
        a.connect();
        b.connect();
        let mut r = [0; 49];
        r[0] = 0x30;
        a.report(&r);
        b.report(&r);
        advance(2600);
        a.report(&r);
        b.report(&r);
        // Drain queued vibration enable before synchronous calibration reads.
        advance(375);
        advance(175);
        assert_eq!(active_count(), 2);
        assert_ne!(unsafe { hidpad_gc_unread(c) }, 0);
        self.fill(&mut r[1..], 16);
        b.report(&r);
        self.buzz();
        a.remove();
        b.remove();
        unsafe {
            send!(g_gc, c"removeAllObjects"; ());
            g_supports = false;
        }
        advance(4000);
    }
    // The pin leaves physical Microsoft and Sony devices to GameController
    // unconditionally. Test the Rust fallback separately from the paired traces.
    #[cfg(rust)]
    fn physical(&mut self) {
        unsafe { g_supports = true }
        for (vid, pid, category) in [
            (0x045e, 0x028e, c"Synthetic Xbox"),
            (0x045e, 0x0b12, c"Synthetic Xbox"),
            (0x054c, 0x09cc, c"Synthetic DualShock"),
            (0x054c, 0x0ce6, c"Synthetic DualSense"),
            (0x054c, 0x0df2, c"Synthetic DualSense"),
        ] {
            for transport in [c"USB", c"Bluetooth", c"BluetoothLowEnergy"] {
                use PhysicalCase::*;
                for case in [
                    Absent,
                    NoGamepad,
                    ListedAlias,
                    PromptAlias,
                    ListedName,
                    Unrelated,
                    Deferred,
                    Denied,
                    Keyboard,
                    Mouse,
                    Unplugged,
                    SteamOwned,
                    Synthetic,
                    OutputOnly,
                    VirtualTransport,
                    VirtualPad,
                ] {
                    println!("physical {vid:x}:{pid:x} {transport:?} {case:?}");
                    self.check_physical((vid, pid), transport, category, case);
                }
            }
        }
        // Joy-Cons can share one profile. Steam can supply a virtual controller
        // for the physical DualShock named by SDL_GAMECONTROLLER_IGNORE_DEVICES.
        for (vid, pid) in [(0x057e, 0x2006), (0x057e, 0x2007), (0x054c, 0x05c4)] {
            let device = self.device(vid, pid, 21);
            device.elements(&[unsafe { elem(0, 1, 9, 2) }]);
            device.connect();
            advance(2100);
            assert!(!device.opened() && active_count() == 0);
            device.remove();
        }
    }
    #[cfg(rust)]
    fn check_physical(
        &mut self,
        (vid, pid): (i32, i32),
        transport: &CStr,
        category: &CStr,
        case: PhysicalCase,
    ) {
        use PhysicalCase::*;
        let device = self.device(vid, pid, 20);
        let profile = new(c"TestGC");
        let c = profile.0;
        let button = unsafe { elem(0, 1, 9, 2) };
        unsafe {
            send!(device.id(), c"setTransport:", Id => string(transport); ());
            send!(c, c"setVendorName:", Id => string(c"Different name"); ());
            send!(c, c"setProductCategory:", Id => string(category); ());
            send!(c, c"setExtendedGamepad:", Id => kCFBooleanTrue; ());
            device.elements(&[button]);
            match case {
                NoGamepad => send!(c, c"setExtendedGamepad:", Id => NIL; ()),
                ListedName => {
                    send!(c, c"setVendorName:", Id => send!(device.id(), c"name"; Id); ());
                    send!(c, c"setProductCategory:", Id => NIL; ());
                }
                Unrelated => send!(c, c"setProductCategory:", Id => string(c"Other"); ()),
                Deferred => AVAILABLE.set(false),
                Denied => send!(device.id(), c"setRefuse:", i32 => NOT_PERMITTED; ()),
                Keyboard | Mouse => {
                    let extra = elem(0, 1, 9, 1);
                    let parent = elem(0, 0, 1, if case == Keyboard { 6 } else { 2 });
                    send!(extra, c"setParent:", Id => parent; ());
                    device.elements(&[button, extra]);
                }
                SteamOwned => HELD.set(true),
                Synthetic => send!(device.id(), c"setSynthetic:", bool => true; ()),
                OutputOnly => device.elements(&[elem(1, 1, 9, 1)]),
                VirtualTransport => {
                    send!(device.id(), c"setTransport:", Id => string(c"Virtual"); ())
                }
                VirtualPad => {
                    send!(device.id(), c"setVirtualDevice:", Id => kCFBooleanTrue; ())
                }
                _ => {}
            }
            if matches!(
                case,
                NoGamepad | ListedAlias | ListedName | Unrelated | VirtualPad
            ) {
                send!(g_gc, c"addObject:", Id => c; ());
            }
        }
        device.connect();
        let alias = self.device(vid, pid, 20);
        alias.connect();
        alias.remove();
        advance(1999);
        assert!(!device.opened() && active_count() == 0);
        if case == Unplugged {
            device.remove();
            advance(1);
            assert_eq!(active_count(), 0);
            return;
        }
        unsafe {
            if case == PromptAlias {
                send!(g_gc, c"addObject:", Id => c; ());
                hidpad_gc_connected(c);
            }
            advance(1);
            if case == Deferred {
                assert!(!device.opened() && active_count() == 0);
                AVAILABLE.set(true);
                hidpad_retry();
                advance(2000);
            }
            let fallback = matches!(case, Absent | NoGamepad | Unrelated | Deferred | VirtualPad);
            if fallback {
                assert!(device.opened() && active_count() == 1);
                let p = ACTIVE.with_borrow(|pads| pads[0]);
                for value in [1, 0] {
                    device.value(button, value);
                    let mut mask = 0;
                    hidpad_state(p, &mut mask, [0; 4].as_mut_ptr());
                    assert_eq!(mask, value as u64);
                }
                if case == NoGamepad {
                    hidpad_gc_connected(c);
                    assert_eq!(active_count(), 1);
                    send!(c, c"setExtendedGamepad:", Id => kCFBooleanTrue; ());
                } else if !matches!(case, Unrelated | VirtualPad) {
                    send!(g_gc, c"addObject:", Id => c; ());
                }
                hidpad_gc_connected(c);
                assert_eq!(
                    active_count(),
                    usize::from(matches!(case, Unrelated | VirtualPad))
                );
            } else {
                assert!(!device.opened() && active_count() == 0);
            }
            let attempts = opens;
            assert_eq!(attempts, i32::from(fallback || case == Denied));
            opens = 0;
            device.remove();
            HELD.set(false);
            hidpad_gc_disconnected(c);
            send!(g_gc, c"removeAllObjects"; ());
            assert_eq!((active_count(), ntimers, nouts, nfeats), (0, 0, 0, 0));
        }
    }
    fn session(&mut self, i: usize) {
        println!("session {i}");
        PLAYER.set((i % 8) as i32);
        let bad = self.device(0xff, 0xff, 32);
        let status = if i % 2 == 1 { NOT_PERMITTED } else { ERROR };
        unsafe {
            send!(bad.id(), c"setSynthetic:", bool => i.is_multiple_of(3); ());
            send!(bad.id(), c"setRefuse:", i32 => status; ());
        }
        bad.connect();
        bad.remove();
        self.generic(i);
        self.nintendo(i);
        self.steam(i);
        self.dualshock(i);
        self.profiles(i);
        assert_eq!(active_count(), 0);
        assert_eq!(unsafe { ntimers }, 0);
        dump();
    }
    fn run(&mut self) {
        unsafe {
            g_supports = false;
            hidpad_start();
        }
        if std::env::var_os("DM_HID_PADS").is_some() {
            assert!(ADD.get().is_none() && REMOVE.get().is_none());
            return;
        }
        assert!(ADD.get().is_some() && REMOVE.get().is_some());
        #[cfg(rust)]
        if std::env::var_os("FEO_HID_PHYSICAL").is_some() {
            self.physical();
            return;
        }
        if std::env::var_os("DM_STEAM_PAD").is_some() {
            self.device(STEAM_VID, STEAM_WIRED, 1).connect();
            self.device(0x54c, 0x268, 2).connect();
            assert_eq!((unsafe { opens }, active_count()), (0, 0));
            return;
        }
        unsafe { g_supports = true }
        let removed = self.device(0x2dc8, 0x301b, 3);
        removed.connect();
        removed.remove();
        advance(2200);
        assert_eq!((unsafe { opens }, active_count()), (0, 0));
        unsafe { g_supports = false }
        for i in 0..256 {
            pool(|| self.session(i));
        }
    }
}

fn pool(f: impl FnOnce()) {
    let token = unsafe { objc_autoreleasePoolPush() };
    f();
    unsafe { objc_autoreleasePoolPop(token) }
}

fn main() {
    pool(|| {
        let controllers = new(c"NSMutableArray");
        unsafe { g_gc = controllers.0 }
        Trials(0x76543210).run();
        unsafe { g_gc = NIL }
    });
}
