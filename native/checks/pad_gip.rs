// SPDX-License-Identifier: MIT
//! Exercise the wired Xbox transports with the pinned test's IOUSBHost doubles.
//! All objects and timers are confined to this thread. Each trial drains the
//! synthetic clock before releasing its borrowed objects and autorelease pool.
#[cfg(not(reference))]
#[path = "../input.rs"]
mod input;
#[path = "../metal_library.rs"]
mod metal_library;
#[cfg(not(reference))]
#[path = "../pad_gip.rs"]
mod pad_gip;
#[cfg(not(reference))]
#[path = "../switch2_proto.rs"]
pub mod switch2_proto;

use metal_library::{Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string};
use std::{
    cell::Cell,
    ffi::{CStr, c_char},
    ptr::null_mut,
};

const ERROR: i32 = 0xe00002bcu32 as i32;
const ABORTED: i32 = 0xe00002ebu32 as i32;
const TERMINATED: u32 = 0xe0000010;
const OPEN_DELAY: u64 = 1_500_000_000;
const ANNOUNCE: [u8; 4] = [2, 0, 0, 0];

// The original header keeps the decoded state inline in gip_pad. Only its
// prefix through name is needed by the three slot callbacks.
#[cfg(reference)]
mod pad_gip {
    use super::*;

    #[repr(C)]
    struct Gip {
        seq: u8,
        buttons: u64,
        sticks: [i32; 4],
        guide: i32,
        heard: i32,
    }
    #[repr(C)]
    struct Xusb {
        buttons: u64,
        sticks: [i32; 4],
        heard: i32,
    }
    #[repr(C)]
    struct Pad {
        state: Gip,
        xstate: Xusb,
        xusb: i32,
        name: [c_char; 64],
    }

    unsafe extern "C" {
        pub(super) fn gippad_start();
        static mut g_gip_iter: u32;
        static mut g_ff_iter: u32;
        fn test_obj_release(handle: u32) -> i32;
    }

    pub(super) fn release_watches() {
        unsafe {
            for iter in [&raw mut g_gip_iter, &raw mut g_ff_iter] {
                let handle = iter.replace(0);
                if handle != 0 {
                    assert_eq!(test_obj_release(handle), 0);
                }
            }
        }
    }

    pub(super) unsafe fn gippad_name(pad: Id) -> *const c_char {
        unsafe { (&raw const (*pad.cast::<Pad>()).name).cast() }
    }

    pub(super) unsafe fn gippad_state(
        pad: Id,
        buttons: *mut u64,
        sticks: *mut i32,
        guide: *mut i32,
    ) {
        let state = unsafe { &(*pad.cast::<Pad>()).state };
        unsafe {
            buttons.write(state.buttons);
            sticks.cast::<[i32; 4]>().write(state.sticks);
            guide.write(state.guide);
        }
    }
}

unsafe extern "C" {
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    fn objc_retain(obj: Id) -> Id;
    fn objc_storeStrong(slot: *mut Id, value: Id);
    static _dispatch_main_q: u8;
    static _NSConcreteStackBlock: [Id; 32];
    static mut g_registry: Id;
    static mut g_watches: Id;
    static mut g_logs: Id;
    static mut g_handles: Id;
    static mut timer_now: u64;
    static mut ntimers: i32;
    fn test_dispatch_after(when: u64, queue: Id, block: *const JobBlock);
    fn advance_timers(delta: u64);
    fn make_config(
        value: u8,
        class: u8,
        sub: u8,
        proto: u8,
        input: u8,
        output: u8,
        off: *mut usize,
    ) -> Id;
    fn make_usb_node(
        name: *const c_char,
        vid: i32,
        pid: i32,
        dc: i32,
        ds: i32,
        dp: i32,
        cfg: Id,
        off: usize,
        class: i32,
        sub: i32,
        proto: i32,
        add_interface: bool,
    ) -> Id;
    fn fire_hotplug(node: Id, class: i32, sub: i32, proto: i32);
}

#[unsafe(no_mangle)]
static mut fault: i32 = 0;

#[unsafe(no_mangle)]
extern "C" fn timer_now_for_abort() -> u64 {
    unsafe { timer_now + if fault == 11 { 2_000_000_000 } else { 0 } }
}

