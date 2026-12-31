// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Wired Xbox One GIP and Xbox 360 XUSB controllers without a macOS driver.
//! Based on dm/host/pad_gip{,_mac}.h and pad_xusb.h. Registry events, USB
//! completions and registry callbacks all run on the main dispatch queue.
use crate::metal_library::{
    Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string,
};
use std::{
    cell::{Cell, RefCell},
    ffi::{CStr, c_char, c_void},
    ptr::{null, null_mut},
    rc::Rc,
};

type Text = *const c_char;
type Object = *const c_void;
type Job = unsafe extern "C" fn(Id);
const NIL: Id = null_mut();
const GIP: u32 = 1;
const XUSB: u32 = 2;
const VENDOR: u32 = 4;
const ABORTED: u32 = 0xe00002eb;
const TERMINATED: u32 = 0xe0000010;

unsafe extern "C" {
    fn gippad_attach(pad: Id);
    fn gippad_detach(pad: Id);
    fn gippad_read(pad: Id);
    fn stick_deadzone_env(right: i32) -> i32;
    fn stick_deadzone_apply_f(x: f32, y: f32, dz: f32, ox: *mut f32, oy: *mut f32);
    fn dm_log(format: Text, ...);
    fn getenv(name: Text) -> *mut c_char;
    fn atoi(s: Text) -> i32;
    fn objc_retain(value: Id) -> Id;
    fn objc_release(value: Id);
    static _NSConcreteStackBlock: [Id; 32];
    static _dispatch_main_q: u8;
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_after_f(when: u64, queue: Id, data: Id, run: Job);
    fn dispatch_async_f(queue: Id, data: Id, run: Job);

    fn IONotificationPortCreate(port: u32) -> Id;
    fn IONotificationPortDestroy(port: Id);
    fn IONotificationPortSetDispatchQueue(port: Id, queue: Id);
    fn IOServiceAddMatchingNotification(
        port: Id,
        kind: Text,
        dict: Object,
        cb: unsafe extern "C" fn(Id, u32),
        context: Id,
        iter: *mut u32,
    ) -> i32;
    fn IORegistryEntryIDMatching(entry: u64) -> Id;
    fn IOServiceGetMatchingService(port: u32, dict: Object) -> u32;
    fn IOObjectRelease(obj: u32) -> i32;
    fn IOIteratorNext(iter: u32) -> u32;
    fn IOObjectConformsTo(obj: u32, class: Text) -> u32;
    fn IORegistryEntryGetRegistryEntryID(service: u32, entry: *mut u64) -> i32;
    fn IORegistryEntryGetChildIterator(service: u32, plane: Text, iter: *mut u32) -> i32;
    fn IORegistryEntryCreateCFProperty(
        service: u32,
        key: Object,
        allocator: Object,
        options: u32,
    ) -> Object;
    fn IOUSBGetNextInterfaceDescriptor(config: *const u8, current: *const u8) -> *const u8;
    fn IOUSBGetNextAssociatedDescriptorWithType(
        config: *const u8,
        parent: *const u8,
        current: *const u8,
        kind: u8,
    ) -> *const u8;
}

macro_rules! log {
    ($fmt:literal $(, $arg:expr)* $(,)?) => {
        unsafe { dm_log(concat!("[dm] ",$fmt,"\0").as_ptr().cast() $(, $arg)*) }
    }
}

fn env(key: &CStr, default: i32) -> i32 {
    unsafe {
        let p = getenv(key.as_ptr());
        if p.is_null() { default } else { atoi(p) }
    }
}

fn main_queue() -> Id {
    (&raw const _dispatch_main_q).cast_mut().cast()
}

fn kind(modes: u32) -> Text {
    match modes & (GIP | XUSB) {
        GIP => c"Xbox One",
        XUSB => c"Xbox 360",
        _ => c"Xbox USB",
    }
    .as_ptr()
}

fn error_message(err: Id) -> Text {
    unsafe { send!(send!(err,c"localizedDescription";Id),c"UTF8String";Text) }
}

