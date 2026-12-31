// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! macOS vibration output. Guest threads only submit snapshots. One serial
//! queue owns all routes, with a separate writer per potentially blocking HID.
//! Timers and callbacks hold weak session references across game switches.
use crate::haptics::*;
use crate::metal_library::{
    Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string,
};
use std::{
    ffi::{CStr, c_char, c_void},
    ptr::{null, null_mut},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
#[path = "haptics_core.rs"]
mod core_haptics;

const NIL: Id = null_mut();
const PLAYERS: usize = 8;
const SECOND: u64 = 1_000_000_000;
const MILLIS: u64 = 1_000_000;
const INACTIVE: u32 = 1;
const HELD: u32 = 4;
type Sink = extern "C" fn(*const Snapshot);
type Callback = unsafe extern "C" fn(Id);
unsafe extern "C" {
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn getenv(key: *const c_char) -> *mut c_char;
    fn strtof(value: *const c_char, end: *mut *mut c_char) -> f32;
    fn atoi(value: *const c_char) -> i32;
    fn atexit(f: extern "C" fn()) -> i32;
    fn objc_retain(object: Id) -> Id;
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    static GCProductCategoryDualSense: Id;
    static GCProductCategoryDualShock4: Id;
    static NSApplicationWillResignActiveNotification: Id;
    static NSApplicationDidBecomeActiveNotification: Id;
    static NSApplicationWillTerminateNotification: Id;
    static _NSConcreteStackBlock: [Id; 32];

    fn dispatch_queue_create(label: *const c_char, attr: Id) -> Id;
    fn dispatch_queue_set_specific(queue: Id, key: Id, value: Id, drop: Option<Callback>);
    fn dispatch_get_specific(key: Id) -> Id;
    fn dispatch_sync_f(queue: Id, data: Id, run: Callback);
    fn dispatch_async_f(queue: Id, data: Id, run: Callback);
    fn dispatch_after_f(when: u64, queue: Id, data: Id, run: Callback);
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_walltime(when: *const [i64; 2], delta: i64) -> u64;
    fn dispatch_group_create() -> Id;
    fn dispatch_group_enter(group: Id);
    fn dispatch_group_leave(group: Id);
    fn dispatch_group_wait(group: Id, deadline: u64) -> isize;
    fn dispatch_release(object: Id);
}
fn now_ns() -> u64 {
    unsafe { clock_gettime_nsec_np(6) } // CLOCK_MONOTONIC on Darwin
}
fn ns(s: &CStr) -> Id {
    unsafe { string(s) }
}
fn text(obj: Id) -> String {
    unsafe {
        let s = send!(obj,c"UTF8String";*const c_char);
        if s.is_null() {
            String::new()
        } else {
            CStr::from_ptr(s).to_string_lossy().into_owned()
        }
    }
}
fn pooled(f: impl FnOnce()) {
    unsafe {
        let pool = objc_autoreleasePoolPush();
        f();
        objc_autoreleasePoolPop(pool);
    }
}

struct Dispatch(Id);
// SAFETY: queues and groups are retained libdispatch objects, safe to submit
// to and wait on from any thread. Submitted tasks retain their target queue.
unsafe impl Send for Dispatch {}
unsafe impl Sync for Dispatch {}
impl Drop for Dispatch {
    fn drop(&mut self) {
        unsafe { dispatch_release(self.0) }
    }
}
impl Dispatch {
    fn queue(label: &CStr) -> Self {
        unsafe { Self(dispatch_queue_create(label.as_ptr(), NIL)) }
    }
    fn submit<F: FnOnce() + Send + 'static>(&self, delay: Option<u64>, f: F) {
        unsafe extern "C" fn run<F: FnOnce()>(ptr: Id) {
            let f = unsafe { Box::from_raw(ptr.cast::<F>()) };
            pooled(f);
        }
        let ptr = Box::into_raw(Box::new(f)).cast();
        // Exactly one dispatch call takes ownership, including for a stale timer.
        unsafe {
            match delay {
                Some(d) => dispatch_after_f(dispatch_time(0, d as i64), self.0, ptr, run::<F>),
                None => dispatch_async_f(self.0, ptr, run::<F>),
            }
        }
    }
    fn sync<F: FnOnce() + Send>(&self, f: F) {
        unsafe extern "C" fn run<F: FnOnce()>(ptr: Id) {
            // dispatch_sync_f runs once and returns before this frame leaves.
            pooled(unsafe { ptr.cast::<F>().read() });
        }
        unsafe {
            if !dispatch_get_specific(self.0).is_null() {
                return f();
            }
            let mut job = std::mem::ManuallyDrop::new(f);
            dispatch_sync_f(self.0, (&mut *job as *mut F).cast(), run::<F>);
        }
    }
}
struct Pending(Arc<Dispatch>);
impl Drop for Pending {
    fn drop(&mut self) {
        unsafe { dispatch_group_leave(self.0.0) }
    }
}
#[derive(Default)]
struct Outputs {
    routes: [Route; PLAYERS],
    sinks: [Option<Sink>; PLAYERS],
    timed_out: u32,
}
// SAFETY: all mutation, messaging, and release of controller objects is
// serialized on the session queue. Teardown empties routes there before drop.
unsafe impl Send for Outputs {}
struct Session {
    queue: Dispatch,
    writes: Arc<Dispatch>,
    outputs: Mutex<Outputs>,
    down: AtomicBool,
    errors: AtomicU64,
    generation: u64,
    gain: f32,
    minimum: f32,
    log: bool,
}
impl Session {
    fn new() -> Arc<Self> {
        let mut gain = 1.;
        let mut minimum = 0.;
        let log;
        unsafe {
            let e = getenv(c"DM_RUMBLE_GAIN".as_ptr());
            if !e.is_null() {
                let v = strtof(e, null_mut());
                if v.is_finite() {
                    gain = v.clamp(0., 16.);
                }
            }
            let e = getenv(c"DM_RUMBLE_MIN".as_ptr());
            if !e.is_null() && *e != 0 {
                let mut end = null_mut();
                let v = strtof(e, &mut end);
                if end != e && *end == 0 && v.is_finite() {
                    minimum = v.clamp(0., 0.9);
                }
            }
            let e = getenv(c"DM_RUMBLE_LOG".as_ptr());
            log = !e.is_null() && (*e == 0 || atoi(e) != 0);
        }
        let queue = Dispatch::queue(c"dm.rumble");
        unsafe { dispatch_queue_set_specific(queue.0, queue.0, queue.0, None) };
        Arc::new(Self {
            queue,
            writes: Arc::new(Dispatch(unsafe { dispatch_group_create() })),
            outputs: Mutex::default(),
            down: AtomicBool::new(false),
            errors: AtomicU64::new(0),
            generation: next_id(),
            gain,
            minimum,
            log,
        })
    }
    fn pending(&self) -> Pending {
        unsafe { dispatch_group_enter(self.writes.0) };
        Pending(self.writes.clone())
    }
    fn wait(&self) {
        unsafe {
            dispatch_group_wait(self.writes.0, dispatch_walltime(null(), SECOND as i64));
        }
    }
    fn report(&self) -> bool {
        let n = self.errors.fetch_add(1, Ordering::Relaxed) + 1;
        n <= 8 || n.is_multiple_of(64)
    }
    fn schedule(
        self: &Arc<Self>,
        delay: Option<u64>,
        job: impl FnOnce(&Arc<Self>, &mut Outputs) + Send + 'static,
    ) {
        let session = Arc::downgrade(self);
        self.queue.submit(delay, move || {
            if let Some(ctx) = session.upgrade()
                && !ctx.down.load(Ordering::Acquire)
            {
                let mut out = ctx.outputs.lock().unwrap();
                job(&ctx, &mut out);
            }
        });
    }
    fn after(
        self: &Arc<Self>,
        ns: u64,
        job: impl FnOnce(&Arc<Self>, &mut Outputs) + Send + 'static,
    ) {
        self.schedule(Some(ns), job)
    }
    fn post(self: &Arc<Self>, job: impl FnOnce(&Arc<Self>, &mut Outputs) + Send + 'static) {
        self.schedule(None, job)
    }
    fn sync(self: &Arc<Self>, job: impl FnOnce(&Arc<Self>, &mut Outputs) + Send) {
        self.queue
            .sync(|| job(self, &mut self.outputs.lock().unwrap()))
    }
    fn level(&self, x: f32) -> f32 {
        if x.is_finite() && x > self.minimum {
            (x.min(1.) - self.minimum) / (1. - self.minimum)
        } else {
            0.
        }
    }
    fn scale(&self, mut s: Snapshot) -> Snapshot {
        for m in &mut s.motors {
            m.low = self.level(m.low * self.gain);
            m.high = self.level(m.high * self.gain);
        }
        s
    }
    fn mix(&self, s: Snapshot, scale: f32) -> [u16; 2] {
        let [l, r] = s.motors;
        // Match the first multiply fused onto the second on arm64.
        [
            l.low.mul_add(0.85, r.low * 0.15),
            l.high.mul_add(0.15, r.high * 0.85),
        ]
        .map(|x| (self.level(x * self.gain) * scale).round_ties_even() as u16)
    }
}

