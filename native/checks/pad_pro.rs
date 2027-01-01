// SPDX-License-Identifier: MIT
//! Synthetic passive HID sessions, run unchanged against the pinned headers
//! and the Rust transport. Callbacks may synchronously re-enter the harness.
//! No HID manager, device, or dispatch timer is opened.

#[cfg(not(reference))]
#[path = "../input.rs"]
mod input;
#[cfg(not(reference))]
#[path = "../mapping.rs"]
mod mapping;
#[path = "../metal_library.rs"]
mod metal_library;
#[cfg(not(reference))]
#[path = "../pad_pro.rs"]
mod pad_pro;
#[cfg(not(reference))]
#[path = "../pad_pro_proto.rs"]
pub mod pad_pro_proto;
#[cfg(not(reference))]
#[path = "../switch2_proto.rs"]
pub mod switch2_proto;

use metal_library::{Id, objc_getClass, objc_msgSend, sel_registerName, send, string};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ffi::{c_char, c_void},
    ptr::{null, null_mut},
};

// Use one write per event. The pinned logger and the callbacks share
// stderr, so buffering across callbacks would change the replay order.
fn write_trace(event: std::fmt::Arguments<'_>) {
    use std::io::Write;
    TRACE.with_borrow_mut(|line| {
        line.clear();
        writeln!(line, "{event}").unwrap();
        std::io::stderr().write_all(line).unwrap();
    })
}

macro_rules! trace {
    ($($args:tt)*) => {
        write_trace(format_args!($($args)*))
    };
}

type Ref = *const c_void;
type Found = unsafe extern "C" fn(Id, i32, Id, Id);
type Report = unsafe extern "C" fn(Id, i32, Id, u32, u32, *mut u8, isize);
type Callback = unsafe extern "C" fn(Id);

#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    fn objc_release(object: Id);
    fn objc_initWeak(slot: *mut Id, object: Id) -> Id;
    fn objc_destroyWeak(slot: *mut Id);
    fn objc_loadWeakRetained(slot: *mut Id) -> Id;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRunLoopGetMain() -> Id;
    static kCFRunLoopCommonModes: Ref;
}

unsafe extern "C" {
    fn dm_motion_pro_start(
        changed: extern "C" fn(),
        gc: extern "C" fn(i32, *mut i32) -> i32,
        notify: extern "C" fn(i32),
    );
    fn dm_motion_pro_active(active: i32);
    fn dm_motion_pro_players(counts: *const i32, slots: *const i32);
    fn pro_model_of_controller(category: *const c_char, vendor: *const c_char) -> i32;
    fn dm_pro_sticks(player: i32, live: *const i32, out: *mut i32) -> i32;
    #[cfg(reference)]
    static g_pro_sticks: i32;
    #[cfg(not(reference))]
    fn pro_sticks_enabled() -> i32;
}

struct Pool(Id);
impl Pool {
    fn new() -> Self {
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        unsafe { objc_autoreleasePoolPop(self.0) }
    }
}

#[derive(Clone, Copy, Default)]
struct Players {
    counts: [i32; 3],
    slots: [i32; 3],
    axes: [i32; 4],
    present: bool,
}

#[derive(Clone, Copy)]
struct Registration {
    callback: Report,
    buffer: *mut u8,
    context: Id,
}

thread_local! {
    static TRACE: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static PLAYERS: Cell<Players> = Cell::default();
    static CONNECT: Cell<Option<Found>> = const { Cell::new(None) };
    static REMOVE: Cell<Option<Found>> = const { Cell::new(None) };
    static REGISTRY: RefCell<HashMap<Id, Registration>> = RefCell::default();
    static FAILURE: Cell<i32> = const { Cell::new(0) };
    static SCHEDULED: Cell<bool> = const { Cell::new(false) };
    static NOW: Cell<u64> = const { Cell::new(2_000_000_000) };
    static TIMER: Cell<Option<(u64, Callback, Id)>> = const { Cell::new(None) };
}