// Switch button positions, in dm_input.h order. In each report one byte
// contains the d-pad and one contains the face buttons.
const UP: u64 = 1 << 13;
const DOWN: u64 = 1 << 15;
const LEFT: u64 = 1 << 12;
const RIGHT: u64 = 1 << 14;
const LS: u64 = 1 << 4;
const RS: u64 = 1 << 5;
const L: u64 = 1 << 6;
const R: u64 = 1 << 7;
const ZL: u64 = 1 << 8;
const ZR: u64 = 1 << 9;
const PLUS: u64 = 1 << 10;
const MINUS: u64 = 1 << 11;

#[derive(Clone, Copy, Default, PartialEq)]
struct State {
    buttons: u64,
    sticks: [i32; 4],
    guide: bool,
    heard: bool,
}

fn stick(data: &[u8], side: i32) -> [i32; 2] {
    let axis = |offset: usize| {
        let v = i16::from_le_bytes([data[offset], data[offset + 1]]);
        f32::from(v) / if v < 0 { 32768. } else { 32767. }
    };
    let pct = unsafe { stick_deadzone_env(side) };
    let dz = if pct < 0 { 0.12 } else { pct as f32 / 100. };
    let (mut x, mut y) = (0., 0.);
    unsafe { stick_deadzone_apply_f(axis(0), axis(2), dz, &mut x, &mut y) };
    [x, y].map(|v| (v * 32767.).round_ties_even() as i32)
}

fn input(modes: u32, report: &[u8], letters: bool, guide: bool) -> Option<State> {
    let (dpad, face, lt, rt, axes) = match modes {
        XUSB if report.len() >= 20 && report.starts_with(&[0, 20]) => (
            report[2],
            report[3],
            report[4] >= 64,
            report[5] >= 64,
            &report[6..14],
        ),
        // Bits 8..9 are the only bits needed to test a 10-bit value > 255.
        GIP if report.len() >= 18
            && report[0] == 0x20
            && report[3] >= 14
            && report.len() >= 4 + usize::from(report[3]) =>
        {
            (
                report[5],
                report[4],
                report[7] & 3 != 0,
                report[9] & 3 != 0,
                &report[10..18],
            )
        }
        _ => return None,
    };
    let bit = |byte: u8, mask: u8, button: u64| if byte & mask != 0 { button } else { 0 };
    let mut buttons = bit(dpad, 1, UP)
        | bit(dpad, 2, DOWN)
        | bit(dpad, 4, LEFT)
        | bit(dpad, 8, RIGHT)
        | bit(dpad, 64, LS)
        | bit(dpad, 128, RS);
    buttons |= if modes == XUSB {
        bit(dpad, 16, PLUS) | bit(dpad, 32, MINUS) | bit(face, 1, L) | bit(face, 2, R)
    } else {
        bit(dpad, 16, L) | bit(dpad, 32, R) | bit(face, 4, PLUS) | bit(face, 8, MINUS)
    };
    let abxy = u64::from(face >> 4);
    buttons |= if letters {
        abxy
    } else {
        ((abxy & 5) << 1) | ((abxy & 10) >> 1)
    };
    if lt {
        buttons |= ZL;
    }
    if rt {
        buttons |= ZR;
    }
    let [lx, ly] = stick(&axes[..4], 0);
    let [rx, ry] = stick(&axes[4..], 1);
    Some(State {
        buttons,
        sticks: [lx, ly, rx, ry],
        guide,
        heard: true,
    })
}

// IOUSBHost requires destroy even for a successfully opened device whose
// interface subsequently fails to open. alloc/init and copy return +1.
struct Host {
    object: Owned,
}
impl Drop for Host {
    fn drop(&mut self) {
        unsafe { send!(self.object.0, c"destroy";()) }
    }
}
impl Host {
    fn open(class: &CStr, service: &Service, interest: Object, error: &mut Id) -> Option<Self> {
        unsafe {
            let obj = send!(objc_getClass(class.as_ptr()),c"alloc";Id);
            let p = send!(obj,c"initWithIOService:options:queue:error:interestHandler:",
                u32=>service.0, usize=>0, Id=>main_queue(), *mut Id=>error, Object=>interest;Id);
            (!p.is_null()).then(|| Self { object: Owned(p) })
        }
    }
}