#[unsafe(no_mangle)]
extern "C" fn test_id_matching(entry: u64) -> Id {
    unsafe {
        let number = send!(objc_getClass(c"NSNumber".as_ptr()),
            c"numberWithUnsignedLongLong:", u64 => entry; Id);
        let dict = send!(objc_getClass(c"NSDictionary".as_ptr()), c"dictionaryWithObject:forKey:",
            Id => number, Id => string(c"IORegistryEntryID"); Id);
        objc_retain(dict)
    }
}

// Both the clock and onConfigure copy stack blocks. Their captures are
// plain function/data pointers or objects kept alive for the whole trial.
#[repr(C)]
struct Block<F, T> {
    isa: Id,
    flags: i32,
    reserved: i32,
    invoke: F,
    descriptor: *const [usize; 2],
    capture: T,
}
impl<F, T: Copy> Block<F, T> {
    const DESCRIPTOR: [usize; 2] = [0, size_of::<Self>()];
    fn new(invoke: F, capture: T) -> Self {
        Self {
            isa: (&raw const _NSConcreteStackBlock).cast_mut().cast(),
            flags: 0,
            reserved: 0,
            invoke,
            descriptor: &Self::DESCRIPTOR,
            capture,
        }
    }
}

type Job = unsafe extern "C" fn(Id);
#[repr(C)]
#[derive(Clone, Copy)]
struct Work {
    run: Job,
    data: Id,
}
type JobBlock = Block<Job, Work>;

unsafe extern "C" fn run_job(block: Id) {
    let work = unsafe { (*block.cast::<JobBlock>()).capture };
    unsafe { (work.run)(work.data) }
}

#[unsafe(no_mangle)]
extern "C" fn test_dispatch_after_f(when: u64, queue: Id, data: Id, run: Job) {
    let block = JobBlock::new(run_job, Work { run, data });
    unsafe { test_dispatch_after(when, queue, &block) }
}

#[unsafe(no_mangle)]
extern "C" fn test_dispatch_async_f(queue: Id, data: Id, run: Job) {
    test_dispatch_after_f(unsafe { timer_now }, queue, data, run)
}