#[unsafe(link_section = "__DATA,__dm_keep")]
static NEXT: AtomicU64 = AtomicU64::new(1);
fn next_id() -> u64 {
    NEXT.fetch_add(1, Ordering::Relaxed)
}
#[unsafe(link_section = "__DATA,__dm_keep")]
static AT_EXIT: AtomicBool = AtomicBool::new(false);
#[unsafe(link_section = "__DATA,__dm_keep")]
static ACTIVE: Mutex<Option<Arc<Session>>> = Mutex::new(None);
fn active() -> Option<Arc<Session>> {
    ACTIVE.lock().unwrap().clone()
}

struct Manager {
    controllers: [Owned; PLAYERS],
    observers: [Owned; 3],
}
// SAFETY: the route lock serializes ownership of controller and notification
// tokens. The synchronous configure call borrows a retained controller.
unsafe impl Send for Manager {}
#[unsafe(link_section = "__DATA,__dm_keep")]
static MANAGER: Mutex<Manager> = Mutex::new(Manager {
    controllers: [const { Owned(NIL) }; PLAYERS],
    observers: [const { Owned(NIL) }; 3],
});
#[repr(C)]
struct Observer {
    isa: Id,
    flags: i32,
    reserved: i32,
    invoke: unsafe extern "C" fn(*const Observer, Id),
    descriptor: *const [usize; 2],
    generation: u64,
    event: usize,
}
impl Manager {
    fn observe(&mut self, ctx: &Session) {
        unsafe extern "C" fn receive(block: *const Observer, _note: Id) {
            let block = unsafe { &*block };
            if let Some(ctx) = active().filter(|s| s.generation == block.generation) {
                if block.event == 2 {
                    ctx.shutdown()
                } else {
                    ctx.suspend(INACTIVE, block.event == 0)
                }
            }
        }
        static DESC: [usize; 2] = [0, size_of::<Observer>()];
        unsafe {
            let center = send!(objc_getClass(c"NSNotificationCenter".as_ptr()),c"defaultCenter";Id);
            let events = [
                NSApplicationWillResignActiveNotification,
                NSApplicationDidBecomeActiveNotification,
                NSApplicationWillTerminateNotification,
            ];
            for (event, name) in events.into_iter().enumerate() {
                // NSNotificationCenter copies this stack block. Its captures
                // are only integers, so it requires no copy/dispose hooks.
                let block = Observer {
                    isa: (&raw const _NSConcreteStackBlock).cast_mut().cast(),
                    flags: 0,
                    reserved: 0,
                    invoke: receive,
                    descriptor: &DESC,
                    generation: ctx.generation,
                    event,
                };
                let token = send!(center,c"addObserverForName:object:queue:usingBlock:",Id=>name,Id=>NIL,Id=>NIL,*const Observer=>&block;Id);
                self.observers[event] = Owned(objc_retain(token));
            }
        }
    }
    fn unobserve(&mut self) {
        unsafe {
            let center = send!(objc_getClass(c"NSNotificationCenter".as_ptr()),c"defaultCenter";Id);
            for token in &mut self.observers {
                if !token.0.is_null() {
                    send!(center,c"removeObserver:",Id=>token.0;());
                    *token = Owned(NIL);
                }
            }
        }
    }
}