#[unsafe(no_mangle)]
extern "C" fn now_ns() -> u64 {
    NOW.get()
}

#[unsafe(no_mangle)]
extern "C" fn dispatch_time(base: u64, delay: i64) -> u64 {
    assert_eq!(base, 0);
    delay.try_into().unwrap()
}

fn schedule(delay: u64, queue: Id, callback: Callback, ctx: Id) {
    assert!(!queue.is_null());
    assert!((1..=300_000_000).contains(&delay));
    trace!("timer {delay}");
    assert!(
        TIMER
            .replace(Some((now_ns() + delay, callback, ctx)))
            .is_none()
    );
}

#[cfg(not(reference))]
#[unsafe(no_mangle)]
extern "C" fn dispatch_after_f(delay: u64, queue: Id, context: Id, callback: Callback) {
    schedule(delay, queue, callback, context)
}

#[cfg(reference)]
#[unsafe(no_mangle)]
extern "C" fn dispatch_after(delay: u64, queue: Id, block: Id) {
    // The pinned expiry block takes no arguments. Copy the block while the
    // caller owns it and keep that reference until the synthetic clock fires.
    #[repr(C)]
    struct Block {
        isa: Id,
        flags: i32,
        reserved: i32,
        invoke: Callback,
    }
    unsafe extern "C" {
        fn _Block_copy(block: Id) -> Id;
        fn _Block_release(block: Id);
    }
    unsafe extern "C" fn fire(block: Id) {
        unsafe {
            ((*block.cast::<Block>()).invoke)(block);
            _Block_release(block);
        }
    }
    schedule(delay, queue, fire, unsafe { _Block_copy(block) })
}

fn advance(delta: u64) {
    NOW.set(now_ns() + delta);
    if let Some((due, callback, ctx)) = TIMER.get()
        && due <= now_ns()
    {
        TIMER.set(None);
        unsafe { callback(ctx) }
    }
}

fn hex(bytes: impl IntoIterator<Item = u8>) -> String {
    const DIGITS: &[u8] = b"0123456789abcdef";
    let mut out = String::new();
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 15) as usize] as char);
    }
    out
}

#[unsafe(no_mangle)]
extern "C" fn dm_motion_clear_hid(player: i32) {
    trace!("clear {player}");
}

#[unsafe(no_mangle)]
extern "C" fn dm_motion_set_hid(player: i32, acc: *const f32, rot: *const f32, ns: u64) {
    let vector = |ptr: *const f32| {
        // Both callers supply exactly three components per sample.
        let values = unsafe { ptr.cast::<[f32; 3]>().read() };
        hex(values.into_iter().flat_map(f32::to_ne_bytes))
    };
    trace!("motion {player} {ns} {}\n{}", vector(acc), vector(rot));
}

#[unsafe(no_mangle)]
extern "C" fn IOHIDManagerCreate(allocator: Ref, options: u32) -> Id {
    assert!(allocator.is_null() && options == 0);
    trace!("create");
    if FAILURE.get() == 1 {
        return null_mut();
    }
    unsafe { send!(objc_getClass(c"NSObject".as_ptr()), c"new"; Id) }
}