struct Pipes {
    input: Owned,
    output: Owned,
    interface: Host,
    capacity: usize,
    protocol: u32,
}

struct Pad {
    entry: u64,
    token: u64,
    name: [u8; 64],
    vid: i32,
    pid: i32,
    letters: bool,
    state: Cell<State>,
    sequence: Cell<u8>,
    // Drop pipes before destroying their interface, then close the device.
    buffer: Owned,
    pipes: Pipes,
    _device: Host,
}

thread_local! {
    static PADS: RefCell<Vec<Rc<Pad>>> = const { RefCell::new(Vec::new()) };
    static TOKEN: Cell<u64> = const { Cell::new(0) };
    static LOGGING: Cell<u32> = const { Cell::new(0) };
    static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
}

fn current(token: u64) -> Option<Rc<Pad>> {
    PADS.try_with(|pads| pads.borrow().iter().find(|p| p.token == token).cloned())
        .ok()
        .flatten()
}

// The controller registry borrows handles on the main queue from attach
// through detach. Pad storage and the name never move in that interval.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn gippad_name(p: Id) -> Text {
    unsafe { (*p.cast::<Pad>()).name.as_ptr().cast() }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn gippad_state(
    p: Id,
    buttons: *mut u64,
    sticks: *mut i32,
    guide: *mut i32,
) {
    let state = unsafe { (*p.cast::<Pad>()).state.get() };
    unsafe {
        buttons.write(state.buttons);
        sticks.cast::<[i32; 4]>().write(state.sticks);
        guide.write(state.guide.into());
    }
}

// Blocks carry only a connection token and their own retained buffer. An
// aborted transfer may complete during destroy or after a reconnect. Neither
// case keeps the device alive or accesses the detached pad.
#[repr(C)]
struct Completion {
    isa: Object,
    flags: i32,
    reserved: i32,
    invoke: unsafe extern "C" fn(*const Completion, i32, usize),
    descriptor: *const Descriptor,
    token: u64,
    buffer: Id,
    read: bool,
}
#[repr(C)]
struct Descriptor {
    reserved: usize,
    size: usize,
    copy: unsafe extern "C" fn(*mut Completion, *const Completion),
    dispose: unsafe extern "C" fn(*const Completion),
}
unsafe extern "C" fn retain_buffer(dst: *mut Completion, src: *const Completion) {
    unsafe { (*dst).buffer = objc_retain((*src).buffer) }
}
unsafe extern "C" fn release_buffer(block: *const Completion) {
    unsafe { objc_release((*block).buffer) }
}
static COMPLETION: Descriptor = Descriptor {
    reserved: 0,
    size: size_of::<Completion>(),
    copy: retain_buffer,
    dispose: release_buffer,
};
unsafe extern "C" fn completed(block: *const Completion, status: i32, n: usize) {
    let block = unsafe { &*block };
    let Some(pad) = current(block.token) else {
        return;
    };
    if !block.read {
        if status != 0 && status as u32 != ABORTED {
            log!(
                "[RED] Xbox One pad '%s': a packet was not sent (IOReturn 0x%x)",
                pad.name(),
                status
            );
        }
    } else if status != 0 {
        log!(
            "controller '%s' (USB, %s): reading stopped (IOReturn 0x%x)",
            pad.name(),
            pad.kind(),
            status
        );
        pad.remove();
    } else {
        let bytes = unsafe { send!(block.buffer,c"bytes";*const u8) };
        if !bytes.is_null() && n <= pad.pipes.capacity {
            // No second IN request is queued until this report is consumed.
            pad.report(unsafe { std::slice::from_raw_parts(bytes, n) });
        }
        pad.listen();
    }
}