fn advance(ns: u64) {
    unsafe { advance_timers(ns) }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Configure {
    child: Id,
    delay: u64,
}
type ConfigureBlock = Block<unsafe extern "C" fn(Id, Id), Configure>;

unsafe extern "C" fn publish(data: Id) {
    let (node, child) = unsafe { *Box::from_raw(data.cast::<(Id, Id)>()) };
    add(children(node), child);
}
unsafe extern "C" fn configured(block: Id, node: Id) {
    let Configure { child, delay } = unsafe { (*block.cast::<ConfigureBlock>()).capture };
    if delay == 0 {
        add(children(node), child);
    } else {
        let data = Box::into_raw(Box::new((node, child))).cast();
        let queue = (&raw const _dispatch_main_q).cast_mut().cast();
        test_dispatch_after_f(unsafe { timer_now } + delay, queue, data, publish);
    }
}

fn interest(device: Id, message: u32) {
    type Interest = Block<unsafe extern "C" fn(Id, Id, u32, Id), ()>;
    unsafe {
        let block = send!(device, c"interestHandler"; Id);
        assert!(!block.is_null());
        ((*block.cast::<Interest>()).invoke)(block, device, message, null_mut());
    }
}

fn children(node: Id) -> Id {
    unsafe { send!(node, c"children"; Id) }
}
fn first(array: Id) -> Id {
    unsafe { send!(array, c"firstObject"; Id) }
}
fn count(array: Id) -> usize {
    unsafe { send!(array, c"count"; usize) }
}
fn items(array: Id) -> impl Iterator<Item = Id> {
    (0..count(array)).map(move |i| unsafe { send!(array, c"objectAtIndex:", usize => i; Id) })
}
fn add(array: Id, obj: Id) {
    unsafe { send!(array, c"addObject:", Id => obj; ()) }
}
fn clear(array: Id) {
    unsafe { send!(array, c"removeAllObjects"; ()) }
}
fn host(node: Id) -> Owned {
    let obj = unsafe { send!(node, c"hostDevice"; Id) };
    assert!(!obj.is_null());
    unsafe { Owned(objc_retain(obj)) }
}

#[derive(Clone, Copy, Default)]
struct Slots {
    current: Id,
    second: Id,
    attached: u32,
    detached: u32,
    reads: u32,
}
impl Slots {
    fn contains(self, pad: Id) -> bool {
        !pad.is_null() && (self.current == pad || self.second == pad)
    }
    fn both(self) -> bool {
        !self.current.is_null() && !self.second.is_null() && self.current != self.second
    }
}

thread_local! {
    static SLOTS: Cell<Slots> = Cell::default();
    static RNG: Cell<u32> = const { Cell::new(17493) };
}

fn byte() -> u8 {
    let n = RNG.get().wrapping_mul(1664525).wrapping_add(1013904223);
    RNG.set(n);
    (n >> 24) as u8
}

fn name(pad: Id) -> String {
    unsafe { CStr::from_ptr(pad_gip::gippad_name(pad)) }
        .to_str()
        .unwrap()
        .into()
}

#[unsafe(no_mangle)]
extern "C" fn gippad_attach(pad: Id) {
    let mut slots = SLOTS.get();
    assert!(!pad.is_null() && !slots.contains(pad));
    if slots.current.is_null() {
        slots.current = pad;
    } else {
        assert!(slots.second.is_null());
        slots.second = pad;
    }
    slots.attached += 1;
    SLOTS.set(slots);
    println!("attach {} {}", name(pad), unsafe { timer_now });
}

#[unsafe(no_mangle)]
extern "C" fn gippad_detach(pad: Id) {
    let mut slots = SLOTS.get();
    assert!(slots.contains(pad));
    println!("detach {} {}", name(pad), unsafe { timer_now });
    if slots.current == pad {
        slots.current = null_mut();
    } else {
        slots.second = null_mut();
    }
    slots.detached += 1;
    SLOTS.set(slots);
}

#[unsafe(no_mangle)]
extern "C" fn gippad_read(pad: Id) {
    let mut slots = SLOTS.get();
    assert!(slots.contains(pad));
    let (mut buttons, mut sticks, mut guide) = (u64::MAX, [0; 4], -1);
    unsafe { pad_gip::gippad_state(pad, &mut buttons, sticks.as_mut_ptr(), &mut guide) };
    slots.reads += 1;
    SLOTS.set(slots);
    let [lx, ly, rx, ry] = sticks;
    println!("read {} {buttons:x} {guide} {lx} {ly} {rx} {ry}", name(pad));
}

#[derive(Clone, Copy)]
struct Pipe(Id);
impl Pipe {
    fn input(self) -> bool {
        unsafe { send!(self.0, c"isIn"; bool) }
    }
    fn pending(self) -> usize {
        let handlers = count(unsafe { send!(self.0, c"pendingHandlers"; Id) });
        assert_eq!(
            handlers,
            count(unsafe { send!(self.0, c"pendingBufs"; Id) })
        );
        handlers
    }
    fn packet(self) -> Id {
        first(unsafe { send!(self.0, c"pendingBufs"; Id) })
    }
    fn capacity(self) -> usize {
        unsafe { send!(self.packet(), c"length"; usize) }
    }
    fn complete(self, status: i32, bytes: &[u8]) {
        assert!(self.pending() > 0 && bytes.len() <= self.capacity());
        let ptr = if bytes.is_empty() {
            std::ptr::null()
        } else {
            bytes.as_ptr()
        };
        unsafe {
            send!(self.0, c"completeNext:bytes:length:",
                i32 => status, *const u8 => ptr, usize => bytes.len(); ())
        }
    }
    fn drain(self, status: i32) {
        while self.pending() > 0 {
            let data = unsafe { send!(self.packet(), c"bytes"; *const u8) };
            assert!(!data.is_null());
            let bytes = unsafe { std::slice::from_raw_parts(data, self.capacity()) };
            print!("write");
            for b in bytes {
                print!(" {b:02x}");
            }
            println!();
            self.complete(status, &[]);
        }
    }
}

// The first eight reports exercise threshold, dead-zone and axis endpoints.
// Follow with seeded noise, short/malformed reports, Guide and re-announcement.
fn report(round: usize, frame: usize, xusb: bool) -> ([u8; 64], usize) {
    let mut b = if frame >= 8 {
        std::array::from_fn(|_| byte())
    } else {
        [0; 64]
    };
    let (mut n, length, axis, face, dpad) = if xusb {
        b[0..2].copy_from_slice(&[0, 20]);
        if frame < 8 {
            b[4..6].copy_from_slice(if frame < 4 { &[63, 64] } else { &[64, 63] });
        }
        (20, 1, 6, 3, 2)
    } else {
        b[0] = 0x20;
        b[3] = 14;
        if frame < 8 {
            b[6..8].copy_from_slice(if frame < 4 { &[255, 0] } else { &[0, 1] });
        }
        (18, 3, 10, 4, 5)
    };
    match frame {
        2 => b[axis] = 10,
        6 => {
            b[axis + 1] = 0x80;
            b[axis + 3] = 0x7f;
        }
        7 => {
            b[face] = 0xf0;
            b[dpad] = 0xff;
        }
        30..=37 => n = (round + frame) % 21,
        38 => b[length] = 255,
        39 => b[length] = 13,
        40 => {
            b[0] = 1;
            n = 3;
        }
        41..=45 => {
            b[0] = 7;
            b[1] = if frame == 43 { 0x10 } else { 0x30 };
            b[4] = if frame < 44 { 2 } else { 0 };
            n = if frame == 41 { 4 } else { 5 };
        }
        46 => {
            b[0] = 2;
            n = 4;
        }
        47 => {
            n = 44;
            if !xusb {
                b[3] = 40;
            }
        }
        _ => {}
    }
    (b, n)
}

fn drive(device: Id, interface: Id, round: usize, xusb: bool) {
    let (mut input, mut output) = (Pipe(null_mut()), Pipe(null_mut()));
    for pipe in items(unsafe { send!(interface, c"pipes"; Id) }).map(Pipe) {
        if pipe.input() {
            input = pipe;
        } else {
            output = pipe;
        }
    }
    assert!(!device.is_null() && !input.0.is_null());
    assert_eq!(input.pending(), 1);
    println!("capacity {}", input.capacity());
    output.drain(if round.is_multiple_of(7) { ERROR } else { 0 });
    for frame in 0..48 {
        let (packet, len) = report(round, frame, xusb);
        assert_eq!(input.pending(), 1);
        input.complete(0, &packet[..len]);
        output.drain(if frame == 42 { ABORTED } else { 0 });
    }
    if !xusb && round % 64 == 50 {
        for _ in 0..260 {
            input.complete(0, &ANNOUNCE);
            output.drain(0);
        }
    }
    // Leave writes queued across the termination and read-error races.
    input.complete(0, &ANNOUNCE);
    interest(device, 0);
    interest(device, TERMINATED);
    match round % 4 {
        0 => input.complete(ABORTED, &[]),
        1 => interest(device, TERMINATED),
        2 => {
            unsafe { send!(input.0, c"setFailNext:", bool => true; ()) }
            input.complete(0, &[]);
        }
        _ => {}
    }
    advance(0);
    assert!(SLOTS.get().current.is_null());
    assert!(unsafe { send!(device, c"destroyed"; bool) });
    assert!(unsafe { send!(interface, c"destroyed"; bool) });
    assert_eq!(input.pending(), 0);
    assert_eq!(output.pending(), 0);
}

fn setting(key: &str, on: bool) {
    // This single-threaded fixture never starts a dispatch queue.
    unsafe { std::env::set_var(key, if on { "1" } else { "0" }) };
}

fn finish() {
    let slots = SLOTS.get();
    assert!(slots.current.is_null() && slots.second.is_null());
    assert_eq!(slots.detached, slots.attached);
    unsafe {
        let pending = ntimers;
        assert_eq!(pending, 0);
        assert_eq!(count(g_handles), count(g_watches));
        #[cfg(reference)]
        pad_gip::release_watches();
        for log in items(g_logs) {
            let ptr = send!(log, c"UTF8String"; *const c_char);
            println!("{}", CStr::from_ptr(ptr).to_str().unwrap());
        }
        clear(g_logs);
        clear(g_watches);
        clear(g_registry);
    }
}

const GIP: (u8, u8) = (0x47, 0xd0);
const XUSB: (u8, u8) = (0x5d, 1);
const VENDOR: (u8, u8) = (0xff, 0xff);

struct Device {
    name: &'static CStr,
    id: (i32, i32),
    class: (u8, u8),
    interface: (u8, u8),
    config: u8,
    endpoints: (u8, u8),
}
impl Device {
    fn build(self, variant: Option<usize>) -> Id {
        let mut off = 0;
        let (sub, pro) = self.interface;
        let (input, output) = self.endpoints;
        let scenario = variant.unwrap_or_default() % 64;
        unsafe {
            let proto = if scenario == 11 { 0x81 } else { pro };
            let cfg = make_config(self.config, 255, sub, proto, input, output, &mut off);
            let cfg = Owned(send!(cfg, c"mutableCopy"; Id));
            if let Some(round) = variant {
                let len = send!(cfg.0, c"length"; usize);
                let bytes = send!(cfg.0, c"mutableBytes"; *mut u8);
                assert!(!bytes.is_null());
                let data = std::slice::from_raw_parts_mut(bytes, len);
                // Configuration and interface headers take nine bytes each.
                // Vary the IN endpoint kind and wMaxPacketSize, and test an
                // unsupported alternate protocol in an unconfigured device.
                if input != 0 {
                    if scenario == 14 {
                        data[21] = 2;
                    }
                    data[22] = round as u8;
                    data[23] = (round % 4) as u8;
                }
                if scenario == 21 {
                    data[16] = 0x81;
                }
            }
            let proto = if scenario == 15 { 0x81 } else { pro };
            make_usb_node(
                self.name.as_ptr(),
                self.id.0,
                self.id.1,
                255,
                self.class.0.into(),
                self.class.1.into(),
                cfg.0,
                off,
                255,
                sub.into(),
                proto.into(),
                true,
            )
        }
    }
}

fn hotplug(node: Id, (sub, proto): (u8, u8)) {
    unsafe { fire_hotplug(node, 255, sub.into(), proto.into()) }
}

fn trial(round: usize) {
    let scenario = round % 64;
    // The first ten cases inject failure at each transport or registry step.
    // Cases 11..28 cover descriptors, ownership, retries and feature flags.
    unsafe { fault = if scenario <= 10 { scenario as i32 } else { 0 } };
    let index = round + round / 64;
    let xusb = index % 2 == 1 && scenario != 50;
    let class = if xusb || (round / 3) % 2 == 1 {
        VENDOR
    } else {
        GIP
    };
    const IDS: [(i32, i32); 8] = [
        (0x045e, 0x02ea),
        (0x045e, 0x0b00),
        (0x0e6f, 0x02a8),
        (0x24c6, 0x541a),
        (0x24c6, 0x542a),
        (0x24c6, 0x543a),
        (0x24c6, 0x543b),
        (0x9876, 0x0123),
    ];
    let node = Device {
        name: if round.is_multiple_of(9) {
            c"Synthetic controller with a deliberately long product name for checking truncation"
        } else {
            c"Synthetic wired pad"
        },
        id: IDS[index % IDS.len()],
        class,
        interface: if xusb { XUSB } else { GIP },
        config: 1 + (round % 7) as u8,
        endpoints: (
            if scenario == 12 { 0 } else { 0x81 },
            u8::from(scenario != 13 && (!xusb || round.is_multiple_of(3))),
        ),
    }
    .build(Some(round));
    // Some configurations remove the interface until the node is configured.
    let child = Owned(unsafe { objc_retain(first(children(node))) });
    unsafe {
        if round.is_multiple_of(5) {
            let props = send!(node, c"props"; Id);
            send!(props, c"removeObjectForKey:", Id => string(c"USB Product Name"); ());
        }
        if (16..=18).contains(&scenario) {
            let driver = Owned(send!(objc_getClass(c"TestUSBNode".as_ptr()), c"new"; Id));
            let service = if scenario == 18 {
                c"IOUserClient"
            } else {
                c"XboxUSBDevice"
            };
            send!(driver.0, c"setServiceClass:", Id => string(service); ());
            add(
                children(if scenario == 16 { node } else { child.0 }),
                driver.0,
            );
        }
        if matches!(scenario, 4 | 19..=23) {
            clear(children(node));
            if scenario == 20 {
                send!(node, c"setConfigDesc:", Id => null_mut(); ());
            }
            if scenario >= 22 {
                let delay = if scenario == 22 { 0 } else { 50_000_000 };
                let block = ConfigureBlock::new(
                    configured,
                    Configure {
                        child: child.0,
                        delay,
                    },
                );
                send!(node, c"setOnConfigure:", *const ConfigureBlock => &block; ());
            }
        }
    }
    setting("DM_GIP_PADS", !matches!(scenario, 24 | 26));
    setting("DM_XUSB", !matches!(scenario, 25 | 26));
    setting("DM_XUSB_LOG", round.is_multiple_of(3));
    setting("DM_GIP_LOG", !round.is_multiple_of(3));
    let previous = SLOTS.get().attached;
    if round % 3 != 1 {
        add(unsafe { g_registry }, node);
    }
    unsafe {
        pad_gip::gippad_start();
    }
    if round % 3 == 1 || scenario == 28 {
        hotplug(node, class);
    }
    if scenario == 27 {
        clear(unsafe { g_registry });
    }
    advance(OPEN_DELAY - 1);
    assert!(SLOTS.get().current.is_null());
    assert_eq!(SLOTS.get().attached, previous);
    advance(1_000_000_001);
    let slots = SLOTS.get();
    let opens = unsafe { send!(node, c"openCount"; i32) };
    let configs = unsafe { send!(node, c"configureCount"; i32) };
    println!(
        "round {round} {} {opens} {configs} {}",
        count(unsafe { g_watches }),
        slots.attached
    );
    if scenario > 28 {
        assert!(!slots.current.is_null());
        assert_eq!(slots.attached, previous + 1);
    }
    if scenario == 19 {
        assert_eq!((configs, opens), (1, 10));
    }
    if !slots.current.is_null() {
        drive(host(node).0, host(child.0).0, round, xusb);
    }
    finish();
}

fn deliver(node: Id, data: &[u8]) {
    let interface = host(first(children(node)));
    let input = Pipe(first(unsafe { send!(interface.0, c"pipes"; Id) }));
    assert!(input.input());
    assert_eq!(input.pending(), 1);
    input.complete(0, data);
}

fn unplug(node: Id) {
    let device = host(node);
    interest(device.0, TERMINATED);
    advance(0);
    assert!(unsafe { send!(device.0, c"destroyed"; bool) });
}

fn paired(round: i32) {
    setting("DM_GIP_PADS", true);
    setting("DM_XUSB", true);
    unsafe { fault = 11 };
    let one = Device {
        name: c"One",
        id: (0x0e6f, round),
        class: GIP,
        interface: GIP,
        config: 3,
        endpoints: (0x81, 1),
    }
    .build(None);
    let two = Device {
        name: c"360",
        id: (0xabcd, round),
        class: VENDOR,
        interface: XUSB,
        config: 1,
        endpoints: (0x82, 0),
    }
    .build(None);
    unsafe {
        add(g_registry, one);
        add(g_registry, two);
        pad_gip::gippad_start();
    }
    advance(OPEN_DELAY);
    assert!(SLOTS.get().both());
    let mut g = [0; 18];
    g[..6].copy_from_slice(&[0x20, 0, 0, 14, byte(), byte()]);
    let mut x = [0; 20];
    x[..4].copy_from_slice(&[0, 20, byte(), byte()]);
    deliver(one, &g);
    deliver(two, &x);
    let (reconnect, class) = if round % 2 == 1 {
        (one, GIP)
    } else {
        (two, VENDOR)
    };
    unplug(reconnect);
    let slots = SLOTS.get();
    assert_ne!(slots.current.is_null(), slots.second.is_null());
    unsafe {
        send!(g_registry, c"removeObject:", Id => reconnect; ());
    }
    hotplug(reconnect, class);
    advance(OPEN_DELAY);
    assert!(SLOTS.get().both());
    // Canceled transfers arrive after the replacement connection has queued
    // its first read for the very same registry ID.
    advance(500_000_000);
    assert!(SLOTS.get().both());
    g[4] ^= 0x80;
    x[2] ^= 0x80;
    deliver(two, &x);
    deliver(one, &g);
    unsafe { fault = 0 };
    unplug(two);
    unplug(one);
    finish();
}

fn main() {
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let arrays = [&raw mut g_registry, &raw mut g_watches, &raw mut g_logs];
        for slot in arrays {
            objc_storeStrong(
                slot,
                send!(objc_getClass(c"NSMutableArray".as_ptr()), c"array"; Id),
            );
        }
        for round in 0..640 {
            let scope = objc_autoreleasePoolPush();
            trial(round);
            objc_autoreleasePoolPop(scope);
        }
        assert!(SLOTS.get().attached > 350 && SLOTS.get().reads > 8000);
        for round in 0..128 {
            let scope = objc_autoreleasePoolPush();
            paired(round);
            objc_autoreleasePoolPop(scope);
        }
        let slots = SLOTS.get();
        println!(
            "total {} {} {}",
            slots.attached, slots.detached, slots.reads
        );
        for slot in arrays {
            objc_storeStrong(slot, null_mut());
        }
        objc_autoreleasePoolPop(pool);
    }
}