#[unsafe(no_mangle)]
extern "C" fn IOHIDManagerSetDeviceMatchingMultiple(manager: Id, keys: Ref) {
    assert!(!manager.is_null());
    unsafe {
        let keys = keys.cast_mut();
        for index in 0..send!(keys, c"count"; usize) {
            let row = send!(keys, c"objectAtIndex:", usize => index; Id);
            let [vendor, product, page, usage] = [
                c"VendorID",
                c"ProductID",
                c"DeviceUsagePage",
                c"DeviceUsage",
            ]
            .map(|key| {
                let value = send!(row, c"objectForKey:", Id => string(key); Id);
                send!(value, c"unsignedIntValue"; u32)
            });
            trace!("match {vendor} {product} {page} {usage}");
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn IOHIDManagerRegisterDeviceMatchingCallback(manager: Id, cb: Option<Found>, ctx: Id) {
    assert!(!manager.is_null() && cb.is_some() && ctx.is_null());
    CONNECT.set(cb);
}

#[unsafe(no_mangle)]
extern "C" fn IOHIDManagerRegisterDeviceRemovalCallback(manager: Id, cb: Option<Found>, ctx: Id) {
    assert!(!manager.is_null() && cb.is_some() && ctx.is_null());
    REMOVE.set(cb);
}

fn set_schedule(manager: Id, run: Id, mode: Ref, on: bool) {
    assert!(!manager.is_null());
    unsafe {
        assert_eq!(run, CFRunLoopGetMain());
        assert_eq!(mode, kCFRunLoopCommonModes);
    }
    assert_ne!(SCHEDULED.replace(on), on);
}

#[unsafe(no_mangle)]
extern "C" fn IOHIDManagerScheduleWithRunLoop(manager: Id, run: Id, mode: Ref) {
    set_schedule(manager, run, mode, true)
}

#[unsafe(no_mangle)]
extern "C" fn IOHIDManagerUnscheduleFromRunLoop(manager: Id, run: Id, mode: Ref) {
    set_schedule(manager, run, mode, false)
}

#[unsafe(no_mangle)]
extern "C" fn IOHIDManagerOpen(manager: Id, options: u32) -> i32 {
    assert!(SCHEDULED.get() && !manager.is_null() && options == 0);
    assert!(CONNECT.get().is_some() && REMOVE.get().is_some());
    if FAILURE.get() == 2 { -7 } else { 0 }
}

// The identity of each simulated device is its retained property dictionary.
// A weak slot checks the last retain was released at teardown.
struct Device(Id);

impl Device {
    fn attach(vendor: i32, product: i32, page: i32, usage: i32, synthetic: bool) -> Self {
        unsafe {
            let id = send!(objc_getClass(c"NSMutableDictionary".as_ptr()), c"new"; Id);
            let numbers = objc_getClass(c"NSNumber".as_ptr());
            for (name, value) in [
                (c"VendorID", vendor),
                (c"ProductID", product),
                (c"PrimaryUsagePage", page),
                (c"PrimaryUsage", usage),
            ] {
                let number = send!(numbers, c"numberWithInt:", i32 => value; Id);
                send!(id, c"setObject:forKey:", Id => number, Id => string(name); ());
            }
            let flag = send!(numbers, c"numberWithBool:", bool => synthetic; Id);
            send!(id, c"setObject:forKey:", Id => flag, Id => string(c"GCSyntheticDevice"); ());
            let device = Self(id);
            let connect = CONNECT.get().unwrap();
            connect(null_mut(), -1, null_mut(), id);
            assert!(device.registration().is_none());
            connect(null_mut(), 0, null_mut(), id);
            connect(null_mut(), 0, null_mut(), id);
            device
        }
    }

    fn registration(&self) -> Option<Registration> {
        REGISTRY.with_borrow(|map| map.get(&self.0).copied())
    }

    fn detach(&self) {
        for _ in 0..2 {
            unsafe { REMOVE.get().unwrap()(null_mut(), 0, null_mut(), self.0) }
        }
        assert!(self.registration().is_none());
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        assert!(self.registration().is_none());
        let mut weak = null_mut();
        unsafe {
            assert_eq!(objc_initWeak(&mut weak, self.0), self.0);
            objc_release(self.0);
            assert!(objc_loadWeakRetained(&mut weak).is_null());
            objc_destroyWeak(&mut weak);
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn IOHIDDeviceGetProperty(hid: Ref, key: Ref) -> Ref {
    unsafe { send!(hid.cast_mut(), c"objectForKey:", Id => key.cast_mut(); Ref) }
}

#[unsafe(no_mangle)]
extern "C" fn IOHIDDeviceRegisterInputReportCallback(
    hid: Id,
    buffer: *mut u8,
    length: isize,
    cb: Option<Report>,
    context: Id,
) {
    assert!(!buffer.is_null() && length == 512);
    REGISTRY.with_borrow_mut(|map| {
        if let Some(callback) = cb {
            assert!(!context.is_null());
            assert!(
                map.insert(
                    hid,
                    Registration {
                        callback,
                        buffer,
                        context
                    }
                )
                .is_none()
            );
            trace!("register");
        } else {
            assert!(context.is_null());
            assert_eq!(buffer, map.remove(&hid).unwrap().buffer);
            // Touch the complete buffer at deregistration so ASan checks that
            // the owner has kept it alive until the last callback.
            unsafe { buffer.write_bytes(0xff, 512) }
            trace!("unregister");
        }
    });
}

extern "C" fn changed() {
    trace!("changed");
    let p = PLAYERS.get();
    unsafe { dm_motion_pro_players(p.counts.as_ptr(), p.slots.as_ptr()) }
}

extern "C" fn gc(player: i32, out: *mut i32) -> i32 {
    let p = PLAYERS.get();
    let present = i32::from(p.present);
    trace!("gc {player} {present}");
    unsafe { out.cast::<[i32; 4]>().write(p.axes) }
    present
}

fn read_sticks(player: i32, live: bool) {
    let axes = PLAYERS.get().axes;
    let mut out = [-1, -2, -3, -4];
    let mask = unsafe {
        dm_pro_sticks(
            player,
            if live { axes.as_ptr() } else { null() },
            out.as_mut_ptr(),
        )
    };
    let [a, b, c, d] = out;
    trace!("sticks {player} {mask} {a} {b} {c} {d}");
}

extern "C" fn notify(player: i32) {
    trace!("notify {player}");
    read_sticks(player, true);
}

fn pack(data: &mut [u8], x: u32, y: u32) {
    data[0] = x as u8;
    data[1] = ((x >> 8) | (y << 4)) as u8;
    data[2] = (y >> 4) as u8;
}

#[cfg(reference)]
fn trial(
    counter: u8,
    replies: &[[u8; 42]; 3],
    lengths: [usize; 3],
    data: &[u8; 49],
) -> (u64, [[u8; 16]; 2], [i32; 21]) {
    #[repr(C)]
    #[derive(Default)]
    struct Pad {
        seen: i32,
        cal: [i32; 2],
        rest: [i32; 4],
        reach: [[i32; 2]; 4],
    }
    unsafe extern "C" {
        fn pad_pro_spi_read(out: *mut u8, counter: u8, addr: u32, len: u8) -> usize;
        fn pad_pro_spi_reply(pad: *mut Pad, data: *const u8, len: usize) -> i32;
        fn pad_pro_decode(
            pad: *mut Pad,
            data: *const u8,
            len: usize,
            buttons: *mut u64,
            axes: *mut i32,
        ) -> i32;
    }
    let mut pad = Pad::default();
    let mut buttons = 0;
    let mut commands = [[0; 16]; 2];
    let mut out = [0; 21];
    unsafe {
        for (cmd, (address, size)) in commands.iter_mut().zip([(0x603d, 18), (0x8010, 22)]) {
            assert_eq!(
                pad_pro_spi_read(cmd.as_mut_ptr(), counter, address, size),
                16
            );
        }
        for i in 0..3 {
            out[i] = pad_pro_spi_reply(&mut pad, replies[i].as_ptr(), lengths[i]);
        }
        assert_eq!(
            pad_pro_decode(
                &mut pad,
                data.as_ptr(),
                data.len(),
                &mut buttons,
                out[17..].as_mut_ptr()
            ),
            1
        );
    }
    out[3..5].copy_from_slice(&pad.cal);
    out[5..9].copy_from_slice(&pad.rest);
    out[9..17].copy_from_slice(pad.reach.as_flattened());
    (buttons, commands, out)
}

#[cfg(not(reference))]
fn trial(
    counter: u8,
    replies: &[[u8; 42]; 3],
    lengths: [usize; 3],
    data: &[u8; 49],
) -> (u64, [[u8; 16]; 2], [i32; 21]) {
    let mut pad = pad_pro_proto::PadPro::default();
    let mut out = [0; 21];
    for i in 0..3 {
        out[i] = pad.spi_reply(&replies[i][..lengths[i]])
    }
    let (buttons, axes) = pad.decode(data).unwrap();
    out[3..5].copy_from_slice(&pad.cal);
    out[5..9].copy_from_slice(&pad.rest);
    out[9..17].copy_from_slice(pad.reach.as_flattened());
    out[17..].copy_from_slice(&axes);
    (
        buttons,
        [false, true].map(|user| pad_pro_proto::pad_pro_spi_read(counter, user)),
        out,
    )
}

// Preserve the seed and event ordering across all 256 sessions. Each trial
// injects malformed calibration, stale sensor data, and a device collision.
struct Trials(u32);

#[derive(Clone, Copy)]
enum Sensor {
    Zero,
    Random,
    Still,
}

impl Trials {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(1664525).wrapping_add(1013904223);
        self.0
    }

    fn calibration(&mut self, i: u32) {
        let mut lengths = [38, 42, 38];
        let mut replies = [[0u8; 42]; 3];
        for (j, r) in replies.iter_mut().enumerate() {
            let user = j == 1;
            r[0] = 0x21;
            r[13] = 128;
            r[14] = 16;
            r[15] = if user { 0x10 } else { 0x3d };
            r[16] = if user { 0x80 } else { 0x60 };
            r[19] = (lengths[j] - 20) as u8;
            for side in 0..2 {
                let mut offset = 20 + side * if user { 11 } else { 9 };
                if user {
                    r[offset] = 0xb2;
                    r[offset + 1] = if (i >> side) & 1 != 0 { 0xa1 } else { 0 };
                    offset += 2;
                }
                for k in 0..3 {
                    let (base, span) = if k == 1 - side {
                        (1550, 970)
                    } else {
                        (400, 1649)
                    };
                    let mut x = base + self.next() % span;
                    let y = base + self.next() % span;
                    if i.is_multiple_of(7) && !user && side == 0 {
                        x = 0
                    }
                    pack(&mut r[offset + 3 * k..], x, y);
                }
            }
            if i % 9 == 1 && user {
                lengths[j] -= 1
            }
            if i.is_multiple_of(13) {
                r[13] = 0
            }
            if i.is_multiple_of(11) {
                r[14] += 1
            }
            if i.is_multiple_of(17) {
                r[15] += 1
            }
        }
        let mut data = [0; 49];
        data[0] = 0x30;
        for byte in &mut data[1..] {
            *byte = (self.next() >> 24) as u8
        }
        let (buttons, commands, out) = trial(i as u8, &replies, lengths, &data);
        trace!(
            "cal {buttons} {}\n{}",
            hex(commands.into_iter().flatten()),
            hex(out.into_iter().flat_map(i32::to_ne_bytes))
        );
    }

    fn send(
        &mut self,
        d: &Device,
        packet: (u32, isize),
        status: (i32, u32, u8),
        counter: u32,
        axes: [u32; 4],
        sensor: Sensor,
    ) {
        let Some(Registration {
            callback,
            buffer,
            context,
        }) = d.registration()
        else {
            return;
        };
        let (id, len) = packet;
        let (result, kind, report) = status;
        // A registered callback owns 512 writable bytes until removal. End
        // the mutable borrow before delivering the packet to either decoder.
        let r = unsafe { &mut *buffer.cast::<[u8; 512]>() };
        r.fill(0);
        r[0] = report;
        r[1] = counter as u8;
        pack(&mut r[6..], axes[0], axes[1]);
        pack(&mut r[9..], axes[2], axes[3]);
        match sensor {
            Sensor::Zero => {}
            Sensor::Random => {
                for v in &mut r[13..78] {
                    *v = (self.next() >> 24) as u8
                }
            }
            Sensor::Still => {
                let (offset, n) = if id == 0x30 { (13, 3) } else { (15, 1) };
                for sample in r[offset..].as_chunks_mut::<12>().0.iter_mut().take(n) {
                    for (dst, value) in sample
                        .as_chunks_mut::<2>()
                        .0
                        .iter_mut()
                        .zip([1i16, 2, 3, -8, 9, 10])
                    {
                        dst.copy_from_slice(&value.to_ne_bytes());
                    }
                }
            }
        }
        unsafe { callback(context, result, d.0, kind, id, buffer, len) }
    }

    fn fire(&mut self, d: &Device, id: u8, len: isize, counter: u32, sensor: Sensor) {
        self.send(d, (id.into(), len), (0, 0, id), counter, [2048; 4], sensor)
    }

    fn pro(&mut self, d: &Device, counter: u32, axes: [u32; 4]) {
        self.send(d, (0x30, 49), (0, 0, 0x30), counter, axes, Sensor::Random)
    }

    fn session(&mut self, i: u32) {
        use Sensor::*;
        trace!("session {i}");
        let player = (i % 8) as i32;
        let odd = !i.is_multiple_of(2);
        let mut players = Players {
            counts: [1; 3],
            slots: std::array::from_fn(|m| if odd { player } else { (player + m as i32) % 8 }),
            present: true,
            axes: [0; 4],
        };
        PLAYERS.set(players);
        changed();
        let d = Device::attach(0x57e, 0x2009, 0, 0, false);
        let ds4 = Device::attach(0x54c, if odd { 0x5c4 } else { 0x9cc }, 1, 5, false);
        let u2w = Device::attach(0x2dc8, 0x6012, 1, if odd { 4 } else { 5 }, false);
        assert!(d.registration().is_some());
        for (vendor, product, page, usage, synthetic) in [
            (0x57e, 0x2009, 1, 5, true),
            (0x2dc8, 0x6012, 1, 6, false),
            (0x2dc8, 0x6012, 2, 5, false),
            (0x57e, 0, 0, 0, false),
        ] {
            assert!(
                Device::attach(vendor, product, page, usage, synthetic)
                    .registration()
                    .is_none()
            );
        }
        for status in [(-1, 0, 0x30), (0, 1, 0x30), (0, 0, 0x11)] {
            self.send(&d, (0x30, 49), status, 1, [0; 4], Zero);
        }
        self.fire(&d, 0x30, 0, 0, Zero);
        self.fire(&d, 0x30, 48, 0, Zero);
        self.fire(&ds4, 1, 78, 0, Random);
        self.fire(&ds4, 0x11, 77, 0, Random);
        self.fire(&u2w, 1, 12, 0, Zero);
        self.fire(&u2w, 1, 33, 0, Zero);
        self.fire(&u2w, 1, 34, 1, Random);
        self.fire(&ds4, 0x11, 78, 1, Random);
        self.fire(&d, 0x30, 49, 1, Random);
        advance(15_000_000);

        // Probe the exact hold and expiry boundaries. A live axis can hand
        // back to GameController or force a per-stick HID fallback.
        let axes = [
            if i.is_multiple_of(4) { 0 } else { 4095 },
            if i.is_multiple_of(3) { 0 } else { 2048 },
            if i.is_multiple_of(5) { 2048 } else { 0 },
            self.next() % 4096,
        ];
        self.pro(&d, 2, axes);
        read_sticks(player, true);
        advance(149_999_999);
        self.pro(&d, 2, axes);
        players.present = !i.is_multiple_of(7);
        players.axes[1] = (i % 3 == 1).into();
        PLAYERS.set(players);
        advance(1);
        self.pro(&d, 3, axes);
        players.present = true;
        PLAYERS.set(players);
        advance(1);
        self.pro(&d, 4, axes);
        read_sticks(player, false);
        read_sticks((player + 1) % 8, true);
        players.axes[..2].fill(1);
        PLAYERS.set(players);
        if odd {
            read_sticks(player, true)
        } else {
            self.pro(&d, 5, axes)
        }
        players.axes.fill(0);
        PLAYERS.set(players);
        read_sticks(player, true);
        self.pro(&d, 6, axes);
        advance(150_000_000);
        self.pro(&d, 7, axes);
        advance(150_000_000);
        self.pro(&d, 8, [0, 4095, 2048, 0]);
        advance(299_999_999);
        read_sticks(player, false);
        advance(1);
        read_sticks(player, true);
        unsafe { dm_motion_pro_active(0) }
        self.fire(&d, 0x30, 49, 9, Zero);
        read_sticks(player, true);
        unsafe { dm_motion_pro_active(1) }
        self.fire(&d, 0x30, 49, 9, Random);

        for count in [2, 1] {
            players.counts[0] = count;
            PLAYERS.set(players);
            changed();
        }
        let other = Device::attach(0x57e, 0x2009, 0, 0, false);
        self.fire(&other, 0x30, 49, 10, Random);
        advance(999_999_999);
        self.fire(&ds4, 0x11, 78, 11, Random);
        advance(1);
        self.fire(&u2w, 1, 34, 12, Random);
        other.detach();
        players.slots[0] = (player + 1) % 8;
        PLAYERS.set(players);
        changed();
        for j in 0..20 {
            let choice = self.next() >> 24;
            advance(u64::from(choice % 8) * 15_000_000);
            if j % 6 == 0 {
                players.axes = std::array::from_fn(|_| (self.next() >> 31) as i32);
                PLAYERS.set(players);
                read_sticks(players.slots[0], true);
            }
            let counter = if choice.is_multiple_of(5) { 0 } else { j };
            let axes = std::array::from_fn(|_| self.next() % 4096);
            self.pro(&d, counter, axes);
            if choice % 4 == 1 {
                self.fire(&ds4, 0x11, 78, j, Random)
            }
            if choice % 3 == 1 {
                self.fire(&u2w, 1, 34, j, Random)
            }
        }
        if i == 0 {
            players.slots = [0, 1, 2];
            PLAYERS.set(players);
            changed();
            advance(1_000_000_000);
            for j in 0..230 {
                advance(15_000_000);
                self.fire(&d, 0x30, 49, j, Still);
                self.fire(&ds4, 0x11, 78, j, Still);
                self.fire(&u2w, 1, 34, j, Still);
            }
            self.fire(&ds4, 0x11, 78, 230, Zero);
            self.fire(&u2w, 1, 34, 230, Zero);
            self.fire(&d, 0x30, 49, 231, Zero);
            advance(100_000_001);
            self.fire(&d, 0x30, 49, 230, Still);
            advance(300_000_001);
            self.fire(&d, 0x30, 49, 230, Still);
        }
        d.detach();
        ds4.detach();
        u2w.detach();
        advance(1_000_000_000);
        assert!(TIMER.get().is_none());
    }
}

fn main() {
    let _pool = Pool::new();
    let failure = std::env::args().nth(1).map_or(0, |s| s.parse().unwrap());
    FAILURE.set(failure);
    let names = [
        null(),
        c"Switch Pro Controller".as_ptr(),
        c"DualShock 4".as_ptr(),
        c"8BitDo Ultimate 2 Wireless".as_ptr(),
        c"Other".as_ptr(),
    ];
    for (i, a) in names.into_iter().enumerate() {
        for (j, b) in names.into_iter().enumerate() {
            trace!("model {i} {j} {}", unsafe { pro_model_of_controller(a, b) });
        }
    }
    unsafe { dm_motion_pro_start(changed, gc, notify) }
    #[cfg(reference)]
    let sticks = unsafe { g_pro_sticks };
    #[cfg(not(reference))]
    let sticks = unsafe { pro_sticks_enabled() };
    trace!("start {} {sticks}", i32::from(SCHEDULED.get()));
    if failure != 0 {
        assert!(!SCHEDULED.get());
    }
    if SCHEDULED.get() {
        let mut trials = Trials(0x5196);
        for i in 0..256 {
            let _pool = Pool::new();
            trials.calibration(i);
            trials.session(i);
            assert!(REGISTRY.with_borrow(HashMap::is_empty));
        }
    }
}