impl Pad {
    fn handle(&self) -> Id {
        std::ptr::from_ref(self).cast_mut().cast()
    }
    fn kind(&self) -> Text {
        kind(self.pipes.protocol)
    }
    fn name(&self) -> Text {
        self.name.as_ptr().cast()
    }
    fn remove(&self) {
        let removed = PADS.with_borrow_mut(|pads| {
            let index = pads.iter().position(|p| p.token == self.token)?;
            Some(pads.swap_remove(index))
        });
        if removed.is_some() {
            unsafe { gippad_detach(self.handle()) }
        }
    }
    fn enqueue(&self, read: bool, data: Id) -> Result<(), Id> {
        let block = Completion {
            isa: (&raw const _NSConcreteStackBlock).cast(),
            flags: 1 << 25, // BLOCK_HAS_COPY_DISPOSE
            reserved: 0,
            invoke: completed,
            descriptor: &COMPLETION,
            token: self.token,
            buffer: data,
            read,
        };
        let pipe = if read {
            self.pipes.input.0
        } else {
            self.pipes.output.0
        };
        let mut err = NIL;
        let ok = unsafe {
            send!(pipe,c"enqueueIORequestWithData:completionTimeout:error:completionHandler:",
            Id=>data, f64=>0., *mut Id=>&mut err, *const Completion=>&block;bool)
        };
        if ok { Ok(()) } else { Err(err) }
    }
    fn listen(&self) {
        if let Err(err) = self.enqueue(true, self.buffer.0) {
            log!(
                "[RED] %s pad '%s': cannot read its reports (%s)",
                self.kind(),
                self.name(),
                error_message(err)
            );
            self.remove();
        }
    }
    fn write(&self, data: &[u8]) {
        let buf = unsafe {
            send!(objc_getClass(c"NSMutableData".as_ptr()), c"dataWithBytes:length:",
            *const u8=>data.as_ptr(), usize=>data.len();Id)
        };
        if let Err(err) = self.enqueue(false, buf) {
            log!(
                "[RED] Xbox One pad '%s': cannot send a packet (%s)",
                self.name(),
                error_message(err)
            );
        }
    }
    fn init(&self) {
        let packet = |bytes: &mut [u8]| {
            let seq = self.sequence.get();
            bytes[2] = seq;
            self.sequence.set(seq.wrapping_add(1));
            self.write(bytes);
        };
        packet(&mut [5, 0x20, 0, 1, 0]);
        match (self.vid, self.pid) {
            (0x045e, 0x02ea) => packet(&mut [5, 0x20, 0, 0x0f, 6]),
            (0x045e, 0x0b00) => packet(&mut [0x4d, 0x10, 0, 2, 7, 0]),
            (0x0e6f, _) => {
                packet(&mut [10, 0x20, 0, 3, 0, 1, 0x14]);
                packet(&mut [6, 0x20, 0, 2, 1, 0]);
            }
            (0x24c6, 0x541a | 0x542a | 0x543a) => {
                packet(&mut [9, 0, 0, 9, 0, 15, 0, 0, 0x1d, 0x1d, 0xff, 0, 0]);
                packet(&mut [9, 0, 0, 9, 0, 15, 0, 0, 0, 0, 0, 0, 0]);
            }
            _ => {}
        }
    }
    fn report(&self, r: &[u8]) {
        let protocol = self.pipes.protocol;
        let log = LOGGING.get() & protocol != 0;
        let mut old = self.state.get();
        if protocol == GIP {
            if log && !r.is_empty() && r[0] != 0x20 {
                log!(
                    "[gip] %s: packet 0x%02x, %lu bytes",
                    self.name(),
                    i32::from(r[0]),
                    r.len()
                );
            }
            match r {
                [2, _, _, _, ..] => {
                    log!(
                        "controller '%s' (USB, Xbox One) announced itself again: started again",
                        self.name()
                    );
                    self.state.set(State::default());
                    unsafe { gippad_read(self.handle()) };
                    self.init();
                    return;
                }
                [7, options, seq, _, value, ..] => {
                    if *options == 0x30 {
                        self.write(&[1, 0x20, *seq, 9, 0, 7, 0x20, 2, 0, 0, 0, 0, 0]);
                    }
                    let guide = value & 3 != 0;
                    if guide != old.guide {
                        old.guide = guide;
                        self.state.set(old);
                        unsafe { gippad_read(self.handle()) };
                    }
                    return;
                }
                _ => {}
            }
        }
        if let Some(next) = input(protocol, r, self.letters, old.guide).filter(|s| *s != old) {
            self.state.set(next);
            if protocol == XUSB && log {
                let [a, b, c, d] = next.sticks;
                log!(
                    "[xusb] %s (%04x:%04x): buttons 0x%llx sticks (%d,%d) (%d,%d)",
                    self.name(),
                    self.vid,
                    self.pid,
                    next.buttons,
                    a,
                    b,
                    c,
                    d
                );
            }
            unsafe { gippad_read(self.handle()) };
        }
    }
}