impl Outputs {
    fn silence(&self, p: usize) {
        if let Some(sink) = self.sinks[p] {
            sink(&Snapshot {
                player: p as i32,
                ..Default::default()
            })
        }
    }
    fn stop(&mut self, ctx: &Arc<Session>) {
        for p in 0..PLAYERS {
            self.routes[p].stop(ctx, p);
            self.silence(p);
        }
    }
    fn configure(&mut self, ctx: &Arc<Session>, p: usize, controller: Id) {
        self.routes[p].stop(ctx, p);
        self.routes[p].release(ctx, p);
        if self.sinks[p].is_some() {
            self.silence(p);
            dm_haptics_route(p as i32, 1);
            return;
        }
        if !controller.is_null() {
            if let Some(route) = self.hid(ctx, p, controller) {
                self.routes[p] = route;
            } else if let Some(ch) = unsafe { core_haptics::configure(p, controller) } {
                self.routes[p] = Route::Core(ch);
            }
        }
        dm_haptics_route(p as i32, i32::from(!matches!(self.routes[p], Route::Off)));
    }
}
impl Session {
    fn suspend(self: &Arc<Self>, reason: u32, on: bool) {
        if on && self.log {
            let avail = dm_haptics_available();
            for p in 0..PLAYERS {
                if avail >> p & 1 != 0 {
                    eprintln!(
                        "rumble: player {} suspend reason={reason} {}",
                        p + 1,
                        guest(p)
                    );
                }
            }
        }
        dm_haptics_suspend(reason, i32::from(on));
        if on {
            self.sync(|ctx, out| out.stop(ctx))
        }
    }
    fn shutdown(self: &Arc<Self>) {
        self.suspend(INACTIVE, true);
        self.wait();
    }
}

