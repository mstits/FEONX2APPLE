// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Switch 2 CoreBluetooth transport for macOS. All callbacks and pad list
//! changes are on the main queue. Only the haptic history crosses threads.
use crate::metal_library::{
    Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string,
};
use crate::switch2_proto::*;
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    ffi::{CStr, CString, c_char, c_void},
    ptr::{self, null_mut},
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

const NIL: Id = null_mut();
const SECOND: u64 = 1_000_000_000;
const POWERED_ON: isize = 5;
const CONNECTED: isize = 2;
const WRITE_WITHOUT_RESPONSE: isize = 1;
type Text = *const c_char;
type Callback = unsafe extern "C" fn(Id);
type Address = [u8; 6];
type Identifier = [u8; 16];

#[repr(C)]
pub struct Pad {
    st: PadState,
    alone: i32,
    name: [u8; 48],
    next: *mut Pad,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Front {
    attach: Option<unsafe extern "C" fn(*mut Pad) -> i32>,
    detach: Option<unsafe extern "C" fn(*mut Pad)>,
    read: Option<unsafe extern "C" fn(*mut Pad)>,
    player: Option<unsafe extern "C" fn(*mut Pad) -> i32>,
    blocked: Option<unsafe extern "C" fn() -> i32>,
    padmap: *const c_void,
}
#[repr(C)]
pub struct Snapshot {
    player: i32,
    epoch: u64,
    motors: [[f32; 4]; 2],
}
const _: () = {
    assert!(size_of::<Snapshot>() == 48);
    assert!(size_of::<Front>() == 48);
    assert!(size_of::<Pad>() == 448);
};

unsafe extern "C" {
    fn now_ns() -> u64;
    fn dm_log(format: Text, ...);
    fn dm_motion_clear_hid(player: i32);
    fn dm_motion_clear_joy(player: i32, side: i32);
    fn dm_motion_set_joy(player: i32, side: i32, acc: *const f32, rot: *const f32, t: u64);
    fn dm_motion_set_hid(player: i32, acc: *const f32, rot: *const f32, t: u64);
    fn dm_joy_attach(player: i32, sides: u32);
    fn dm_joy_colors(player: i32, side: i32, rgb: *const u8);
    fn dm_joy_mouse(player: i32, side: i32, dx: i32, dy: i32, state: u32);
    fn dm_joy_mouse_wanted() -> i32;
    fn dm_joy_set(player: i32, side: i32, b: u64, x: i32, y: i32);
    fn dm_joy_npad(player: i32, side: i32) -> u32;
    fn dm_player_npad(player: i32) -> u32;
    fn pad_map_apply_back(map: *const c_void, buttons: u64) -> u64;
    fn arc4random_buf(out: Id, n: usize);
    fn sscanf(text: Text, format: Text, ...) -> i32;
    fn atof(text: Text) -> f64;
    fn atoi(text: Text) -> i32;

    static _dispatch_main_q: u8;
    static _dispatch_source_type_timer: u8;
    fn dispatch_get_global_queue(qos: isize, flags: usize) -> Id;
    fn dispatch_async_f(queue: Id, context: Id, handler: Callback);
    fn dispatch_sync_f(queue: Id, context: Id, handler: Callback);
    fn dispatch_after_f(when: u64, queue: Id, context: Id, handler: Callback);
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_source_create(kind: *const u8, handle: usize, mask: usize, queue: Id) -> Id;
    fn dispatch_source_set_timer(source: Id, when: u64, interval: u64, leeway: u64);
    fn dispatch_source_set_event_handler_f(source: Id, handler: Callback);
    fn dispatch_set_context(source: Id, ctx: Id);
    fn dispatch_resume(source: Id);
    fn dispatch_source_cancel(source: Id);
    fn dispatch_release(source: Id);
    fn objc_retain(object: Id) -> Id;
    fn objc_allocateClassPair(base: Id, name: Text, extra: usize) -> Id;
    fn objc_registerClassPair(class: Id);
    fn objc_getProtocol(name: Text) -> Id;
    fn class_addProtocol(class: Id, protocol: Id) -> bool;
    fn class_addMethod(class: Id, selector: Id, imp: *const c_void, types: Text) -> bool;
    static CBCentralManagerScanOptionAllowDuplicatesKey: Id;
    static CBAdvertisementDataManufacturerDataKey: Id;
    #[link_name = "OBJC_CLASS_$_IOBluetoothHostController"]
    static HOST_CONTROLLER: u8;
}

fn now() -> u64 {
    unsafe { now_ns() }
}
fn log(msg: &str) {
    if let Ok(v) = CString::new(msg) {
        unsafe { dm_log(c"[dm] [sw2] %s".as_ptr(), v.as_ptr()) }
    }
}
macro_rules! note {
    ($($arg:tt)*) => {log(&format!($($arg)*))};
}
fn kind(pid: u16) -> &'static str {
    match pid {
        S2_PID_PRO => "Pro Controller 2",
        S2_PID_JOYCON_L => "Joy-Con 2 (L)",
        _ => "Joy-Con 2 (R)",
    }
}
fn class(name: &CStr) -> Id {
    unsafe { objc_getClass(name.as_ptr()) }
}
fn ns(name: &CStr) -> Id {
    unsafe { string(name) }
}
fn description(error: Id) -> String {
    unsafe {
        let s = send!(error, c"localizedDescription"; Id);
        let p = send!(s, c"UTF8String"; Text);
        if p.is_null() {
            "unknown".into()
        } else {
            CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    }
}
fn option(key: Id) -> Id {
    unsafe {
        let yes = send!(class(c"NSNumber"), c"numberWithBool:", bool => true; Id);
        send!(class(c"NSDictionary"), c"dictionaryWithObject:forKey:", Id => yes, Id => key; Id)
    }
}
fn elements(array: Id) -> impl Iterator<Item = Id> {
    let n = unsafe { send!(array, c"count"; usize) };
    (0..n).map(move |i| unsafe { send!(array, c"objectAtIndex:", usize => i; Id) })
}
// NSData returned by the property getter is borrowed only during this call.
fn with_bytes(data: Id, f: impl FnOnce(&[u8])) {
    unsafe {
        let n = send!(data, c"length"; usize);
        let p = send!(data, c"bytes"; *const u8);
        if n != 0 && !p.is_null() {
            f(std::slice::from_raw_parts(p, n))
        }
    }
}
fn identifier(p: Id) -> Identifier {
    let mut id = [0; 16];
    unsafe {
        let uuid = send!(p, c"identifier"; Id);
        send!(uuid, c"getUUIDBytes:", *mut u8 => id.as_mut_ptr(); ());
    }
    id
}
fn parse_address(p: Text, allow_zero: bool) -> Option<Address> {
    let mut v = [0u32; 6];
    if p.is_null() {
        return None;
    }
    let [a, b, c, d, e, f] = &mut v;
    let n = unsafe { sscanf(p, c"%x%*c%x%*c%x%*c%x%*c%x%*c%x".as_ptr(), a, b, c, d, e, f) };
    if n != 6 || (!allow_zero && v == [0; 6]) {
        return None;
    }
    v.reverse();
    Some(v.map(|x| x as u8))
}
fn env(name: &str) -> Option<CString> {
    std::env::var_os(name).and_then(|s| CString::new(s.as_encoded_bytes()).ok())
}
fn flag(name: &str, default: bool) -> bool {
    env(name).map_or(default, |v| unsafe { atoi(v.as_ptr()) != 0 })
}

#[derive(Clone, Copy)]
struct Config {
    front: Front,
    joy: bool,
    verbose: bool,
    motion: bool,
    right: bool,
    gyro: f32,
    map: Option<[i8; 6]>,
    host: Option<Address>,
}
impl Config {
    fn load(front: Front) -> Self {
        let map = env("DM_SW2_MAP").and_then(|s| {
            let m = s.to_str().ok().and_then(s2_map_parse);
            if m.is_none() {
                log("invalid DM_SW2_MAP, using the built-in maps")
            }
            m
        });
        let gyro = env("DM_SW2_GYRO_DPS")
            .map(|s| unsafe { atof(s.as_ptr()) })
            .filter(|v| *v > 0.)
            .map_or(S2_GYRO_RAD, |v| v as f32 * std::f32::consts::PI / 180.);
        Self {
            front,
            map,
            gyro,
            host: env("DM_SW2_HOST").and_then(|s| parse_address(s.as_ptr(), true)),
            right: !env("DM_SW2_MOTION_SIDE")
                .is_some_and(|s| matches!(s.as_bytes().first(), Some(b'L' | b'l'))),
            joy: !flag("DM_PAD_MERGE", false),
            verbose: flag("DM_SW2_VERBOSE", false),
            motion: flag("DM_SW2_MOTION", true),
        }
    }
    fn player(&self, p: *mut Pad) -> i32 {
        if p.is_null() {
            return -1;
        }
        self.front.player.map_or(-1, |f| unsafe { f(p) })
    }
    fn shown(&self, p: *mut Pad, pid: u16) -> usize {
        let pl = self.player(p);
        if pl < 0 {
            return 0;
        }
        let id = unsafe {
            if pid == S2_PID_PRO {
                dm_player_npad(pl)
            } else {
                dm_joy_npad(pl, i32::from(pid == S2_PID_JOYCON_R))
            }
        };
        if id < 8 { id as usize } else { 0 }
    }
    fn read(&self, p: *mut Pad) {
        if let Some(f) = self.front.read {
            unsafe { f(p) }
        }
    }
    fn attach(&self, p: *mut Pad) -> bool {
        self.front.attach.is_some_and(|f| unsafe { f(p) != 0 })
    }
    fn release(&self, pl: i32, side: i32) {
        if self.joy && pl >= 0 {
            unsafe {
                dm_joy_set(pl, side, 0, 0, 0);
                dm_motion_clear_joy(pl, side)
            }
        }
    }
    fn sync(&self, p: *mut Pad) {
        if !self.joy {
            return;
        }
        let pl = self.player(p);
        if pl < 0 {
            return;
        }
        unsafe {
            let st = &(*p).st;
            let mut bits = 4 | if (*p).alone != 0 { 8 } else { 0 };
            for (side, d) in [&st.left, &st.right].into_iter().enumerate() {
                if d.have != 0 {
                    bits |= 1 << side;
                    dm_joy_colors(
                        pl,
                        side as i32,
                        if d.colored != 0 {
                            d.rgb.as_ptr()
                        } else {
                            ptr::null()
                        },
                    )
                }
            }
            dm_joy_attach(pl, if st.pro.have != 0 { 0 } else { bits })
        }
    }
    // Each linked pad owns exactly one Box. The front end may inspect the
    // list inside attach/read/detach, so unlink before returning its storage.
    fn remove(&self, p: *mut Pad, detach: bool) {
        let mut head = PADS.get();
        let mut link = &mut head;
        unsafe {
            while !link.is_null() && *link != p {
                link = &mut (**link).next
            }
            if link.is_null() {
                return;
            }
            *link = (*p).next;
            PADS.set(head);
            if detach && let Some(f) = self.front.detach {
                f(p)
            }
            drop(Box::from_raw(p));
        }
    }
}
// Reading the list or changing focus from a front callback must not need a
// second mutable borrow of the Bluetooth state.
thread_local! {
    static HUB: RefCell<Option<Hub>> = const { RefCell::new(None) };
    static PADS: Cell<*mut Pad> = const { Cell::new(null_mut()) };
    static SETTINGS: Cell<Option<Config>> = const { Cell::new(None) };
    static ACTIVE: Cell<bool> = const { Cell::new(true) };
}
fn dev(st: &mut PadState, pid: u16) -> &mut Dev {
    match pid {
        S2_PID_PRO => &mut st.pro,
        S2_PID_JOYCON_L => &mut st.left,
        _ => &mut st.right,
    }
}
fn empty(st: &PadState) -> bool {
    st.pro.have == 0 && st.left.have == 0 && st.right.have == 0
}
fn paired(st: &PadState) -> bool {
    st.left.have != 0 && st.right.have != 0
}
fn new_pad(pid: u16, alone: bool) -> *mut Pad {
    let name = if pid == S2_PID_PRO {
        kind(pid)
    } else {
        "Joy-Con 2"
    };
    // The header exposes a plain C record, including zeroed empty devices.
    let mut p: Box<Pad> = Box::new(unsafe { std::mem::zeroed() });
    p.name[..name.len()].copy_from_slice(name.as_bytes());
    p.alone = i32::from(alone);
    Box::into_raw(p)
}
fn link(p: *mut Pad) {
    unsafe { (*p).next = PADS.replace(p) }
}
fn pad_for(pid: u16) -> *mut Pad {
    let mut p = PADS.get();
    while !p.is_null() && pid != S2_PID_PRO {
        let st = unsafe { &(*p).st };
        if unsafe { (*p).alone == 0 }
            && st.pro.have == 0
            && ((pid == S2_PID_JOYCON_L && st.left.have == 0 && st.right.have != 0)
                || (pid == S2_PID_JOYCON_R && st.right.have == 0 && st.left.have != 0))
        {
            return p;
        }
        p = unsafe { (*p).next };
    }
    let p = new_pad(pid, false);
    link(p);
    p
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_switch2_pads() -> *mut Pad {
    PADS.get()
}
#[unsafe(no_mangle)]
pub extern "C" fn dm_switch2_active(on: i32) {
    ACTIVE.set(on != 0);
    if on != 0 {
        return;
    }
    if let Some(cfg) = SETTINGS.get() {
        let mut p = PADS.get();
        while !p.is_null() {
            let pl = cfg.player(p);
            if pl >= 0 {
                unsafe { dm_motion_clear_hid(pl) };
                cfg.release(pl, 0);
                cfg.release(pl, 1)
            }
            p = unsafe { (*p).next };
        }
    }
}
static HISTORY: LazyLock<Mutex<[RumbleLog; 8]>> =
    LazyLock::new(|| Mutex::new([RumbleLog::default(); 8]));
/// # Safety
/// A non-null snapshot must remain readable through the call, including
/// both motors. The sink copies its input before returning to the sender.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_switch2_rumble(state: *const Snapshot) {
    let Some(st) = (unsafe { state.as_ref() }) else {
        return;
    };
    if !(0..8).contains(&st.player) {
        return;
    }
    let samples = st.motors.map(|[a, f, b, g]| s2_haptic_from(a, f, b, g));
    let t = now();
    let mut logs = HISTORY.lock().unwrap();
    s2_rumble_log_add(&mut logs[st.player as usize], t, samples);
}

// The raw contexts passed to repeating timers are unique numeric tokens,
// never pointers to Rust data. Delayed one-shot events own their payload.
#[unsafe(link_section = "__DATA,__dm_keep")]
static NEXT: AtomicUsize = AtomicUsize::new(1);
static RUNNING: AtomicBool = AtomicBool::new(false);
fn token() -> usize {
    NEXT.fetch_add(1, Ordering::Relaxed)
}
fn main_queue() -> Id {
    (&raw const _dispatch_main_q).cast_mut().cast()
}
struct Timer(Id);
impl Timer {
    fn start(interval: u64, leeway: u64, id: usize, handler: Callback) -> Self {
        unsafe {
            let t =
                dispatch_source_create(&raw const _dispatch_source_type_timer, 0, 0, main_queue());
            dispatch_set_context(t, id as Id);
            dispatch_source_set_timer(t, dispatch_time(0, interval as i64), interval, leeway);
            dispatch_source_set_event_handler_f(t, handler);
            dispatch_resume(t);
            Self(t)
        }
    }
}
impl Drop for Timer {
    fn drop(&mut self) {
        unsafe {
            dispatch_source_cancel(self.0);
            dispatch_release(self.0)
        }
    }
}
enum Deadline {
    Connect,
    Handshake,
    Command(usize),
}
fn after(seconds: u64, id: usize, event: Deadline) {
    let ctx = Box::into_raw(Box::new((id, event)));
    unsafe {
        dispatch_after_f(
            dispatch_time(0, (seconds * SECOND) as i64),
            main_queue(),
            ctx.cast(),
            deadline,
        )
    }
}
unsafe extern "C" fn deadline(ctx: Id) {
    let (id, event) = *unsafe { Box::from_raw(ctx.cast::<(usize, Deadline)>()) };
    with_hub(|hub| {
        hub.visit(
            |s| s.id == id,
            |s, h| match event {
                Deadline::Connect
                    if unsafe { send!(s.peripheral.0, c"state"; isize) } != CONNECTED =>
                {
                    log("connecting timed out");
                    h.cancel(s);
                    s.closed = true;
                }
                Deadline::Handshake if s.pad.is_null() => s.fail(h, "handshake timed out"),
                Deadline::Command(seq) if seq == s.seq => s.timeout(h),
                _ => {}
            },
        )
    })
}
#[derive(Default)]
struct Stats {
    last: u64,
    maxgap: u64,
    ticks: u64,
    sent: u64,
    busy: u64,
    start: u64,
}

const WR: usize = 0;
const RESPONSE: usize = 1;
const INPUT: usize = 2;
const VIB: usize = 3;
const VC: usize = 4;
const SIDE: usize = 5;
const CHANNELS: [(&str, usize); 10] = [
    (S2_UUID_CMD_WR, WR),
    (S2_UUID_CMD_RSP, RESPONSE),
    (S2_UUID_INPUT, INPUT),
    (S2_UUID_VIB_JOYCON_R, VIB),
    (S2_UUID_VIB_JOYCON_L, VIB),
    (S2_UUID_VIB_PRO, VIB),
    (S2_UUID_VC_JOYCON_R, VC),
    (S2_UUID_VC_JOYCON_L, VC),
    (S2_UUID_SIDE_JOYCON_R, SIDE),
    (S2_UUID_SIDE_JOYCON_L, SIDE),
];

// Each command has one continuation. In particular, a timed-out memory
// read yields an empty slice and takes the same path as a short reply.
enum Step {
    Identity,
    Bond(u8),
    Shipment(u8),
    Init(u8),
    Gyro,
    Factory(usize),
    User(usize, Vec<u8>),
    Feature(bool),
    Enable(bool),
    Led,
}
struct Command {
    cmd: u8,
    sub: u8,
    payload: Vec<u8>,
    step: Step,
}
struct Session {
    id: usize,
    uuid: Identifier,
    peripheral: Owned,
    delegate: Owned,
    pid: u16,
    mode: i32,
    channels: [Owned; 6],
    closed: bool,
    via_vc: bool,
    replied: bool,
    queue: VecDeque<Command>,
    pending: Option<Command>,
    seq: usize,
    cal: [Cal; 2],
    serial: [u8; 15],
    colors: Option<[u8; 9]>,
    pad: *mut Pad,
    player: i32,
    keepalive: Option<Timer>,
    hold: Hold,
    clock: Clock,
    rest: Rest,
    rest_saved: u64,
    side_motion: SideMotion,
    reports: u64,
    lost: u64,
    interval: u32,
    mouse_on: bool,
    mouse: Option<(i16, i16)>,
    vseq: u8,
    off_left: u8,
    cursor: RumbleCursor,
}
impl Session {
    fn new(p: Id, uuid: Identifier, pid: u16, mode: i32, delegate_class: Id) -> Self {
        let delegate = unsafe { Owned(send!(delegate_class, c"new"; Id)) };
        unsafe { send!(p, c"setDelegate:", Id => delegate.0; ()) }
        Self {
            id: token(),
            uuid,
            peripheral: unsafe { Owned(objc_retain(p)) },
            delegate,
            pid,
            mode,
            channels: std::array::from_fn(|_| Owned(NIL)),
            closed: false,
            via_vc: false,
            replied: false,
            queue: VecDeque::new(),
            pending: None,
            seq: 0,
            cal: [Cal::default(); 2],
            serial: [0; 15],
            colors: None,
            pad: null_mut(),
            player: 0,
            keepalive: None,
            hold: Hold::default(),
            clock: Clock::default(),
            rest: Rest::default(),
            rest_saved: 0,
            side_motion: SideMotion::default(),
            reports: 0,
            lost: 0,
            interval: 0,
            mouse_on: false,
            mouse: None,
            vseq: 0,
            off_left: 0,
            cursor: RumbleCursor::default(),
        }
    }
    fn right(&self) -> bool {
        self.pid == S2_PID_JOYCON_R
    }
    fn fail(&mut self, h: &Hub, why: &str) {
        note!("{}: {why}", kind(self.pid));
        h.cancel(self);
        if self.pad.is_null() {
            self.closed = true
        }
    }
    fn notify(&self, index: usize) {
        let ch = self.channels[index].0;
        if !ch.is_null() {
            unsafe {
                send!(self.peripheral.0, c"setNotifyValue:forCharacteristic:", bool => true, Id => ch; ())
            }
        }
    }
    fn write(&self, ch: Id, b: &[u8]) {
        unsafe {
            let v = send!(class(c"NSData"), c"dataWithBytes:length:", *const u8 => b.as_ptr(), usize => b.len(); Id);
            send!(self.peripheral.0, c"writeValue:forCharacteristic:type:", Id => v, Id => ch, isize => WRITE_WITHOUT_RESPONSE; ())
        }
    }
    fn channel(&self) -> Id {
        self.channels[if self.via_vc { VC } else { WR }].0
    }
    fn frame(&self, cmd: u8, sub: u8, b: &[u8]) {
        let mut data = [0; S2_VC_PREFIX + 8 + 255];
        let frame = if self.via_vc {
            s2_command_vc
        } else {
            s2_command
        };
        let n = frame(&mut data, cmd, sub, b);
        if n != 0 && !self.channel().is_null() {
            self.write(self.channel(), &data[..n])
        }
    }
    fn send(&mut self, cmd: u8, sub: u8, payload: &[u8], step: Step) {
        self.queue.push_back(Command {
            cmd,
            sub,
            payload: payload.into(),
            step,
        });
        self.pump();
    }
    fn pump(&mut self) {
        if self.closed || self.pending.is_some() || self.channel().is_null() {
            return;
        }
        if let Some(c) = self.queue.pop_front() {
            self.seq = self.seq.wrapping_add(1);
            after(2, self.id, Deadline::Command(self.seq));
            self.frame(c.cmd, c.sub, &c.payload);
            self.pending = Some(c);
        }
    }
    fn timeout(&mut self, h: &mut Hub) {
        let Some(c) = self.pending.take() else { return };
        if !self.via_vc && !self.replied && !self.channels[VC].0.is_null() && self.pid != S2_PID_PRO
        {
            note!(
                "{}: retrying command 0x{:02x} on the vibration + command channel",
                kind(self.pid),
                c.cmd
            );
            self.via_vc = true;
            self.queue.push_front(c);
            self.notify(SIDE);
        } else {
            note!("{}: command 0x{:02x} timed out", kind(self.pid), c.cmd);
            self.complete(h, c.step, &[]);
        }
        self.pump()
    }
    fn reply(&mut self, h: &mut Hub, bytes: &[u8]) {
        if !self
            .pending
            .as_ref()
            .is_some_and(|c| s2_reply_is(bytes, c.cmd))
        {
            return;
        }
        self.replied = true;
        let c = self.pending.take().unwrap();
        let data = if c.cmd == S2_CMD_MEMORY {
            let n = c.payload[0];
            if bytes.get(8) == Some(&n) {
                bytes
                    .get(S2_REPLY_DATA..S2_REPLY_DATA + n as usize)
                    .unwrap_or_default()
            } else {
                &[]
            }
        } else {
            bytes
        };
        self.complete(h, c.step, data);
        self.pump();
    }
    fn read(&mut self, n: u8, address: u32, step: Step) {
        self.send(
            S2_CMD_MEMORY,
            S2_SUB_MEMORY_READ,
            &s2_memory_payload(n, address),
            step,
        )
    }
    fn bond(&mut self, host: &Address, stage: u8) {
        let step = Step::Bond(stage);
        match stage {
            0 => self.send(
                S2_CMD_PAIR,
                S2_SUB_PAIR_HOST,
                &s2_pair_host_payload(host),
                step,
            ),
            1 | 2 => {
                let mut key = [0u8; 16];
                unsafe { arc4random_buf(key.as_mut_ptr().cast(), key.len()) }
                let sub = if stage == 1 {
                    S2_SUB_PAIR_KEY1
                } else {
                    S2_SUB_PAIR_KEY2
                };
                self.send(S2_CMD_PAIR, sub, &s2_pair_key_payload(&key), step);
            }
            _ => self.send(S2_CMD_PAIR, S2_SUB_PAIR_DONE, &[0], step),
        }
    }
    fn check_shipment(&mut self, stage: u8) {
        if !self.via_vc && matches!(self.mode, S2_ADV_PAIR | S2_ADV_WAKE) {
            self.read(S2_SHIPMENT_CHECK, S2_ADDR_SHIPMENT, Step::Shipment(stage))
        } else {
            self.seed_rest()
        }
    }
    fn defaults_key(&self) -> Id {
        let serial = String::from_utf8_lossy(&self.serial[..14]);
        ns(&CString::new(format!("sw2.gyroOffset.{serial}")).unwrap())
    }
    fn defaults() -> Id {
        unsafe { send!(class(c"NSUserDefaults"), c"standardUserDefaults"; Id) }
    }
    fn seed_rest(&mut self) {
        let kept =
            unsafe { send!(Self::defaults(), c"arrayForKey:", Id => self.defaults_key(); Id) };
        if unsafe { send!(kept, c"count"; usize) } == 3 {
            for (out, num) in self.rest.bias.iter_mut().zip(elements(kept)) {
                *out = unsafe { send!(num, c"floatValue"; f32) };
            }
            self.rest.have = 1;
            note!(
                "{}: restored gyro offset from an earlier session",
                kind(self.pid)
            );
            self.calibrate();
        } else {
            self.read(16, S2_ADDR_GYRO_CAL, Step::Gyro)
        }
    }
    fn save_rest(&self) {
        if self.serial[0] == 0 || self.rest.have == 0 {
            return;
        }
        unsafe {
            let numbers = self
                .rest
                .bias
                .map(|v| send!(class(c"NSNumber"), c"numberWithFloat:", f32 => v; Id));
            let values = send!(class(c"NSArray"), c"arrayWithObjects:count:", *const Id => numbers.as_ptr(), usize => 3; Id);
            send!(Self::defaults(), c"setObject:forKey:", Id => values, Id => self.defaults_key(); ())
        }
    }
    fn calibrate(&mut self) {
        if self.via_vc {
            note!(
                "{}: using typical stick calibration on the alternate channel",
                kind(self.pid)
            );
            self.features(false)
        } else {
            self.read(S2_STICK_BLOCK, S2_ADDR_STICK1, Step::Factory(0))
        }
    }
    fn feature_bytes(&self) -> [u8; 4] {
        [
            S2_FEATURES | if self.mouse_on { S2_FEATURE_MOUSE } else { 0 },
            0,
            0,
            0,
        ]
    }
    fn features(&mut self, update: bool) {
        if self.pid != S2_PID_PRO && unsafe { dm_joy_mouse_wanted() != 0 } {
            self.mouse_on = true
        }
        if !update || self.mouse_on {
            self.send(
                S2_CMD_FEATURE,
                S2_SUB_FEATURE_SET,
                &self.feature_bytes(),
                Step::Feature(update),
            );
        }
    }
    fn complete(&mut self, h: &mut Hub, step: Step, data: &[u8]) {
        let name = kind(self.pid);
        match step {
            Step::Identity => {
                let Some((S2_VENDOR_ID, pid, serial)) = s2_info_parse(data) else {
                    self.fail(h, "the controller did not answer the identity read");
                    return;
                };
                if pid != self.pid {
                    note!(
                        "advertised 0x{:04x} but identifies as 0x{pid:04x}",
                        self.pid
                    )
                }
                self.pid = pid;
                self.serial = serial;
                if pid != S2_PID_PRO {
                    self.colors = s2_info_colors(data);
                    if let Some(rgb) = self.colors {
                        note!("{}: colours {:02x?}", kind(pid), rgb)
                    }
                }
                if self.mode == S2_ADV_PAIR
                    && let Some(host) = h.cfg.host
                {
                    self.bond(&host, 0)
                } else {
                    self.check_shipment(0)
                }
            }
            Step::Bond(i) => {
                if !data.is_empty()
                    && i < 3
                    && let Some(host) = h.cfg.host
                {
                    self.bond(&host, i + 1);
                    return;
                }
                if data.is_empty() {
                    note!(
                        "{name}: pairing stopped at step {}, Sync needed again next time",
                        i + 1
                    )
                } else {
                    note!("{name} paired with this Mac")
                }
                self.check_shipment(0)
            }
            Step::Shipment(i) => {
                if (i == 0 && s2_shipment_active(data)) || (i == 1 && !s2_shipment_cleared(data)) {
                    let cmd = if i == 0 {
                        S2_CMD_INIT_07
                    } else {
                        S2_CMD_INIT_16
                    };
                    note!("{name}: factory shipping mode, sending BLE init 0x{cmd:02x}");
                    self.send(cmd, S2_SUB_INIT, &[], Step::Init(i + 1));
                } else {
                    if i != 0 {
                        if s2_shipment_cleared(data) {
                            note!("{name}: cleared factory shipping mode")
                        } else {
                            note!(
                                "{name}: factory shipping mode could not be cleared, button presses may not wake it"
                            )
                        }
                    }
                    self.seed_rest();
                }
            }
            Step::Init(i) => self.check_shipment(i),
            Step::Gyro => {
                if let Some(off) = s2_gyro_cal_parse(data)
                    && s2_gyro_cal_usable(self.pid)
                {
                    self.rest.have = 1;
                    self.rest.bias = off;
                    note!("{name}: factory gyro offset {off:.1?}");
                } else {
                    note!("{name}: learning gyro offset at rest")
                }
                self.calibrate();
            }
            Step::Factory(i) => {
                let addr = if i == 0 {
                    S2_ADDR_USER_STICK1
                } else {
                    S2_ADDR_USER_STICK2
                };
                self.read(11, addr, Step::User(i, data.into()))
            }
            Step::User(i, factory) => {
                let (cal, source) = s2_cal_from_flash(&factory, data);
                self.cal[i] = cal;
                let origin = match source {
                    2 => "user",
                    1 => "factory",
                    _ => "typical values",
                };
                let zone = if s2_cal_dead_own(&cal) > 0. {
                    "its own"
                } else {
                    "the default"
                };
                note!(
                    "{name}: stick {i} calibration from {origin}, dead zone {:.1} % ({zone})",
                    s2_cal_dead_share(&cal) * 100.
                );
                if self.pid == S2_PID_PRO && i == 0 {
                    self.read(S2_STICK_BLOCK, S2_ADDR_STICK2, Step::Factory(1))
                } else {
                    self.features(false)
                }
            }
            Step::Feature(update) => self.send(
                S2_CMD_FEATURE,
                S2_SUB_FEATURE_ENABLE,
                &self.feature_bytes(),
                Step::Enable(update),
            ),
            Step::Enable(true) => {
                note!(
                    "{name}: mouse sensor {}",
                    if data.is_empty() {
                        "not turned on (no answer)"
                    } else {
                        "on"
                    }
                )
            }
            Step::Enable(false) if data.is_empty() => {
                self.fail(h, "enabling the features was refused")
            }
            Step::Enable(false) => self.attach(h),
            Step::Led => {}
        }
    }

    fn led(&self, cfg: &Config) -> [u8; 4] {
        [LED_PATTERN[cfg.shown(self.pad, self.pid)], 0, 0, 0]
    }
    fn set_led(&mut self, cfg: &Config) {
        self.send(S2_CMD_LEDS, S2_SUB_LEDS_SET, &self.led(cfg), Step::Led)
    }
    fn sync_player(&mut self, cfg: &Config) {
        let pl = cfg.player(self.pad);
        if pl != self.player {
            self.player = pl;
            self.cursor = RumbleCursor::default();
            if pl >= 0 {
                cfg.sync(self.pad);
                self.set_led(cfg)
            }
        }
    }
    fn attach(&mut self, h: &mut Hub) {
        let cfg = h.cfg;
        let pad = pad_for(self.pid);
        let st = unsafe { &mut (*pad).st };
        let fresh = empty(st);
        *dev(st, self.pid) = Dev {
            have: 1,
            pid: self.pid,
            cal: self.cal,
            colored: i32::from(self.colors.is_some()),
            rgb: self.colors.unwrap_or_default(),
            ..Dev::default()
        };
        self.pad = pad;
        if h.rumble.is_none() {
            h.stats = Stats::default();
            h.rumble = Some(Timer::start(15_000_000, 1_000_000, h.id, rumble_tick));
        }
        if fresh {
            if !cfg.attach(pad) {
                self.fail(h, "all players are taken");
                return;
            }
        } else {
            cfg.read(pad)
        }
        cfg.sync(pad);
        self.player = cfg.player(pad);
        let joined = if fresh {
            ""
        } else {
            " (joined the Joy-Con already there)"
        };
        if self.player < 0 {
            note!(
                "{} connected: a player once a button is pressed{joined}",
                kind(self.pid)
            )
        } else {
            note!(
                "{} connected: player {}{joined}",
                kind(self.pid),
                self.player + 1
            )
        }
        self.set_led(&cfg);
        if !self.via_vc {
            self.notify(INPUT)
        }
        self.keepalive = Some(Timer::start(SECOND, SECOND / 10, self.id, keepalive));
    }
    fn teardown(&mut self, cfg: &Config) {
        self.keepalive = None;
        unsafe { send!(self.peripheral.0, c"setDelegate:", Id => NIL; ()) }
        let p = std::mem::replace(&mut self.pad, null_mut());
        if !p.is_null() {
            let pl = cfg.player(p);
            unsafe { *dev(&mut (*p).st, self.pid) = std::mem::zeroed() }
            if pl >= 0 {
                unsafe { dm_motion_clear_hid(pl) }
            }
            if self.pid != S2_PID_PRO {
                cfg.release(pl, i32::from(self.right()))
            }
            if empty(unsafe { &(*p).st }) {
                if pl >= 0 && cfg.joy {
                    unsafe { dm_joy_attach(pl, 0) }
                }
                cfg.remove(p, true)
            } else {
                cfg.sync(p);
                cfg.read(p)
            }
        }
        self.save_rest();
    }
    fn vibrate(&mut self, cfg: &Config, stats: &mut Stats) {
        let ch = self.channels[VIB].0;
        if self.pad.is_null() || ch.is_null() {
            return;
        }
        let pl = cfg.player(self.pad);
        let mut a = [Haptic::default(); 3];
        let mut b = a;
        let mut on = false;
        if (0..8).contains(&pl) {
            let st = unsafe { &(*self.pad).st };
            let d = match self.pid {
                S2_PID_PRO => &st.pro,
                S2_PID_JOYCON_L => &st.left,
                _ => &st.right,
            };
            let motors = s2_rumble_motors(st, d);
            s2_rumble_resync(&mut self.cursor, now(), 5_000_000);
            for i in 0..3 {
                s2_rumble_slot(
                    &HISTORY.lock().unwrap()[pl as usize],
                    &mut self.cursor,
                    motors,
                );
                (a[i], b[i]) = s2_rumble_pick(st, d, self.cursor.now);
                s2_rumble_limit(&mut a[i]);
                s2_rumble_limit(&mut b[i]);
                on |= s2_haptic_on(&a[i]) || s2_haptic_on(&b[i]);
            }
        } else {
            self.cursor = RumbleCursor::default()
        }
        if on {
            self.off_left = 3
        } else if self.off_left > 0 {
            self.off_left -= 1
        } else {
            return;
        }
        let packet = s2_rumble_packet3(&a, &b, self.vseq);
        self.vseq = self.vseq.wrapping_add(1);
        if !unsafe { send!(self.peripheral.0, c"canSendWriteWithoutResponse"; bool) } {
            stats.busy += 1
        }
        stats.sent += 1;
        self.write(ch, &packet)
    }
    fn report(&mut self, h: &mut Hub, b: &[u8]) {
        if self.pad.is_null() {
            return;
        }
        let Some(r) = s2_report_parse(b) else { return };
        let cfg = h.cfg;
        unsafe { dev(&mut (*self.pad).st, self.pid).r = r }
        self.reports += 1;
        let (t, lost) = s2_clock_sample(&mut self.clock, r.clock_ms, now());
        self.lost += u64::from(lost);
        let rate = s2_clock_reports(&self.clock, 1000);
        if self.clock.iv != 0 {
            let iv = s2_clock_interval(&self.clock);
            if iv.abs_diff(self.interval) > 2 {
                self.interval = iv;
                note!(
                    "{}: a report every {iv} ms ({} a second)",
                    kind(self.pid),
                    1000 / iv
                );
            }
            let was = self.rest.bias;
            let had = self.rest.have;
            self.rest.need = rate as i32;
            s2_rest_update(&mut self.rest, &r.raw);
            if self.rest.have != 0
                && (had == 0 || was != self.rest.bias)
                && t.wrapping_sub(self.rest_saved) > 30 * SECOND
            {
                self.save_rest();
                self.rest_saved = t;
            }
        }
        if cfg.verbose && (self.reports - 1).is_multiple_of(rate as u64) {
            note!(
                "{}: clock {} ms, {} reports lost so far; buttons 0x{:08x} sticks {},{} {},{} motion {:?} battery {} mV mouse {},{} {},{}; {} bytes, 0x18..0x2f {:02x?} | {:02x?}",
                kind(self.pid),
                r.clock_ms,
                self.lost,
                r.buttons,
                r.lx,
                r.ly,
                r.rx,
                r.ry,
                r.raw,
                r.battery_mv,
                r.mouse_x,
                r.mouse_y,
                r.mouse_q,
                r.mouse_s,
                b.len(),
                &b[24..48],
                &b[60..]
            );
        }
        self.sync_player(&cfg);
        cfg.read(self.pad);
        let pl = cfg.player(self.pad);
        let blocked = !ACTIVE.get() || cfg.front.blocked.is_some_and(|f| unsafe { f() != 0 });
        self.sync_player(&cfg);
        if pl < 0 {
            return;
        }
        let st = unsafe { &(*self.pad).st };
        let d = match self.pid {
            S2_PID_PRO => &st.pro,
            S2_PID_JOYCON_L => &st.left,
            _ => &st.right,
        };
        let bias = (self.rest.have != 0).then_some(&self.rest.bias);
        if !blocked
            && cfg.motion
            && s2_pad_motion_dev(st, cfg.right).is_some_and(|sensor| ptr::eq(sensor, d))
        {
            let map = cfg.map.unwrap_or_else(|| s2_pad_map(st, d));
            let (acc, rot) = s2_motion(&r.raw, &map, bias, cfg.gyro);
            unsafe { dm_motion_set_hid(pl, acc.as_ptr(), rot.as_ptr(), t) }
        }
        if self.pid == S2_PID_PRO || !cfg.joy {
            return;
        }
        let right = self.right();
        let side = i32::from(right);
        let seen = self.mouse_on && s2_mouse_present(&r);
        if !blocked {
            let [x, y] = s2_joy_stick(d, right);
            let buttons = s2_joy_buttons(r.buttons, right);
            let mapped = if cfg.front.padmap.is_null() {
                buttons & !(3 << 61)
            } else {
                unsafe { pad_map_apply_back(cfg.front.padmap, buttons) }
            };
            unsafe { dm_joy_set(pl, side, mapped, x, y) }
            if cfg.motion {
                let (acc, rot) = s2_motion(&r.raw, &cfg.map.unwrap_or(MAP_PAIR), bias, cfg.gyro);
                unsafe { dm_motion_set_joy(pl, side, acc.as_ptr(), rot.as_ptr(), t) }
            }
            if seen {
                let on = s2_mouse_on_surface(&r);
                let (dx, dy) = self.mouse.filter(|_| on).map_or((0, 0), |(x, y)| {
                    (s2_mouse_delta(r.mouse_x, x), s2_mouse_delta(r.mouse_y, y))
                });
                unsafe { dm_joy_mouse(pl, side, dx, dy, if on { 3 } else { 1 }) }
            }
        }
        self.mouse = seen.then_some((r.mouse_x, r.mouse_y));
        self.gesture(h, r.buttons);
    }
    fn gesture(&mut self, h: &mut Hub, buttons: u32) {
        let gesture = s2_gesture(buttons, self.right(), paired(unsafe { &(*self.pad).st }));
        if !s2_hold_update(&mut self.hold, gesture, now()) || self.hold.done != 0 {
            return;
        }
        let cfg = &h.cfg;
        if gesture == S2_GESTURE_SPLIT {
            self.hold.done = 1;
            self.split(cfg);
            return;
        }
        for o in &mut h.sessions {
            if o.pad.is_null() || o.pid == self.pid || o.pid == S2_PID_PRO {
                continue;
            }
            let st = unsafe { &(*o.pad).st };
            if st.left.have == st.right.have
                || o.hold.kind != S2_GESTURE_JOIN
                || o.hold.done != 0
                || now().wrapping_sub(o.hold.since) < S2_GESTURE_NS
            {
                continue;
            }
            self.hold.done = 1;
            o.hold.done = 1;
            if cfg.player(self.pad) > cfg.player(o.pad) {
                self.join(cfg, o)
            } else {
                o.join(cfg, self)
            }
            break;
        }
    }
    fn transfer(&self, to: *mut Pad) {
        unsafe {
            std::mem::swap(
                dev(&mut (*to).st, self.pid),
                dev(&mut (*self.pad).st, self.pid),
            );
        }
    }
    fn split(&mut self, cfg: &Config) {
        let old = self.pad;
        let was = cfg.player(old);
        let p = new_pad(self.pid, true);
        unsafe { (*old).alone = 1 }
        self.transfer(p);
        cfg.release(was, self.right() as i32);
        cfg.sync(old);
        cfg.read(old);
        link(p);
        self.pad = p;
        if !cfg.attach(p) {
            note!(
                "{}: no free player to play alone, it stays in the pair",
                kind(self.pid)
            );
            self.transfer(old);
            self.pad = old;
            unsafe { (*old).alone = 0 }
            cfg.remove(p, false);
            cfg.sync(old);
            return;
        }
        cfg.sync(p);
        self.player = cfg.player(p);
        cfg.read(p);
        self.sync_player(cfg);
        note!(
            "{} plays alone (SL + SR held); the other Joy-Con stays player {}",
            kind(self.pid),
            was + 1
        );
        self.set_led(cfg);
    }
    fn join(&mut self, cfg: &Config, stay: &Session) {
        let old = self.pad;
        let was = cfg.player(old);
        self.transfer(stay.pad);
        cfg.release(was, self.right() as i32);
        if was >= 0 {
            unsafe {
                dm_motion_clear_hid(was);
                if cfg.joy {
                    dm_joy_attach(was, 0)
                }
            }
        }
        cfg.remove(old, true);
        self.pad = stay.pad;
        unsafe { (*self.pad).alone = 0 }
        cfg.sync(self.pad);
        cfg.read(self.pad);
        note!(
            "{} and {} play as one pair now: player {} (L + R held)",
            kind(stay.pid),
            kind(self.pid),
            cfg.player(self.pad) + 1
        );
        self.set_led(cfg);
    }
}
unsafe extern "C" fn keepalive(ctx: Id) {
    with_hub(|h| {
        h.visit(
            |s| s.id == ctx as usize,
            |s, h| {
                s.frame(S2_CMD_LEDS, S2_SUB_LEDS_SET, &s.led(&h.cfg));
                if !s.mouse_on {
                    s.features(true)
                }
            },
        )
    })
}
unsafe extern "C" fn rumble_tick(ctx: Id) {
    with_hub(|h| {
        if h.id != ctx as usize || h.rumble.is_none() {
            return;
        }
        let t = now();
        let s = &mut h.stats;
        if s.last != 0 {
            s.maxgap = s.maxgap.max(t.wrapping_sub(s.last))
        }
        s.last = t;
        s.ticks += 1;
        for session in &mut h.sessions {
            session.vibrate(&h.cfg, s)
        }
        if s.start == 0 {
            s.start = t
        }
        if t.wrapping_sub(s.start) >= SECOND {
            if h.cfg.verbose && s.sent != 0 {
                note!(
                    "rumble: {} ticks (longest gap {:.1} ms), {} packets, {} while Bluetooth was not ready",
                    s.ticks,
                    s.maxgap as f64 / 1e6,
                    s.sent,
                    s.busy
                );
            }
            *s = Stats {
                start: t,
                last: t,
                ..Stats::default()
            }
        }
    })
}

#[derive(Default)]
struct Attempt {
    last: Option<u64>,
    told: bool,
}
struct Hub {
    id: usize,
    central: Owned,
    delegate: Owned,
    delegate_class: Id,
    cfg: Config,
    asked: bool,
    attempts: HashMap<Identifier, Attempt>,
    sessions: Vec<Session>,
    rumble: Option<Timer>,
    stats: Stats,
}
impl Hub {
    // A callback can change other sessions (pair/split) or close its own.
    // Remove that one from the list until it has finished processing.
    fn visit(&mut self, find: impl Fn(&Session) -> bool, f: impl FnOnce(&mut Session, &mut Self)) {
        let Some(index) = self.sessions.iter().position(find) else {
            return;
        };
        let mut s = self.sessions.remove(index);
        f(&mut s, self);
        if s.closed {
            s.teardown(&self.cfg);
            if self.sessions.iter().all(|o| o.pad.is_null()) {
                self.rumble = None
            }
        } else {
            self.sessions.insert(index, s)
        }
    }
    fn cancel(&self, s: &Session) {
        unsafe { send!(self.central.0, c"cancelPeripheralConnection:", Id => s.peripheral.0; ()) }
    }
    fn scan(&self) {
        unsafe {
            let opts = option(CBCentralManagerScanOptionAllowDuplicatesKey);
            send!(self.central.0, c"scanForPeripheralsWithServices:options:", Id => NIL, Id => opts; ())
        }
        log(
            "Switch 2 controllers: press a button on a paired one; to pair one, hold its Sync button until the player lights sweep",
        )
    }
    fn discover(&mut self, p: Id, d: &[u8], rssi: Id) {
        if d.len() < 18 || s2_u16(d) != S2_COMPANY_ID {
            return;
        }
        let Some(ad) = s2_advert_parse(&d[2..]) else {
            return;
        };
        let uuid = identifier(p);
        if self.sessions.iter().any(|s| s.uuid == uuid) {
            return;
        }
        let mode = s2_advert_use(&ad, self.cfg.host.as_ref());
        let a = self.attempts.entry(uuid).or_default();
        let name = kind(ad.pid);
        if mode == S2_ADV_IGNORE {
            if !a.told {
                note!(
                    "a {name} woke for another host: left alone (hold its Sync button to pair it with this Mac)"
                );
                a.told = true
            }
            return;
        }
        let t = now();
        if a.last.is_some_and(|v| t.wrapping_sub(v) < 3 * SECOND) {
            return;
        }
        a.last = Some(t);
        if mode == S2_ADV_TAKE && !a.told {
            note!(
                "this host's Bluetooth address is not known: the {name} is used without pairing, and needs Sync again next time"
            );
            a.told = true
        }
        let session = Session::new(p, uuid, ad.pid, mode, self.delegate_class);
        let id = session.id;
        self.sessions.push(session);
        let level = unsafe { send!(rssi, c"intValue"; i32) };
        note!(
            "{}: {name} (rssi {level}), connecting",
            if mode == S2_ADV_WAKE {
                "woke"
            } else {
                "pairing"
            }
        );
        let opts = option(ns(c"kCBConnectOptionRequiresLowLatency"));
        unsafe { send!(self.central.0, c"connectPeripheral:options:", Id => p, Id => opts; ()) }
        after(10, id, Deadline::Connect)
    }
    fn stop(mut self) {
        self.rumble = None;
        unsafe {
            send!(self.central.0, c"stopScan"; ());
            send!(self.central.0, c"setDelegate:", Id => NIL; ())
        }
        for mut s in std::mem::take(&mut self.sessions) {
            unsafe { send!(s.peripheral.0, c"setDelegate:", Id => NIL; ()) }
            self.cancel(&s);
            s.teardown(&self.cfg);
        }
        while !PADS.get().is_null() {
            self.cfg.remove(PADS.get(), true)
        }
        SETTINGS.set(None);
        ACTIVE.set(true);
    }
}
fn with_hub(f: impl FnOnce(&mut Hub)) {
    HUB.with(|slot| {
        if let Ok(mut h) = slot.try_borrow_mut()
            && let Some(hub) = h.as_mut()
            && RUNNING.load(Ordering::Acquire)
        {
            f(hub);
            // A front callback can request immediate teardown. Finish the
            // callback before detaching pads it is still inspecting.
            if !RUNNING.load(Ordering::Acquire)
                && let Some(hub) = h.take()
            {
                hub.stop();
            }
        }
    })
}
fn central(delegate: Id, c: Id, f: impl FnOnce(&mut Hub)) {
    with_hub(|h| {
        if h.delegate.0 == delegate && h.central.0 == c {
            f(h)
        }
    })
}
fn peripheral(delegate: Id, p: Id, f: impl FnOnce(&mut Session, &mut Hub)) {
    with_hub(|h| h.visit(|s| s.delegate.0 == delegate && s.peripheral.0 == p, f))
}
// Resolve the Mac's address on a utility queue only after authorization.
// No retained Objective-C pointers cross queues or outlive the host session.
unsafe extern "C" fn lookup_host(ctx: Id) {
    unsafe {
        let host = send!((&raw const HOST_CONTROLLER).cast_mut().cast(), c"defaultController"; Id);
        let addr = send!(host, c"addressAsString"; Id);
        let text = send!(addr, c"UTF8String"; Text);
        let result = Box::new((ctx as usize, parse_address(text, false)));
        dispatch_async_f(main_queue(), Box::into_raw(result).cast(), host_ready);
    }
}
unsafe extern "C" fn host_ready(ctx: Id) {
    let (id, host) = *unsafe { Box::from_raw(ctx.cast::<(usize, Option<Address>)>()) };
    with_hub(|h| {
        if h.id != id {
            return;
        }
        h.cfg.host = host;
        if host.is_none() {
            log(
                "this Mac's Bluetooth address could not be read: controllers are used without pairing (DM_SW2_HOST=aa:bb:cc:dd:ee:ff names it)",
            )
        }
        if unsafe { send!(h.central.0, c"state"; isize) } == POWERED_ON {
            h.scan()
        }
    })
}
unsafe extern "C" fn state_changed(d: Id, _: Id, c: Id) {
    central(d, c, |h| match unsafe { send!(c, c"state"; isize) } {
        POWERED_ON if h.cfg.host.is_none() && !h.asked => {
            h.asked = true;
            unsafe { dispatch_async_f(dispatch_get_global_queue(0x11, 0), h.id as Id, lookup_host) }
        }
        POWERED_ON => h.scan(),
        3 => log(
            "Bluetooth is not allowed for this app (System Settings > Privacy & Security > Bluetooth)",
        ),
        4 => log("Bluetooth is off"),
        _ => {}
    })
}
unsafe extern "C" fn discovered(d: Id, _: Id, c: Id, p: Id, ad: Id, rssi: Id) {
    central(d, c, |h| {
        let data = unsafe {
            send!(ad, c"objectForKey:", Id => CBAdvertisementDataManufacturerDataKey; Id)
        };
        with_bytes(data, |b| h.discover(p, b, rssi))
    })
}
unsafe extern "C" fn connected(d: Id, _: Id, c: Id, p: Id) {
    central(d, c, |h| {
        h.visit(
            |s| s.peripheral.0 == p,
            |s, _| {
                unsafe { send!(p, c"discoverServices:", Id => NIL; ()) }
                after(20, s.id, Deadline::Handshake);
            },
        )
    })
}
unsafe extern "C" fn connect_failed(d: Id, _: Id, c: Id, p: Id, e: Id) {
    central(d, c, |h| {
        note!("connect failed: {}", description(e));
        h.visit(|s| s.peripheral.0 == p, |s, _| s.closed = true)
    })
}
unsafe extern "C" fn disconnected(d: Id, _: Id, c: Id, p: Id, e: Id) {
    central(d, c, |h| {
        h.visit(
            |s| s.peripheral.0 == p,
            |s, _| {
                let why = if e.is_null() {
                    String::new()
                } else {
                    format!(": {}", description(e))
                };
                note!("{} disconnected{why}", kind(s.pid));
                s.closed = true
            },
        )
    })
}
unsafe extern "C" fn services(d: Id, _: Id, p: Id, e: Id) {
    peripheral(d, p, |s, h| {
        if !e.is_null() {
            s.fail(h, &format!("service discovery: {}", description(e)));
            return;
        }
        for service in elements(unsafe { send!(p, c"services"; Id) }) {
            unsafe {
                send!(p, c"discoverCharacteristics:forService:", Id => NIL, Id => service; ())
            }
        }
    })
}
unsafe extern "C" fn characteristics(d: Id, _: Id, p: Id, service: Id, e: Id) {
    peripheral(d, p, |s, h| {
        if !e.is_null() {
            s.fail(h, &format!("characteristic discovery: {}", description(e)));
            return;
        }
        for ch in elements(unsafe { send!(service, c"characteristics"; Id) }) {
            unsafe {
                let uuid = send!(ch, c"UUID"; Id);
                let name = send!(uuid, c"UUIDString"; Id);
                let raw = send!(name, c"UTF8String"; Text);
                if raw.is_null() {
                    continue;
                }
                let value = CStr::from_ptr(raw).to_bytes();
                if let Some(&(_, index)) = CHANNELS
                    .iter()
                    .find(|(v, _)| value.eq_ignore_ascii_case(v.as_bytes()))
                {
                    s.channels[index] = Owned(objc_retain(ch))
                }
            }
        }
        if s.pad.is_null()
            && [WR, RESPONSE, INPUT]
                .iter()
                .all(|&i| !s.channels[i].0.is_null())
        {
            s.notify(RESPONSE)
        }
    })
}
unsafe extern "C" fn notified(d: Id, _: Id, p: Id, ch: Id, e: Id) {
    peripheral(d, p, |s, h| {
        if !e.is_null() {
            s.fail(h, &format!("notifications: {}", description(e)));
            return;
        }
        if ch == s.channels[RESPONSE].0 && s.pad.is_null() {
            s.read(64, S2_ADDR_INFO, Step::Identity)
        }
    })
}
unsafe extern "C" fn updated(d: Id, _: Id, p: Id, ch: Id, e: Id) {
    if !e.is_null() {
        return;
    }
    peripheral(d, p, |s, h| {
        let data = unsafe { send!(ch, c"value"; Id) };
        with_bytes(data, |b| {
            if ch == s.channels[INPUT].0 {
                if !s.via_vc {
                    s.report(h, b)
                }
            } else if ch == s.channels[SIDE].0 {
                if s.via_vc
                    && s.pid != S2_PID_PRO
                    && let Some(common) = s2_side_to_common(
                        b,
                        s.right(),
                        (now() / 1_000_000) as u32,
                        h.cfg.gyro,
                        &mut s.side_motion,
                    )
                {
                    s.report(h, &common)
                }
            } else if ch == s.channels[RESPONSE].0 {
                s.reply(h, b)
            }
        })
    })
}
unsafe extern "C" fn invalidated(d: Id, _: Id, p: Id, _: Id) {
    peripheral(d, p, |s, h| s.fail(h, "the controller reset the link"))
}
// Both protocols have only object arguments and void return values here.
// Each peripheral receives a distinct instance, including after reconnect.
fn delegate_class() -> Id {
    unsafe {
        let name = c"FeoSwitch2Delegate";
        let prior = class(name);
        if !prior.is_null() {
            return prior;
        }
        let cls = objc_allocateClassPair(class(c"NSObject"), name.as_ptr(), 0);
        for proto in [c"CBCentralManagerDelegate", c"CBPeripheralDelegate"] {
            let p = objc_getProtocol(proto.as_ptr());
            if !p.is_null() {
                class_addProtocol(cls, p);
            }
        }
        let add = |sel: &CStr, imp: *const c_void, types: &CStr| {
            assert!(class_addMethod(
                cls,
                sel_registerName(sel.as_ptr()),
                imp,
                types.as_ptr()
            ));
        };
        add(
            c"centralManagerDidUpdateState:",
            state_changed as _,
            c"v@:@",
        );
        add(
            c"centralManager:didDiscoverPeripheral:advertisementData:RSSI:",
            discovered as _,
            c"v@:@@@@",
        );
        add(
            c"centralManager:didConnectPeripheral:",
            connected as _,
            c"v@:@@",
        );
        add(
            c"centralManager:didFailToConnectPeripheral:error:",
            connect_failed as _,
            c"v@:@@@",
        );
        add(
            c"centralManager:didDisconnectPeripheral:error:",
            disconnected as _,
            c"v@:@@@",
        );
        add(c"peripheral:didDiscoverServices:", services as _, c"v@:@@");
        add(
            c"peripheral:didDiscoverCharacteristicsForService:error:",
            characteristics as _,
            c"v@:@@@",
        );
        add(
            c"peripheral:didUpdateNotificationStateForCharacteristic:error:",
            notified as _,
            c"v@:@@@",
        );
        add(
            c"peripheral:didUpdateValueForCharacteristic:error:",
            updated as _,
            c"v@:@@@",
        );
        add(c"peripheral:didModifyServices:", invalidated as _, c"v@:@@");
        objc_registerClassPair(cls);
        cls
    }
}
unsafe extern "C" fn stop_on_main(_: Id) {
    HUB.with(|slot| {
        if let Ok(mut current) = slot.try_borrow_mut()
            && let Some(h) = current.take()
        {
            h.stop()
        }
    });
    ACTIVE.set(true);
    HISTORY.lock().unwrap().fill(RumbleLog::default());
}
#[unsafe(no_mangle)]
pub extern "C" fn dm_switch2_teardown() {
    let running = RUNNING.swap(false, Ordering::AcqRel);
    if unsafe { send!(class(c"NSThread"), c"isMainThread"; bool) } {
        unsafe { stop_on_main(NIL) }
    } else if running {
        unsafe { dispatch_sync_f(main_queue(), NIL, stop_on_main) }
    } else {
        HISTORY.lock().unwrap().fill(RumbleLog::default())
    }
}
/// # Safety
/// Called on the main queue with the controller registry's callback table.
/// The callbacks and any button map must remain valid through teardown.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_switch2_start(front: *const Front) -> i32 {
    if !flag("DM_SW2", false) || front.is_null() {
        return 0;
    }
    let bundle = unsafe { send!(class(c"NSBundle"), c"mainBundle"; Id) };
    if unsafe {
        send!(bundle, c"objectForInfoDictionaryKey:", Id => ns(c"NSBluetoothAlwaysUsageDescription"); Id)
    }
    .is_null()
    {
        log(
            "Switch 2 controllers are off: this app's Info.plist has no NSBluetoothAlwaysUsageDescription",
        );
        return 0;
    }
    if RUNNING.load(Ordering::Acquire) {
        dm_switch2_teardown()
    }
    let cfg = Config::load(unsafe { *front });
    let delegate_class = delegate_class();
    let delegate = unsafe { Owned(send!(delegate_class, c"new"; Id)) };
    let central = unsafe {
        let alloc = send!(class(c"CBCentralManager"), c"alloc"; Id);
        Owned(
            send!(alloc, c"initWithDelegate:queue:options:", Id => delegate.0, Id => NIL, Id => NIL; Id),
        )
    };
    if central.0.is_null() {
        return 0;
    }
    SETTINGS.set(Some(cfg));
    HUB.with(|slot| {
        *slot.borrow_mut() = Some(Hub {
            id: token(),
            central,
            delegate,
            delegate_class,
            cfg,
            asked: false,
            attempts: HashMap::new(),
            sessions: Vec::new(),
            rumble: None,
            stats: Stats::default(),
        })
    });
    RUNNING.store(true, Ordering::Release);
    1
}