// IO service handles returned by matching and iteration are +1. The host
// device's ioService property only lends its handle for child enumeration.
struct Service(u32);
impl Drop for Service {
    fn drop(&mut self) {
        unsafe { IOObjectRelease(self.0) };
    }
}
fn next(iter: u32) -> Option<Service> {
    let handle = unsafe { IOIteratorNext(iter) };
    (handle != 0).then_some(handle).map(Service)
}
fn children(parent: u32) -> Option<impl Iterator<Item = Service>> {
    let mut iter = 0;
    if unsafe { IORegistryEntryGetChildIterator(parent, c"IOService".as_ptr(), &mut iter) } != 0 {
        return None;
    }
    let owner = Service(iter);
    Some(std::iter::from_fn(move || next(owner.id())))
}
impl Service {
    fn id(&self) -> u32 {
        self.0
    }
    fn is(&self, class: &CStr) -> bool {
        unsafe { IOObjectConformsTo(self.0, class.as_ptr()) != 0 }
    }
    fn property(&self, key: &CStr) -> Owned {
        unsafe { Owned(IORegistryEntryCreateCFProperty(self.0, string(key), null(), 0).cast_mut()) }
    }
    fn int(&self, key: &CStr) -> i32 {
        let value = self.property(key);
        unsafe { send!(value.0,c"intValue";i32) }
    }
    fn claimed(&self, device: bool) -> bool {
        // Keep macOS-owned pads exclusively with GameController. A previous
        // app run can leave configured interfaces with only user clients.
        let Some(mut entries) = children(self.0) else {
            return true;
        };
        entries.any(|node| {
            !node.is(c"IOUserClient")
                && (!device || !node.is(c"IOUSBHostInterface") || node.claimed(false))
        })
    }
}

fn enabled(modes: u32, class: i32, sub: i32, protocol: i32) -> Option<u32> {
    let mode = match (class, sub, protocol) {
        (255, 0x47, 0xd0) => GIP,
        (255, 0x5d, 1) => XUSB,
        _ => return None,
    };
    (mode & modes != 0).then_some(mode)
}

// The framework supplies packed USB descriptors. Check bLength before
// accessing fields and read multi-byte quantities as unaligned LE bytes.
unsafe fn protocol(desc: *const u8, modes: u32) -> Option<u32> {
    if desc.is_null() || unsafe { *desc } < 9 {
        return None;
    }
    unsafe {
        enabled(
            modes,
            (*desc.add(5)).into(),
            (*desc.add(6)).into(),
            (*desc.add(7)).into(),
        )
    }
}
unsafe fn config_protocol(cd: *const u8, modes: u32) -> Option<u32> {
    let mut child = null();
    loop {
        child = unsafe { IOUSBGetNextInterfaceDescriptor(cd, child) };
        if child.is_null() {
            return None;
        }
        if let Some(mode) = unsafe { protocol(child, modes) } {
            return Some(mode);
        }
    }
}