extern "C" fn apply(s: Snapshot) {
    let p = s.player as usize;
    if p >= PLAYERS {
        return;
    }
    if let Some(ctx) = active() {
        ctx.post(move |ctx, out| {
            if s.epoch != dm_haptics_epoch(s.player) {
                return;
            }
            if let Some(sink) = out.sinks[p] {
                sink(&ctx.scale(s));
                return;
            }
            match &mut out.routes[p] {
                Route::Off => (),
                Route::Core(ch) => ch.apply(ctx, s),
                Route::Ds4(d) => d.send(ctx, ctx.mix(s, 255.)),
                Route::Pro(o) => o.apply(ctx, ctx.scale(s)),
                Route::Erm(o) => o.apply(ctx, s),
            }
        })
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn dm_haptics_apple_set_sink(p: i32, sink: Option<Sink>) {
    let index = p as usize;
    if index >= PLAYERS {
        return;
    }
    let manager = MANAGER.lock().unwrap();
    let Some(ctx) = active() else { return };
    dm_haptics_route(p, 0);
    let controller = manager.controllers[index].0 as usize;
    ctx.sync(|ctx, out| {
        out.silence(index);
        out.sinks[index] = sink;
        out.configure(ctx, index, controller as Id);
    });
}
/// # Safety
/// A non-null controller is a borrowed GCController for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_haptics_apple_controller(p: i32, controller: Id) {
    let index = p as usize;
    if index >= PLAYERS {
        return;
    }
    let mut manager = MANAGER.lock().unwrap();
    let Some(ctx) = active() else { return };
    if manager.controllers[index].0 != controller {
        manager.controllers[index] = Owned(unsafe { objc_retain(controller) });
        dm_haptics_route(p, 0);
        let ptr = controller as usize;
        ctx.sync(|ctx, out| out.configure(ctx, index, ptr as Id));
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn dm_haptics_apple_hold(on: i32) {
    if let Some(ctx) = active() {
        ctx.suspend(HELD, on != 0)
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn dm_haptics_apple_shutdown() {
    if let Some(ctx) = active() {
        ctx.shutdown()
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn dm_haptics_apple_teardown() {
    let mut manager = MANAGER.lock().unwrap();
    let old = ACTIVE.lock().unwrap().take();
    dm_haptics_init(None, 0);
    if let Some(ctx) = old {
        ctx.down.store(true, Ordering::Release);
        ctx.suspend(INACTIVE, true);
        manager.unobserve();
        ctx.sync(|ctx, out| {
            out.stop(ctx);
            out.sinks.fill(None);
            for (p, route) in out.routes.iter_mut().enumerate() {
                route.release(ctx, p)
            }
        });
        ctx.wait();
        manager.controllers.fill_with(|| Owned(NIL));
        dm_haptics_init(None, 0);
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn dm_haptics_apple_init() {
    let mut manager = MANAGER.lock().unwrap();
    if active().is_some() {
        return;
    }
    let ctx = Session::new();
    *ACTIVE.lock().unwrap() = Some(ctx.clone());
    let enabled = unsafe {
        let e = getenv(c"DM_RUMBLE".as_ptr());
        e.is_null() || atoi(e) != 0
    };
    dm_haptics_init(Some(apply), i32::from(enabled));
    ctx.sync(|ctx, out| out.configure(ctx, 0, NIL));
    manager.observe(&ctx);
    if !AT_EXIT.swap(true, Ordering::AcqRel) {
        unsafe {
            atexit(dm_haptics_apple_shutdown);
        }
    }
}

type Object = *const c_void;

// Query the registry on each connect. An unscheduled IOHIDManager retains a
// stale view after a Bluetooth reconnect. A registry entry has a single owner.
unsafe extern "C" {
    fn IOServiceMatching(name: *const c_char) -> Id;
    fn CFDictionarySetValue(dict: Id, key: Object, value: Object);
    fn CFRelease(obj: Object);
    static kCFBooleanTrue: Object;
    fn IOServiceGetMatchingServices(port: u32, dict: Object, iter: *mut u32) -> i32;
    fn IOIteratorNext(iter: u32) -> u32;
    fn IOObjectRelease(obj: u32) -> i32;
    fn IORegistryEntryGetRegistryEntryID(service: u32, id: *mut u64) -> i32;
    fn IOHIDDeviceCreate(alloc: Object, service: u32) -> Object;
    fn IOHIDDeviceGetProperty(dev: Object, key: Object) -> Object;
    fn IOHIDDeviceOpen(dev: Object, flags: u32) -> i32;
    fn IOHIDDeviceClose(dev: Object, flags: u32) -> i32;
    fn IOHIDDeviceSetReport(dev: Object, kind: u32, id: isize, bytes: *const u8, n: isize) -> i32;
}
const TIMEOUT: i32 = 0xe00002d6_u32 as i32;
struct Service(u32);
impl Drop for Service {
    fn drop(&mut self) {
        unsafe {
            IOObjectRelease(self.0);
        }
    }
}
struct Device {
    raw: Object,
    id: u64,
    bt: bool,
    transport: String,
}
// SAFETY: the retained HID handle is not closed until the last write drops
// its Arc. A device has one writer, either the rumble or per-device queue.
unsafe impl Send for Device {}
unsafe impl Sync for Device {}
impl Drop for Device {
    fn drop(&mut self) {
        unsafe {
            IOHIDDeviceClose(self.raw, 0);
            CFRelease(self.raw);
        }
    }
}
impl Device {
    fn write(&self, bytes: &[u8]) -> i32 {
        unsafe {
            IOHIDDeviceSetReport(
                self.raw,
                1,
                bytes[0] as isize,
                bytes.as_ptr(),
                bytes.len() as isize,
            )
        }
    }
    fn pro_write(&self, report: &[u8; 64]) -> i32 {
        self.write(&report[..if self.bt { 49 } else { 64 }])
    }
}
fn number(dev: Object, key: &CStr) -> i32 {
    unsafe { send!(IOHIDDeviceGetProperty(dev,ns(key)).cast_mut(),c"intValue";i32) }
}
#[derive(Default)]
enum Route {
    #[default]
    Off,
    Core(core_haptics::Channels),
    Ds4(Ds4),
    Pro(Pro),
    Erm(Erm),
}
impl Route {
    fn id(&self) -> Option<u64> {
        match self {
            Self::Ds4(d) => Some(d.dev.id),
            Self::Pro(d) => Some(d.dev.id),
            Self::Erm(d) => Some(d.io.dev.id),
            _ => None,
        }
    }
    fn stop(&mut self, ctx: &Arc<Session>, p: usize) {
        match self {
            Self::Off => (),
            Self::Core(ch) => ch.stop(ctx, p),
            Self::Ds4(d) => d.send(ctx, [0; 2]),
            Self::Pro(o) => o.stop(ctx),
            Self::Erm(o) => o.stop(ctx, p),
        }
    }
    fn release(&mut self, ctx: &Arc<Session>, _p: usize) {
        match std::mem::take(self) {
            Self::Ds4(mut d) => d.send(ctx, [0; 2]),
            Self::Pro(mut o) => o.stop(ctx),
            Self::Erm(o) => o.release(ctx),
            _ => (),
        }
    }
}
impl Outputs {
    fn take_device(
        &self,
        vendor: i32,
        pids: &[i32],
        accept: impl Fn(&Device) -> bool,
    ) -> Option<Device> {
        unsafe {
            let dict = IOServiceMatching(c"IOHIDDevice".as_ptr());
            if dict.is_null() {
                return None;
            }
            let num = send!(objc_getClass(c"NSNumber".as_ptr()),c"numberWithInt:",i32=>vendor;Id);
            CFDictionarySetValue(dict, ns(c"VendorID"), num);
            let mut it = 0;
            if IOServiceGetMatchingServices(0, dict, &mut it) != 0 {
                return None;
            }
            let iter = Service(it);
            loop {
                let s = IOIteratorNext(iter.0);
                if s == 0 {
                    return None;
                }
                let service = Service(s);
                let mut id = 0;
                if IORegistryEntryGetRegistryEntryID(service.0, &mut id) != 0
                    || self.routes.iter().any(|r| r.id() == Some(id))
                {
                    continue;
                }
                let raw = IOHIDDeviceCreate(null(), service.0);
                if raw.is_null() {
                    continue;
                }
                if IOHIDDeviceGetProperty(raw, ns(c"GCSyntheticDevice")) == kCFBooleanTrue
                    || !pids.contains(&number(raw, c"ProductID"))
                    || IOHIDDeviceOpen(raw, 0) != 0
                {
                    CFRelease(raw);
                    continue;
                }
                let transport = text(IOHIDDeviceGetProperty(raw, ns(c"Transport")).cast_mut());
                let dev = Device {
                    raw,
                    id,
                    bt: transport == "Bluetooth",
                    transport,
                };
                if accept(&dev) {
                    return Some(dev);
                }
            }
        }
    }
    fn hid(&self, _ctx: &Session, p: usize, controller: Id) -> Option<Route> {
        let category = unsafe { send!(controller,c"productCategory";Id) };
        let name = text(unsafe { send!(controller,c"vendorName";Id) });
        let label = if name.is_empty() { "unknown" } else { &name };
        if unsafe { send!(category,c"isEqualToString:",Id=>GCProductCategoryDualShock4;bool) }
            && let Some(dev) = self.take_device(0x054c, &[0x05c4, 0x09cc, 0x0ba0], |_| true)
        {
            eprintln!(
                "haptics: player {} controller {label}, rumble through the DualShock 4 effects report ({}, product 0x{:04x})",
                p + 1,
                if dev.bt { "Bluetooth" } else { "USB" },
                number(dev.raw, c"ProductID")
            );
            return Some(Route::Ds4(Ds4 { dev, sent: [0; 2] }));
        }
        if text(category) == "Switch Pro Controller"
            && let Some(dev) = self.take_device(0x057e, &[0x2009], |d| {
                let mut r = [0; 64];
                r[0] = 1;
                r[2..10].copy_from_slice(&NEUTRAL);
                r[10] = 0x48;
                r[11] = 1;
                d.pro_write(&r) == 0
            })
        {
            eprintln!(
                "haptics: player {} controller {label}, rumble through the Pro Controller rumble report ({})",
                p + 1,
                dev.transport
            );
            return Some(Route::Pro(Pro {
                dev,
                clock: Clock::default(),
                current: Default::default(),
                peak: Default::default(),
                sent: NEUTRAL,
                counter: 1,
            }));
        }
        let lower = name.to_ascii_lowercase();
        let spec = SPECS.iter().find(|spec| lower.contains(spec.name))?;
        if self.timed_out & spec.bit != 0 {
            return None;
        }
        unsafe {
            let h = send!(controller,c"haptics";Id);
            let localities = send!(h,c"supportedLocalities";Id);
            if send!(localities,c"count";usize) != 0 {
                return None;
            }
        }
        let mut dev = self.take_device(spec.vendor, &[spec.pid], |dev| {
            number(dev.raw, c"PrimaryUsagePage") == 1
                && matches!(number(dev.raw, c"PrimaryUsage"), 4 | 5)
                && (spec.format == Format::Luna || spec.write(dev, [0; 2]) == 0)
        })?;
        dev.bt = dev.transport.to_ascii_lowercase().contains("bluetooth");
        eprintln!(
            "haptics: player {} controller {label}, rumble through the {} ({})",
            p + 1,
            spec.log,
            dev.transport
        );
        Some(Route::Erm(Erm::new(dev, spec)))
    }
}

struct Ds4 {
    dev: Device,
    sent: [u16; 2],
}
impl Ds4 {
    fn send(&mut self, ctx: &Session, m: [u16; 2]) {
        if self.sent == m {
            return;
        }
        let [l, r] = m.map(|x| x as u8);
        let mut bytes = [0u8; 78];
        let n = if self.dev.bt {
            bytes[..8].copy_from_slice(&[0x11, 0xc4, 0, 1, 0, 0, r, l]);
            // Reflected IEEE CRC, including the Bluetooth output prefix.
            let mut crc = !0u32;
            for b in std::iter::once(0xa2).chain(bytes[..74].iter().copied()) {
                crc ^= b as u32;
                for _ in 0..8 {
                    crc = (crc >> 1) ^ (0xedb88320 & (crc & 1).wrapping_neg())
                }
            }
            bytes[74..].copy_from_slice(&(!crc).to_le_bytes());
            78
        } else {
            bytes[..6].copy_from_slice(&[5, 1, 0, 0, r, l]);
            32
        };
        let err = self.dev.write(&bytes[..n]);
        if err == 0 {
            self.sent = m
        } else if ctx.report() {
            eprintln!("[RED] haptics: DualShock 4 effects report: IOReturn 0x{err:x}")
        }
    }
}

// Pro and dual-ERM transports coalesce peaks between reports and keep only
// the earliest pending timer. Tokens remain unique even across reconnects.
#[derive(Default)]
struct Clock {
    last: u64,
    due: Option<(u64, u64)>,
}
impl Clock {
    fn arm(&mut self, ctx: &Arc<Session>, p: usize, now: u64, target: u64) {
        if self.due.is_some_and(|(at, _)| at <= target) {
            return;
        }
        let tick = Some((target, next_id()));
        self.due = tick;
        ctx.after(target.saturating_sub(now), move |ctx, out| {
            match &mut out.routes[p] {
                Route::Pro(o) if o.clock.due == tick => {
                    o.clock.due = None;
                    o.step(ctx, p);
                }
                Route::Erm(o) if o.clock.due == tick => {
                    o.clock.due = None;
                    o.step(ctx, p);
                }
                _ => (),
            }
        })
    }
}
const NEUTRAL: [u8; 8] = [0, 1, 64, 64, 0, 1, 64, 64];
fn amplitude_code(a: f32) -> u8 {
    // The logarithmic table in pad_jc1.h. Precompute the levels once, then
    // pick the nearest on the log scale using the geometric midpoint.
    static TABLE: std::sync::OnceLock<[f32; 101]> = std::sync::OnceLock::new();
    let levels = TABLE.get_or_init(|| {
        std::array::from_fn(|i| {
            let e = i as f32;
            match i {
                0 => 0.,
                1..16 => (e / 4.).exp2() / 120.,
                16..32 => (e / 16.).exp2() / 17.,
                _ => (e / 32.).exp2() / 8.7,
            }
        })
    });
    if a < levels[1] * std::f32::consts::FRAC_1_SQRT_2 {
        return 0;
    }
    let i = levels.partition_point(|&v| v <= a).saturating_sub(1).max(1);
    (i + usize::from(i < 100 && a * a > levels[i] * levels[i + 1])) as u8
}
fn pro_side(v: Vibration) -> Option<[u8; 4]> {
    let lo = amplitude_code(v.low);
    let hi = amplitude_code(v.high);
    if lo | hi == 0 {
        return None;
    }
    let freq = |hz: f32| (32. * (hz / 10.).log2()).round_ties_even() as u16;
    let hf = (freq(v.high_hz).clamp(0x61, 0xdf) - 0x60) * 4;
    let lf = freq(v.low_hz).clamp(0x41, 0xbf) - 0x40;
    Some([
        hf as u8,
        2 * hi + (hf >> 8) as u8,
        lf as u8 | ((lo & 1) << 7),
        64 + lo / 2,
    ])
}
struct Pro {
    dev: Device,
    clock: Clock,
    current: [Vibration; 2],
    peak: [Vibration; 2],
    sent: [u8; 8],
    counter: u8,
}
impl Pro {
    fn want(&self) -> [u8; 8] {
        let mut data = NEUTRAL;
        for (i, side) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            if let Some(bytes) = pro_side(self.peak[i]).or_else(|| pro_side(self.current[i])) {
                side.copy_from_slice(&bytes)
            }
        }
        data
    }
    fn send(&mut self, ctx: &Session, data: [u8; 8]) -> bool {
        let mut report = [0; 64];
        report[0] = 0x10;
        report[1] = self.counter & 15;
        self.counter = self.counter.wrapping_add(1);
        report[2..10].copy_from_slice(&data);
        let err = self.dev.pro_write(&report);
        self.clock.last = now_ns();
        if err == 0 {
            self.sent = data;
            true
        } else {
            if ctx.report() {
                eprintln!("[RED] haptics: Pro Controller rumble report: IOReturn 0x{err:x}")
            }
            false
        }
    }
    fn step(&mut self, ctx: &Arc<Session>, p: usize) {
        let mut now = now_ns();
        let mut data = self.want();
        if data == NEUTRAL && data == self.sent {
            return;
        }
        let interval = |dirty| if dirty { 15 * MILLIS } else { 30 * MILLIS };
        if self.clock.last == 0 || now >= self.clock.last + interval(data != self.sent) {
            let ok = self.send(ctx, data);
            self.peak = Default::default();
            if !ok && data == NEUTRAL {
                return;
            }
            now = self.clock.last;
            data = self.want();
            if data == NEUTRAL && data == self.sent {
                return;
            }
        }
        self.clock
            .arm(ctx, p, now, self.clock.last + interval(data != self.sent))
    }
    fn apply(&mut self, ctx: &Arc<Session>, s: Snapshot) {
        self.current = s.motors;
        for (peak, v) in self.peak.iter_mut().zip(s.motors) {
            if v.low + v.high >= peak.low + peak.high {
                *peak = v
            }
        }
        self.step(ctx, s.player as usize)
    }
    fn stop(&mut self, ctx: &Session) {
        self.current = Default::default();
        self.peak = Default::default();
        self.clock.due = None;
        if self.sent != NEUTRAL {
            self.send(ctx, NEUTRAL);
        }
    }
}

#[derive(PartialEq)]
enum Format {
    BitDo,
    Stadia,
    Luna,
}
struct Spec {
    name: &'static str,
    log: &'static str,
    vendor: i32,
    pid: i32,
    bit: u32,
    format: Format,
    scale: f32,
    min: u64,
    refresh: u64,
    stops: u8,
}
static SPECS: [Spec; 3] = [
    Spec {
        name: "8bitdo",
        log: "8BitDo output report 0x05",
        vendor: 0x2dc8,
        pid: 0x6012,
        bit: 1,
        format: Format::BitDo,
        scale: 255.,
        min: 20 * MILLIS,
        refresh: 50 * MILLIS,
        stops: 3,
    },
    Spec {
        name: "stadia",
        log: "Stadia effects report 0x05",
        vendor: 0x18d1,
        pid: 0x9400,
        bit: 2,
        format: Format::Stadia,
        scale: 65535.,
        min: 20 * MILLIS,
        refresh: 0,
        stops: 3,
    },
    Spec {
        name: "luna",
        log: "Luna output report 0x03",
        vendor: 0x0171,
        pid: 0x0419,
        bit: 4,
        format: Format::Luna,
        scale: 100.,
        min: 0,
        refresh: 0,
        stops: 1,
    },
];
impl Spec {
    fn write(&self, dev: &Device, [l, r]: [u16; 2]) -> i32 {
        let [lo, lh] = l.to_le_bytes();
        let [ro, rh] = r.to_le_bytes();
        match self.format {
            Format::BitDo => dev.write(&[5, lo, ro, 0, 0]),
            Format::Stadia => dev.write(&[5, lo, lh, ro, rh]),
            Format::Luna => dev.write(&[3, 15, 0, 0, lo, ro, 255, 0, 235]),
        }
    }
}
fn guest(p: usize) -> String {
    let l = dm_haptics_actual(p as i32, 0);
    let r = dm_haptics_actual(p as i32, 1);
    format!(
        "guest L({:.3},{:.3}) R({:.3},{:.3})",
        l.low, l.high, r.low, r.high
    )
}
struct Writer {
    dev: Device,
    queue: Dispatch,
    timed_out: AtomicBool,
}
impl Writer {
    fn write(&self, spec: &Spec, m: [u16; 2]) -> i32 {
        if self.timed_out.load(Ordering::Relaxed) {
            return TIMEOUT;
        }
        let e = spec.write(&self.dev, m);
        if e == TIMEOUT {
            self.timed_out.store(true, Ordering::Relaxed)
        }
        e
    }
}
struct Erm {
    io: Arc<Writer>,
    spec: &'static Spec,
    token: u64,
    clock: Clock,
    current: [u16; 2],
    peak: [u16; 2],
    sent: [u16; 2],
    stops: u8,
    uncertain: bool,
    guest_on: bool,
    writing: Option<bool>,
    suspend: bool,
}
impl Erm {
    fn new(dev: Device, spec: &'static Spec) -> Self {
        let io = Arc::new(Writer {
            dev,
            queue: Dispatch::queue(c"dm.rumble.hid"),
            timed_out: AtomicBool::new(false),
        });
        Self {
            io,
            spec,
            token: next_id(),
            clock: Clock::default(),
            current: [0; 2],
            peak: [0; 2],
            sent: [0; 2],
            stops: 0,
            uncertain: false,
            guest_on: false,
            writing: None,
            suspend: false,
        }
    }
    fn apply(&mut self, ctx: &Arc<Session>, s: Snapshot) {
        let p = s.player as usize;
        let m = ctx.mix(s, self.spec.scale);
        let on = m != [0; 2];
        if ctx.log && on != self.guest_on {
            let [l, r] = s.motors;
            eprintln!(
                "rumble: player {} {} guest -> {} L({:.3},{:.3}) R({:.3},{:.3}) out=[{},{}]",
                p + 1,
                self.spec.log,
                if on { "on" } else { "off" },
                l.low,
                l.high,
                r.low,
                r.high,
                m[0],
                m[1]
            );
        }
        self.guest_on = on;
        self.current = m;
        for (peak, v) in self.peak.iter_mut().zip(m) {
            *peak = (*peak).max(v)
        }
        self.step(ctx, p)
    }
    fn step(&mut self, ctx: &Arc<Session>, p: usize) {
        if self.writing.is_some() {
            return;
        }
        let m = std::array::from_fn(|i| {
            if self.peak[i] == 0 {
                self.current[i]
            } else {
                self.peak[i]
            }
        });
        let on = m != [0; 2];
        let dirty = self.uncertain || m != self.sent;
        let stopping = !on && (dirty || self.stops != 0);
        if !(dirty || stopping || on && self.spec.refresh != 0) {
            return;
        }
        let need = if dirty || stopping {
            self.spec.min
        } else {
            self.spec.refresh
        };
        let now = now_ns();
        if self.clock.last == 0 || need == 0 || now >= self.clock.last + need {
            let why = if !on {
                "stop"
            } else if dirty {
                "send"
            } else {
                "refresh"
            };
            self.send(ctx, p, m, why);
        } else {
            self.clock.arm(ctx, p, now, self.clock.last + need);
        }
    }
    fn send(&mut self, ctx: &Arc<Session>, p: usize, m: [u16; 2], why: &'static str) {
        let on = m != [0; 2];
        let was_on = self.sent != [0; 2];
        self.writing = Some(on);
        self.peak = [0; 2];
        let (io, spec, token) = (self.io.clone(), self.spec, self.token);
        let session = Arc::downgrade(ctx);
        let pending = ctx.pending();
        self.io.queue.submit(None,move ||{
            let start=now_ns();
            let err=io.write(spec,m);
            let end=now_ns();
            drop(io);
            if let Some(ctx)=session.upgrade() && !ctx.down.load(Ordering::Acquire){
                ctx.post(move |ctx,out|{
                    // Keep the group occupied until follow-up writes are queued.
                    let _pending=pending;
                    if ctx.log && (on!=was_on || !on || err!=0){
                        eprintln!("rumble: player {} {} ({why}) -> [{}, {}] {} err=0x{err:x} ({:.1} ms)",p+1,spec.log,m[0],m[1],guest(p),(end-start) as f64 / 1e6);
                    }
                    let current=matches!(&out.routes[p],Route::Erm(o) if o.token==token);
                    if err==TIMEOUT{
                        out.timed_out|=spec.bit;
                        let hint=if spec.format==Format::Luna{" (Luna firmware 305164020 never answers; update it with the Luna Controller app)"}else{""};
                        eprintln!("[RED] haptics: player {} {} timed out: disabling for this session{hint}",p+1,spec.log);
                        if current{
                            out.routes[p]=Route::Off;
                            dm_haptics_route(p as i32,0);
                        }
                    }else if current && let Route::Erm(o)=&mut out.routes[p]{
                        o.done(ctx,p,m,err,end);
                    }
                })
            }
        });
    }
    fn done(&mut self, ctx: &Arc<Session>, p: usize, m: [u16; 2], err: i32, end: u64) {
        self.writing = None;
        self.clock.last = end;
        self.uncertain = err != 0;
        if err != 0 {
            if ctx.report() {
                eprintln!("[RED] haptics: {}: IOReturn 0x{err:x}", self.spec.log)
            }
            if m == [0; 2] {
                self.stops = 0;
                self.suspend = false;
                return;
            }
            dm_haptics_clear(p as i32);
            if !self.suspend {
                return;
            }
        } else {
            self.sent = m;
            self.stops = if m == [0; 2] {
                self.stops.saturating_sub(1)
            } else if self.io.dev.bt {
                self.spec.stops
            } else {
                1
            };
        }
        if std::mem::take(&mut self.suspend)
            && self.current == [0; 2]
            && self.peak == [0; 2]
            && (self.uncertain || self.sent != [0; 2])
        {
            self.send(ctx, p, [0; 2], "suspend");
        } else {
            self.step(ctx, p);
        }
    }
    fn stop(&mut self, ctx: &Arc<Session>, p: usize) {
        self.current = [0; 2];
        self.peak = [0; 2];
        self.clock.due = None;
        self.guest_on = false;
        let safety = self.io.dev.bt
            && self.spec.stops > 1
            && self.stops == 0
            && self.clock.last != 0
            && now_ns() >= self.clock.last + self.spec.min;
        self.stops = 0;
        if self.writing.is_some() {
            self.suspend = true
        } else if self.uncertain || self.sent != [0; 2] || safety {
            self.send(ctx, p, [0; 2], "suspend")
        }
    }
    fn release(self, ctx: &Arc<Session>) {
        // The last Arc closes the device. A retiring device must not race
        // an in-flight write or submit a second write after a timeout.
        let stop = self
            .writing
            .unwrap_or(self.uncertain || self.sent != [0; 2]);
        if stop || self.writing.is_some() {
            let pending = ctx.pending();
            let io = self.io.clone();
            let spec = self.spec;
            self.io.queue.submit(None, move || {
                if stop {
                    io.write(spec, [0; 2]);
                }
                drop(io);
                drop(pending);
            })
        }
    }
}