fn pipes(device: &Host, modes: u32, error: &mut Id) -> (Option<Pipes>, bool) {
    let service = unsafe { send!(device.object.0,c"ioService";u32) };
    let Some(entries) = children(service) else {
        return (None, false);
    };
    let mut any = false;
    for node in entries.filter(|n| n.is(c"IOUSBHostInterface")) {
        any = true;
        if enabled(
            modes,
            node.int(c"bInterfaceClass"),
            node.int(c"bInterfaceSubClass"),
            node.int(c"bInterfaceProtocol"),
        )
        .is_none()
        {
            continue;
        }
        let mut err = NIL;
        let Some(interface) = Host::open(c"IOUSBHostInterface", &node, null(), &mut err) else {
            if error.is_null() {
                *error = err;
            }
            continue;
        };
        let obj = interface.object.0;
        let desc = unsafe { send!(obj,c"interfaceDescriptor";*const u8) };
        let Some(protocol) = (unsafe { protocol(desc, modes) }) else {
            continue;
        };
        let cd = unsafe { send!(obj,c"configurationDescriptor";*const u8) };
        if cd.is_null() {
            continue;
        }
        let mut endpoint = null();
        let mut capacity = 64;
        let mut input = Owned(NIL);
        let mut output = Owned(NIL);
        loop {
            endpoint = unsafe { IOUSBGetNextAssociatedDescriptorWithType(cd, desc, endpoint, 5) };
            if endpoint.is_null() {
                break;
            }
            if unsafe { *endpoint < 7 || *endpoint.add(3) & 3 != 3 } {
                continue;
            }
            let address = unsafe { *endpoint.add(2) };
            let inbound = address & 0x80 != 0;
            let pipe = if inbound { &mut input } else { &mut output };
            if !pipe.0.is_null() {
                continue;
            }
            *pipe = unsafe {
                Owned(
                    send!(obj,c"copyPipeWithAddress:error:",usize=>usize::from(address),*mut Id=>&mut err;Id),
                )
            };
            if inbound && !pipe.0.is_null() {
                let size = unsafe { endpoint.add(4).cast::<u16>().read_unaligned() };
                capacity = capacity.max(usize::from(u16::from_le(size) & 0x7ff));
            }
        }
        if input.0.is_null() || (protocol == GIP && output.0.is_null()) {
            if error.is_null() {
                *error = err;
            }
            continue;
        }
        return (
            Some(Pipes {
                input,
                output,
                interface,
                capacity,
                protocol,
            }),
            true,
        );
    }
    (None, any)
}

#[repr(C)]
struct Interest {
    isa: Object,
    flags: i32,
    reserved: i32,
    invoke: unsafe extern "C" fn(*const Interest, Id, u32, Id),
    descriptor: *const [usize; 2],
    entry: u64,
}
unsafe extern "C" fn interest(block: *const Interest, _device: Id, message: u32, _arg: Id) {
    if message == TERMINATED {
        // Only carry the registry ID across dispatch. The read completion
        // may already have detached this device by the time we run.
        let entry = unsafe { (*block).entry };
        unsafe {
            dispatch_async_f(
                main_queue(),
                Box::into_raw(Box::new(entry)).cast(),
                terminated,
            )
        }
    }
}
unsafe extern "C" fn terminated(data: Id) {
    let entry = unsafe { Box::from_raw(data.cast::<u64>()) };
    let pad = PADS.with_borrow(|pads| pads.iter().find(|p| p.entry == *entry).cloned());
    if let Some(pad) = pad {
        log!(
            "controller '%s' (USB, %s) unplugged",
            pad.name(),
            pad.kind()
        );
        pad.remove();
    }
}

fn name_bytes(name: &CStr) -> [u8; 64] {
    let mut bytes = [0; 64];
    let n = 63.min(name.count_bytes());
    bytes[..n].copy_from_slice(&name.to_bytes()[..n]);
    bytes
}

struct Open {
    entry: u64,
    modes: u32,
    attempts: u8,
    configured: bool,
}

unsafe extern "C" fn open_delayed(data: Id) {
    let job = unsafe { Box::from_raw(data.cast::<Open>()) };
    job.run();
}
impl Open {
    fn schedule(self, delay: i64) {
        let data = Box::into_raw(Box::new(self)).cast();
        unsafe { dispatch_after_f(dispatch_time(0, delay), main_queue(), data, open_delayed) }
    }
    fn run(mut self) {
        let entry = self.entry;
        if PADS.with_borrow(|pads| pads.iter().any(|p| p.entry == entry)) {
            return;
        }
        let service = unsafe { IOServiceGetMatchingService(0, IORegistryEntryIDMatching(entry)) };
        if service == 0 {
            return;
        }
        let service = Service(service);
        if service.claimed(true) {
            return;
        }
        let vid = service.int(c"idVendor");
        let pid = service.int(c"idProduct");
        let product = service.property(c"USB Product Name");
        let text = unsafe { send!(product.0,c"UTF8String";Text) };
        let mut name = name_bytes(if !text.is_null() {
            unsafe { CStr::from_ptr(text) }
        } else if self.modes == GIP {
            c"Xbox One controller"
        } else {
            c"Xbox USB controller"
        });
        let label = name.as_ptr().cast::<c_char>();
        static INTEREST: [usize; 2] = [0, size_of::<Interest>()];
        let block = Interest {
            isa: (&raw const _NSConcreteStackBlock).cast(),
            flags: 0,
            reserved: 0,
            invoke: interest,
            descriptor: &INTEREST,
            entry,
        };
        let mut err = NIL;
        let Some(device) = Host::open(
            c"IOUSBHostDevice",
            &service,
            (&raw const block).cast(),
            &mut err,
        ) else {
            log!(
                "[RED] %s pad '%s' (%04x:%04x): cannot open it (%s)",
                kind(self.modes),
                label,
                vid,
                pid,
                error_message(err)
            );
            return;
        };
        drop(service);
        let (mut found, mut any) = pipes(&device, self.modes, &mut err);
        if !any && !self.configured {
            let cd = unsafe {
                send!(device.object.0,c"configurationDescriptorWithIndex:error:",usize=>0,*mut Id=>null_mut();*const u8)
            };
            let value = if !cd.is_null() && unsafe { *cd >= 9 } {
                let Some(mode) = (unsafe { config_protocol(cd, self.modes) }) else {
                    self.no_profile(label, vid, pid);
                    return;
                };
                self.modes = mode | (self.modes & VENDOR);
                usize::from(unsafe { *cd.add(5) })
            } else if self.modes & VENDOR != 0 || !cd.is_null() {
                self.no_profile(label, vid, pid);
                return;
            } else {
                1
            };
            if !unsafe {
                send!(device.object.0,c"configureWithValue:matchInterfaces:error:",
                usize=>value,bool=>false,*mut Id=>&mut err;bool)
            } {
                log!(
                    "[RED] %s pad '%s': cannot configure it (%s)",
                    kind(self.modes),
                    label,
                    error_message(err)
                );
                return;
            }
            // Configuring twice tears down interfaces still registering.
            self.configured = true;
            (found, any) = pipes(&device, self.modes, &mut err);
        }
        let Some(pipes) = found else {
            let k = kind(self.modes);
            if !any {
                if self.attempts > 1 {
                    self.attempts -= 1;
                    self.schedule(100_000_000);
                } else {
                    log!(
                        "[RED] %s pad: its interface did not appear after the configuration",
                        k
                    );
                }
            } else if !err.is_null() {
                log!(
                    "[RED] %s pad '%s': cannot open its interface (%s)",
                    k,
                    label,
                    error_message(err)
                );
            } else if self.modes & VENDOR == 0 || LOGGING.get() & self.modes != 0 {
                log!(
                    "controller '%s' (%04x:%04x): no usable %s interface, not read",
                    label,
                    vid,
                    pid,
                    k
                );
            }
            return;
        };
        if text.is_null() {
            name = name_bytes(if pipes.protocol == XUSB {
                c"Xbox 360 controller"
            } else {
                c"Xbox One controller"
            });
        }
        let buffer = unsafe {
            send!(pipes.interface.object.0,c"ioDataWithCapacity:error:",usize=>pipes.capacity,*mut Id=>&mut err;Id)
        };
        if buffer.is_null() {
            log!(
                "[RED] %s pad '%s': cannot allocate its read buffer (%s)",
                kind(pipes.protocol),
                name.as_ptr(),
                error_message(err)
            );
            return;
        }
        let token = TOKEN.get().wrapping_add(1);
        TOKEN.set(token);
        let pad = Rc::new(Pad {
            entry,
            token,
            name,
            vid,
            pid,
            letters: env(c"DM_PAD_LETTERS", 0) > 0,
            state: Cell::default(),
            sequence: Cell::default(),
            buffer: Owned(unsafe { objc_retain(buffer) }),
            pipes,
            _device: device,
        });
        PADS.with_borrow_mut(|pads| pads.push(pad.clone()));
        log!(
            "controller '%s' (USB, %s, %04x:%04x): no macOS driver has it: read here",
            pad.name(),
            pad.kind(),
            vid,
            pid
        );
        if pad.pipes.protocol == GIP {
            pad.init();
        }
        unsafe { gippad_attach(pad.handle()) };
        pad.listen();
    }
    fn no_profile(&self, label: Text, vid: i32, pid: i32) {
        if LOGGING.get() & self.modes != 0 {
            log!(
                "controller '%s' (%04x:%04x): no %s interface in configuration, not configured",
                label,
                vid,
                pid,
                kind(self.modes)
            );
        }
    }
}

unsafe extern "C" fn matched(context: Id, iter: u32) {
    let modes = context.addr() as u32;
    while let Some(service) = next(iter) {
        let mut entry = 0;
        if unsafe { IORegistryEntryGetRegistryEntryID(service.0, &mut entry) } == 0 {
            Open {
                entry,
                modes,
                attempts: 10,
                configured: false,
            }
            .schedule(1_500_000_000);
        }
    }
}

struct Port(Id);
impl Drop for Port {
    fn drop(&mut self) {
        unsafe { IONotificationPortDestroy(self.0) }
    }
}
struct Watch {
    _gip: Option<Service>,
    _vendor: Option<Service>,
    _port: Port,
}

fn watch(port: &Port, modes: u32, sub: i32, protocol: i32) -> Option<Service> {
    let mut iter = 0;
    let context = std::ptr::without_provenance_mut(modes as usize);
    // IOKit consumes a +1 dictionary even on error. Matching by property
    // avoids claiming an unrelated vendor-specific device.
    unsafe {
        let dict = objc_getClass(c"NSMutableDictionary".as_ptr());
        let props = send!(dict,c"dictionary";Id);
        for (key, value) in [
            (c"bDeviceClass", 255),
            (c"bDeviceSubClass", sub),
            (c"bDeviceProtocol", protocol),
        ] {
            let number = send!(objc_getClass(c"NSNumber".as_ptr()),c"numberWithInt:",i32=>value;Id);
            send!(props,c"setObject:forKey:",Id=>number,Id=>string(key);());
        }
        let filter = send!(dict,c"dictionary";Id);
        send!(filter,c"setObject:forKey:",Id=>string(c"IOUSBHostDevice"),Id=>string(c"IOProviderClass");());
        send!(filter,c"setObject:forKey:",Id=>props,Id=>string(c"IOPropertyMatch");());
        if IOServiceAddMatchingNotification(
            port.0,
            c"IOServiceFirstMatch".as_ptr(),
            objc_retain(filter),
            matched,
            context,
            &mut iter,
        ) != 0
        {
            return None;
        }
        matched(context, iter);
    }
    Some(Service(iter))
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn gippad_start() {
    let modes = (u32::from(env(c"DM_GIP_PADS", 1) != 0) * GIP)
        | (u32::from(env(c"DM_XUSB", 1) != 0) * XUSB);
    LOGGING.set(
        (u32::from(env(c"DM_GIP_LOG", 0) != 0) * GIP)
            | (u32::from(env(c"DM_XUSB_LOG", 0) != 0) * XUSB),
    );
    WATCH.set(None);
    if modes == 0 {
        return;
    }
    let port = unsafe { IONotificationPortCreate(0) };
    if port.is_null() {
        return;
    }
    let port = Port(port);
    unsafe { IONotificationPortSetDispatchQueue(port.0, main_queue()) };
    let gip = if modes & GIP != 0 {
        watch(&port, GIP, 0x47, 0xd0)
    } else {
        None
    };
    if modes & GIP != 0 && gip.is_none() {
        log!(
            "[RED] Xbox One pads: cannot watch USB devices; only GameController controllers are read"
        );
    }
    let vendor = watch(&port, modes | VENDOR, 255, 255);
    if vendor.is_none() {
        log!(
            "[RED] %s pads: cannot watch vendor-specific USB devices; only GameController controllers are read",
            kind(modes)
        );
    }
    if gip.is_some() || vendor.is_some() {
        WATCH.set(Some(Watch {
            _gip: gip,
            _vendor: vendor,
            _port: port,
        }));
    }
}
