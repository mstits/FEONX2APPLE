// SPDX-License-Identifier: MIT
//! Foundation-only Switch 2 transport fixture. Both transports run these same
//! sessions on the main thread. Devices and queued work live for one trial.
//! The pinned transport also supplies the static class metadata for the doubles.
#[cfg(not(reference))]
#[path = "../input.rs"]
mod input;
#[cfg(not(reference))]
#[path = "../mapping.rs"]
mod mapping;
#[path = "../metal_library.rs"]
mod metal_library;
#[cfg(not(reference))]
#[path = "../pad_switch2_apple.rs"]
mod pad_switch2_apple;
#[path = "../switch2_proto.rs"]
pub mod switch2_proto;

use metal_library::{Id, objc_getClass, objc_msgSend, sel_registerName, send, string};
use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::{CStr, CString, c_char, c_void},
    fmt, mem,
    ptr::{null, null_mut},
    rc::Rc,
    slice,
};
use switch2_proto::*;

const NIL: Id = null_mut();
const SECOND: u64 = 1_000_000_000;
type Handler = unsafe extern "C" fn(Id);
type Text = *const c_char;

unsafe extern "C" {
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    fn objc_autorelease(object: Id) -> Id;
    fn objc_release(object: Id);
    fn objc_allocateClassPair(base: Id, name: Text, extra: usize) -> Id;
    fn objc_registerClassPair(class: Id);
    fn object_getClass(object: Id) -> Id;
    fn class_addMethod(class: Id, selector: Id, imp: *const c_void, types: Text) -> bool;
    fn class_getInstanceMethod(class: Id, selector: Id) -> Id;
    fn method_setImplementation(method: Id, imp: *const c_void) -> Id;
    fn objc_initWeak(slot: *mut Id, value: Id) -> Id;
    fn objc_storeWeak(slot: *mut Id, value: Id) -> Id;
    fn objc_loadWeak(slot: *mut Id) -> Id;
    fn objc_destroyWeak(slot: *mut Id);
    fn _Block_copy(block: Id) -> Id;
    fn _Block_release(block: Id);

    fn dm_switch2_start(front: *const Front) -> i32;
    fn dm_switch2_teardown();
    fn dm_switch2_active(on: i32);
    fn dm_switch2_pads() -> *mut Pad;
    fn dm_switch2_rumble(state: *const Haptics);
    fn test_pad_input(state: *const PadState, buttons: *mut u64, stick: *mut i32) -> i32;
}

fn class(name: &CStr) -> Id {
    let cls = unsafe { objc_getClass(name.as_ptr()) };
    assert!(!cls.is_null(), "{name:?}");
    cls
}

fn object(name: &CStr) -> Id {
    unsafe { objc_autorelease(send!(class(name), c"new"; Id)) }
}

fn ns(text: &CStr) -> Id {
    unsafe { string(text) }
}

fn data(bytes: &[u8]) -> Id {
    unsafe {
        send!(class(c"NSData"), c"dataWithBytes:length:", *const u8 => bytes.as_ptr(), usize => bytes.len(); Id)
    }
}

fn array(objects: &[Id]) -> Id {
    unsafe {
        send!(class(c"NSArray"), c"arrayWithObjects:count:", *const Id => objects.as_ptr(), usize => objects.len(); Id)
    }
}

fn number(value: i32) -> Id {
    unsafe { send!(class(c"NSNumber"), c"numberWithInt:", i32 => value; Id) }
}

// The runtime tracks the address of a weak slot. Keep it stable as devices
// move in the map, and let the transport own its delegates.
struct Weak(Box<Id>);
impl Default for Weak {
    fn default() -> Self {
        let mut slot = Box::new(NIL);
        unsafe { objc_initWeak(&mut *slot, NIL) };
        Self(slot)
    }
}
impl Weak {
    fn set(&mut self, value: Id) {
        unsafe { objc_storeWeak(&mut *self.0, value) };
    }
    fn get(&mut self) -> Id {
        unsafe { objc_loadWeak(&mut *self.0) }
    }
}
impl Drop for Weak {
    fn drop(&mut self) {
        unsafe { objc_destroyWeak(&mut *self.0) };
    }
}

#[derive(Default)]
struct Session {
    trial: u32,
    tick: u64,
    usage: bool,
    blocked: bool,
    wanted: bool,
    storage: Id,
    manager: Weak,
    central_state: isize,
    delegate: Weak,
    players: [*mut Pad; 2],
    devices: HashMap<Id, Device>,
    services: HashMap<Id, Id>,
    channels: HashMap<Id, Channel>,
    timers: Vec<Timer>,
    delayed: Vec<Action>,
    commands: Vec<Action>,
}

thread_local! {
    static SESSION: RefCell<Session> = RefCell::default();
}

fn session<T>(f: impl FnOnce(&mut Session) -> T) -> T {
    SESSION.with_borrow_mut(f)
}

fn trial() -> u32 {
    session(|s| s.trial)
}

// Interpose only the executable's timer calls. The pinned transport supplies
// Objective-C blocks and the Rust transport supplies functions with contexts.
#[repr(C)]
struct BlockHeader {
    isa: Id,
    flags: i32,
    reserved: i32,
    invoke: Handler,
}

enum Action {
    Block(Id),
    Function(Handler, Id),
}

impl Action {
    fn copy(block: Id) -> Self {
        Self::Block(unsafe { _Block_copy(block) })
    }

    fn run(&self) {
        unsafe {
            match *self {
                Self::Block(b) => ((*b.cast::<BlockHeader>()).invoke)(b),
                Self::Function(f, context) => f(context),
            }
        }
    }
}

impl Drop for Action {
    fn drop(&mut self) {
        if let Self::Block(b) = self {
            unsafe { _Block_release(*b) };
        }
    }
}

#[derive(Default)]
struct Timer {
    source: Id,
    context: Id,
    period: u64,
    action: Option<Rc<Action>>,
    active: bool,
}

fn timer(id: Id, update: impl FnOnce(&mut Timer)) {
    session(|s| update(s.timers.iter_mut().find(|t| t.source == id).unwrap()));
}

#[unsafe(no_mangle)]
extern "C" fn dispatch_source_create(kind: *const u8, handle: usize, mask: usize, queue: Id) -> Id {
    assert!(!kind.is_null() && handle == 0 && mask == 0 && !queue.is_null());
    // Return +1 for ARC, or for explicit release by the Rust transport.
    let source = unsafe { send!(class(c"NSObject"), c"new"; Id) };
    session(|s| {
        s.timers.push(Timer {
            source,
            ..Timer::default()
        })
    });
    source
}

#[unsafe(no_mangle)]
extern "C" fn dispatch_source_set_timer(id: Id, start: u64, interval: u64, leeway: u64) {
    assert!(start != 0 && leeway != 0);
    timer(id, |t| t.period = interval);
}

#[unsafe(no_mangle)]
extern "C" fn dispatch_set_context(id: Id, ctx: Id) {
    timer(id, |t| t.context = ctx);
}

#[unsafe(no_mangle)]
extern "C" fn dispatch_source_set_event_handler_f(id: Id, f: Handler) {
    timer(id, |t| {
        t.action = Some(Rc::new(Action::Function(f, t.context)))
    });
}

#[unsafe(no_mangle)]
extern "C" fn dispatch_source_set_event_handler(id: Id, block: Id) {
    timer(id, |t| t.action = Some(Rc::new(Action::copy(block))));
}

#[unsafe(no_mangle)]
extern "C" fn dispatch_resume(id: Id) {
    timer(id, |t| t.active = true);
}

#[unsafe(no_mangle)]
extern "C" fn dispatch_source_cancel(id: Id) {
    drop(session(|s| {
        s.timers
            .iter()
            .position(|t| t.source == id)
            .map(|i| s.timers.remove(i))
    }));
}

#[unsafe(no_mangle)]
extern "C" fn dispatch_release(id: Id) {
    unsafe { objc_release(id) };
}

#[unsafe(no_mangle)]
extern "C" fn dispatch_time(start: u64, delta: i64) -> u64 {
    start.wrapping_add_signed(delta)
}

fn schedule(when: u64, queue: Id, action: Action) {
    assert!(when != 0 && !queue.is_null());
    session(|s| {
        if when == 2 * SECOND {
            s.commands.push(action);
        } else {
            s.delayed.push(action);
        }
    });
}

#[unsafe(no_mangle)]
extern "C" fn dispatch_after_f(when: u64, queue: Id, context: Id, f: Handler) {
    schedule(when, queue, Action::Function(f, context));
}

#[unsafe(no_mangle)]
extern "C" fn dispatch_after(when: u64, queue: Id, block: Id) {
    schedule(when, queue, Action::copy(block));
}

#[unsafe(no_mangle)]
extern "C" fn dispatch_async_f(queue: Id, context: Id, f: Handler) {
    assert!(!queue.is_null());
    session(|s| s.delayed.push(Action::Function(f, context)));
}

#[unsafe(no_mangle)]
extern "C" fn dispatch_async(queue: Id, block: Id) {
    assert!(!queue.is_null());
    Action::copy(block).run();
}

// A callback can schedule more work, cancel a timer or tear down a session.
// Release the session borrow and retain the original order before dispatch.
fn fire(period: u64) {
    let actions: Vec<_> = session(|s| {
        s.timers
            .iter()
            .filter(|t| t.active && t.period == period)
            .map(|t| t.action.as_ref().unwrap().clone())
            .collect()
    });
    for action in actions {
        action.run();
    }
}

fn expire() {
    for action in session(|s| mem::take(&mut s.delayed)) {
        action.run();
    }
}

fn command_timeout() {
    for action in session(|s| mem::take(&mut s.commands)) {
        action.run();
    }
}

// The front end and the engine hooks record the same byte-level events for
// both implementations, including the native-endian floats and stick axes.
struct Hex<'a>(&'a [u8]);
impl fmt::Display for Hex<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in self.0 {
            write!(out, "{b:02x}")?;
        }
        Ok(())
    }
}

#[unsafe(no_mangle)]
extern "C" fn now_ns() -> u64 {
    session(|s| s.tick)
}

#[unsafe(no_mangle)]
extern "C" fn dm_motion_clear_hid(p: i32) {
    println!("clear {p}");
}

#[unsafe(no_mangle)]
extern "C" fn dm_motion_clear_joy(p: i32, side: i32) {
    println!("clearJoy {p} {side}");
}

#[unsafe(no_mangle)]
extern "C" fn dm_motion_set_hid(p: i32, a: *const f32, r: *const f32, t: u64) {
    unsafe {
        println!(
            "motion {p} {t} {}",
            Hex(slice::from_raw_parts(a.cast(), 12))
        );
        println!("{}", Hex(slice::from_raw_parts(r.cast(), 12)));
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_motion_set_joy(p: i32, side: i32, a: *const f32, r: *const f32, t: u64) {
    print!("motionJoy {side} ");
    dm_motion_set_hid(p, a, r, t);
}

#[unsafe(no_mangle)]
extern "C" fn dm_joy_attach(p: i32, sides: u32) {
    println!("attachJoy {p} {sides}");
}

#[unsafe(no_mangle)]
extern "C" fn dm_joy_set(p: i32, side: i32, buttons: u64, x: i32, y: i32) {
    println!("joy {p} {side} {buttons} {x} {y}");
}

#[unsafe(no_mangle)]
extern "C" fn dm_joy_colors(p: i32, side: i32, rgb: *const u8) {
    let bytes = if rgb.is_null() {
        &[]
    } else {
        unsafe { slice::from_raw_parts(rgb, 9) }
    };
    println!("color {p} {side} {}", Hex(bytes));
}

#[unsafe(no_mangle)]
extern "C" fn dm_joy_mouse(p: i32, side: i32, dx: i32, dy: i32, state: u32) {
    println!("mouse {p} {side} {dx} {dy} {state}");
}

#[unsafe(no_mangle)]
extern "C" fn dm_joy_mouse_wanted() -> i32 {
    session(|s| s.wanted.into())
}

#[unsafe(no_mangle)]
extern "C" fn dm_player_npad(p: i32) -> u32 {
    trial().wrapping_add_signed(p) % 10
}

#[unsafe(no_mangle)]
extern "C" fn dm_joy_npad(p: i32, side: i32) -> u32 {
    dm_player_npad(p + 2 * side)
}

#[repr(C)]
struct Pad {
    state: PadState,
    alone: i32,
    name: [c_char; 48],
    next: *mut Self,
}

#[repr(C)]
#[derive(Default)]
struct Front {
    attach: Option<extern "C" fn(*mut Pad) -> i32>,
    detach: Option<extern "C" fn(*mut Pad)>,
    read: Option<extern "C" fn(*mut Pad)>,
    player: Option<extern "C" fn(*mut Pad) -> i32>,
    blocked: Option<extern "C" fn() -> i32>,
    map: *const i8,
}

#[repr(C)]
struct Haptics {
    player: i32,
    epoch: u64,
    motors: [[f32; 4]; 2],
}

const _: () = {
    assert!(size_of::<Pad>() == 448);
    assert!(size_of::<Front>() == 48);
    assert!(size_of::<Haptics>() == 48);
};

extern "C" fn player(p: *mut Pad) -> i32 {
    session(|s| {
        s.players
            .iter()
            .position(|&pad| pad == p)
            .map_or(-1, |i| i as i32)
    })
}

fn assign(p: *mut Pad) {
    session(|s| s.players[usize::from(!s.players[0].is_null())] = p);
}

extern "C" fn attach(p: *mut Pad) -> i32 {
    assert_eq!(unsafe { dm_switch2_pads() }, p);
    let name = unsafe { CStr::from_ptr((*p).name.as_ptr()) };
    println!("attach {}", name.to_str().unwrap());
    let n = trial();
    if n.is_multiple_of(37) || (unsafe { (*p).alone != 0 } && n.is_multiple_of(7)) {
        return 0;
    }
    if n % 7 != 2 {
        assign(p);
    }
    1
}

extern "C" fn detach(p: *mut Pad) {
    let mut q = unsafe { dm_switch2_pads() };
    while !q.is_null() {
        assert_ne!(p, q);
        q = unsafe { (*q).next };
    }
    let index = player(p);
    println!("detach {index}");
    if index >= 0 {
        session(|s| s.players[index as usize] = null_mut());
    }
}

extern "C" fn read_pad(p: *mut Pad) {
    let mut buttons = 0;
    let mut axes = [0; 4];
    assert_ne!(
        unsafe { test_pad_input(&raw const (*p).state, &mut buttons, axes.as_mut_ptr()) },
        0
    );
    if player(p) < 0 && buttons != 0 {
        assign(p);
    }
    let axes = axes.map(i32::to_ne_bytes);
    println!(
        "read {} {} {buttons} {}",
        player(p),
        unsafe { (*p).alone },
        Hex(axes.as_flattened())
    );
}

extern "C" fn blocked() -> i32 {
    session(|s| s.blocked.into())
}

// Foundation mocks. Objects returned from these methods live through the
// current trial's autorelease pool, including any notifications it queues.
extern "C" fn info(_: Id, _: Id, key: Id) -> Id {
    if session(|s| s.usage)
        && unsafe { send!(key, c"isEqual:", Id => ns(c"NSBluetoothAlwaysUsageDescription"); bool) }
    {
        ns(c"test")
    } else {
        NIL
    }
}

extern "C" fn defaults(_: Id, _: Id) -> Id {
    object(c"MockDefaults")
}

extern "C" fn array_for_key(_: Id, _: Id, key: Id) -> Id {
    unsafe { send!(session(|s| s.storage), c"objectForKey:", Id => key; Id) }
}

extern "C" fn set_object(_: Id, _: Id, value: Id, key: Id) {
    unsafe { send!(session(|s| s.storage), c"setObject:forKey:", Id => value, Id => key; ()) };
}

extern "C" fn controller(_: Id, _: Id) -> Id {
    object(c"IOBluetoothHostController")
}

extern "C" fn address(_: Id, _: Id) -> Id {
    ns(if trial().is_multiple_of(2) {
        c"00-00-00-00-00-00"
    } else {
        c"01-02-03-04-05-06"
    })
}

extern "C" fn uuid(_: Id, _: Id, text: Id) -> Id {
    unsafe {
        let obj = send!(class(c"NSUUID"), c"alloc"; Id);
        objc_autorelease(send!(obj, c"initWithUUIDString:", Id => text; Id))
    }
}

extern "C" fn init_central(obj: Id, _: Id, d: Id, queue: Id, opts: Id) -> Id {
    assert!(queue.is_null() && opts.is_null());
    let obj = unsafe { send!(obj, c"init"; Id) };
    session(|s| {
        s.manager.set(obj);
        s.delegate.set(d);
        s.central_state = 0;
    });
    obj
}

extern "C" fn central_state(_: Id, _: Id) -> isize {
    session(|s| s.central_state)
}

extern "C" fn set_central_delegate(_: Id, _: Id, d: Id) {
    session(|s| s.delegate.set(d));
}

fn option(opts: Id, name: &CStr) -> bool {
    unsafe {
        let value = send!(opts, c"objectForKey:", Id => ns(name); Id);
        send!(value, c"boolValue"; bool)
    }
}

extern "C" fn scan(_: Id, _: Id, services: Id, opts: Id) {
    assert!(services.is_null() && option(opts, c"duplicates"));
    println!("scan");
}

extern "C" fn connect(_: Id, _: Id, p: Id, opts: Id) {
    assert!(!p.is_null() && option(opts, c"kCBConnectOptionRequiresLowLatency"));
    println!("connect");
}

extern "C" fn cancel(_: Id, _: Id, p: Id) {
    assert!(!p.is_null());
    println!("cancel");
}

extern "C" fn stop(_: Id, _: Id) {
    println!("stop");
}

#[derive(Default)]
struct Device {
    id: Id,
    pid: u16,
    delegate: Weak,
    state: isize,
    services: Id,
    channels: [Id; 6],
    alternate: bool,
    sent: Option<Vec<u8>>,
}

struct Channel {
    index: usize,
    uuid: Id,
    value: Id,
}

fn device<T>(p: Id, f: impl FnOnce(&mut Device) -> T) -> T {
    session(|s| f(s.devices.get_mut(&p).unwrap()))
}

extern "C" fn set_delegate(p: Id, _: Id, d: Id) {
    device(p, |dev| dev.delegate.set(d));
}

fn delegate(p: Id) -> Id {
    device(p, |dev| dev.delegate.get())
}

extern "C" fn identifier(p: Id, _: Id) -> Id {
    device(p, |dev| dev.id)
}

extern "C" fn device_state(p: Id, _: Id) -> isize {
    device(p, |dev| dev.state)
}

extern "C" fn can_send(_: Id, _: Id) -> bool {
    !trial().is_multiple_of(2)
}

extern "C" fn services(p: Id, _: Id) -> Id {
    device(p, |dev| dev.services)
}

extern "C" fn characteristics(service: Id, _: Id) -> Id {
    session(|s| s.services[&service])
}

extern "C" fn channel_uuid(ch: Id, _: Id) -> Id {
    session(|s| s.channels[&ch].uuid)
}

extern "C" fn channel_value(ch: Id, _: Id) -> Id {
    session(|s| s.channels[&ch].value)
}

extern "C" fn discover_services(_: Id, _: Id, list: Id) {
    assert!(list.is_null());
    println!("services");
}

extern "C" fn discover_characteristics(_: Id, _: Id, list: Id, service: Id) {
    assert!(list.is_null() && !service.is_null());
    println!("characteristics");
}

extern "C" fn notify(_: Id, _: Id, on: bool, ch: Id) {
    assert!(on);
    println!("notify {}", session(|s| s.channels[&ch].index));
}

extern "C" fn write(p: Id, _: Id, data: Id, ch: Id, kind: isize) {
    assert_eq!(kind, 1);
    let index = session(|s| s.channels[&ch].index);
    let bytes = unsafe {
        let len = send!(data, c"length"; usize);
        let ptr = send!(data, c"bytes"; *const u8);
        assert!(len > 0 && !ptr.is_null());
        slice::from_raw_parts(ptr, len)
    };
    if index == 3 {
        println!("write {index} {}", Hex(bytes));
        return;
    }
    let offset = if index == 4 { 17 } else { 0 };
    let command = &bytes[offset..];
    // The randomized part of a pairing packet never enters the trace.
    let end = if command[0] == S2_CMD_PAIR && command[5] == 17 {
        assert_eq!(command[8], 0);
        offset + 9
    } else {
        bytes.len()
    };
    device(p, |dev| {
        dev.alternate = index == 4;
        dev.sent = Some(bytes[offset..end].to_vec());
    });
    println!("write {index} {}", Hex(&bytes[..end]));
}

fn subclass(name: &CStr) -> Id {
    let cls = unsafe { objc_allocateClassPair(class(c"NSObject"), name.as_ptr(), 0) };
    assert!(!cls.is_null());
    cls
}

fn meta(cls: Id) -> Id {
    unsafe { object_getClass(cls) }
}

fn replace(cls: Id, selector: &CStr, implementation: *const c_void) {
    unsafe {
        let method = class_getInstanceMethod(cls, sel_registerName(selector.as_ptr()));
        assert!(!method.is_null());
        method_setImplementation(method, implementation);
    }
}

// The SDK imports these NSString pointers as globals. They live in the outer pool.
#[unsafe(no_mangle)]
static mut CBCentralManagerScanOptionAllowDuplicatesKey: Id = NIL;
#[unsafe(no_mangle)]
static mut CBAdvertisementDataManufacturerDataKey: Id = NIL;

fn register_mocks() {
    unsafe {
        CBCentralManagerScanOptionAllowDuplicatesKey = ns(c"duplicates");
        CBAdvertisementDataManufacturerDataKey = ns(c"data");
    }

    macro_rules! methods {
        ($class:expr, $($selector:literal => $imp:ident $types:literal),+ $(,)?) => {{
            let cls = $class;
            $(
                let added = unsafe {
                    let selector = sel_registerName($selector.as_ptr());
                    class_addMethod(cls, selector, $imp as *const c_void, $types.as_ptr())
                };
                assert!(added, "{:?}", $selector);
            )+
        }};
    }

    let defaults_class = subclass(c"MockDefaults");
    methods!(defaults_class,
        c"arrayForKey:" => array_for_key c"@@:@",
        c"setObject:forKey:" => set_object c"v@:@@",
    );
    let service = subclass(c"MockService");
    methods!(service, c"characteristics" => characteristics c"@@:");
    let channel = subclass(c"MockChannel");
    methods!(channel,
        c"UUID" => channel_uuid c"@@:",
        c"value" => channel_value c"@@:",
    );
    let peripheral = subclass(c"MockPeripheral");
    methods!(peripheral,
        c"setDelegate:" => set_delegate c"v@:@",
        c"identifier" => identifier c"@@:",
        c"state" => device_state c"q@:",
        c"services" => services c"@@:",
        c"canSendWriteWithoutResponse" => can_send c"B@:",
        c"discoverServices:" => discover_services c"v@:@",
        c"discoverCharacteristics:forService:" => discover_characteristics c"v@:@@",
        c"setNotifyValue:forCharacteristic:" => notify c"v@:B@",
        c"writeValue:forCharacteristic:type:" => write c"v@:@@q",
    );
    for cls in [defaults_class, service, channel, peripheral] {
        unsafe { objc_registerClassPair(cls) };
    }
    let host = class(c"IOBluetoothHostController");
    methods!(meta(host), c"defaultController" => controller c"@@:");
    methods!(host, c"addressAsString" => address c"@@:");
    methods!(meta(class(c"CBUUID")), c"UUIDWithString:" => uuid c"@@:@");
    methods!(class(c"CBCentralManager"),
        c"initWithDelegate:queue:options:" => init_central c"@@:@@@",
        c"setDelegate:" => set_central_delegate c"v@:@",
        c"state" => central_state c"q@:",
        c"scanForPeripheralsWithServices:options:" => scan c"v@:@@",
        c"connectPeripheral:options:" => connect c"v@:@@",
        c"cancelPeripheralConnection:" => cancel c"v@:@",
        c"stopScan" => stop c"v@:",
    );
    replace(
        class(c"NSBundle"),
        c"objectForInfoDictionaryKey:",
        info as _,
    );
    replace(
        meta(class(c"NSUserDefaults")),
        c"standardUserDefaults",
        defaults as _,
    );
}

fn central() -> (Id, Id) {
    session(|s| (s.delegate.get(), s.manager.get()))
}

fn value(p: Id, index: usize, bytes: &[u8]) {
    let ch = device(p, |dev| dev.channels[index]);
    let payload = data(bytes);
    session(|s| s.channels.get_mut(&ch).unwrap().value = payload);
    unsafe {
        send!(delegate(p), c"peripheral:didUpdateValueForCharacteristic:error:", Id => p, Id => ch, Id => NIL; ());
    }
}

fn advertise(p: Id, bytes: &[u8]) {
    let (d, manager) = central();
    unsafe {
        let ad = send!(class(c"NSDictionary"), c"dictionaryWithObject:forKey:", Id => data(bytes), Id => ns(c"data"); Id);
        send!(d, c"centralManager:didDiscoverPeripheral:advertisementData:RSSI:",
            Id => manager, Id => p, Id => ad, Id => number(-42); ());
    }
}

fn disconnect(p: Id) {
    let (d, manager) = central();
    unsafe {
        send!(d, c"centralManager:didDisconnectPeripheral:error:", Id => manager, Id => p, Id => NIL; ());
    }
}

fn make_service(p: Id, pid: u16) -> Id {
    let right = pid == S2_PID_JOYCON_R;
    let names = [
        S2_UUID_CMD_WR,
        S2_UUID_CMD_RSP,
        S2_UUID_INPUT,
        match pid {
            S2_PID_PRO => S2_UUID_VIB_PRO,
            S2_PID_JOYCON_R => S2_UUID_VIB_JOYCON_R,
            _ => S2_UUID_VIB_JOYCON_L,
        },
        if right {
            S2_UUID_VC_JOYCON_R
        } else {
            S2_UUID_VC_JOYCON_L
        },
        if right {
            S2_UUID_SIDE_JOYCON_R
        } else {
            S2_UUID_SIDE_JOYCON_L
        },
    ];
    let channels = std::array::from_fn(|index| {
        let ch = object(c"MockChannel");
        let name = CString::new(names[index]).unwrap();
        let uuid = uuid(NIL, NIL, ns(&name));
        assert!(!uuid.is_null());
        session(|s| {
            s.channels.insert(
                ch,
                Channel {
                    index,
                    uuid,
                    value: NIL,
                },
            )
        });
        ch
    });
    let service = object(c"MockService");
    let list = array(&channels);
    session(|s| s.services.insert(service, list));
    let services = array(&[service]);
    device(p, |dev| {
        dev.services = services;
        dev.channels = channels;
    });
    service
}

fn connect_pad(pid: u16, fault: u32) -> Id {
    let n = trial();
    let p = object(c"MockPeripheral");
    let id = unsafe { send!(class(c"NSUUID"), c"UUID"; Id) };
    session(|s| {
        s.devices.insert(
            p,
            Device {
                id,
                pid,
                ..Device::default()
            },
        )
    });

    let mut ad = [0; 18];
    ad[..7].copy_from_slice(&[0x53, 5, 0, 0, 0, 0x7e, 5]);
    ad[7..9].copy_from_slice(&pid.to_le_bytes());
    advertise(p, &ad[..17]);
    ad[12] = 0xff;
    advertise(p, &ad);
    assert!(delegate(p).is_null());
    ad[12] = 0;
    if n % 3 == 1 && !n.is_multiple_of(11) {
        ad[12..].copy_from_slice(&[6, 5, 4, 3, 2, 1]);
    }
    advertise(p, &ad);
    advertise(p, &ad);
    assert!(!delegate(p).is_null());

    let (d, manager) = central();
    let err = unsafe {
        send!(class(c"NSError"), c"errorWithDomain:code:userInfo:", Id => ns(c"mock"), isize => 1, Id => NIL; Id)
    };
    let error = |case| if fault == case { err } else { NIL };
    if fault == 1 {
        unsafe {
            send!(d, c"centralManager:didFailToConnectPeripheral:error:", Id => manager, Id => p, Id => err; ());
        }
        advertise(p, &ad); // Another advertisement in the retry window.
        return p;
    }
    if fault == 2 {
        expire();
        return p;
    }
    device(p, |dev| dev.state = 2);
    unsafe { send!(d, c"centralManager:didConnectPeripheral:", Id => manager, Id => p; ()) };
    if fault == 3 {
        expire();
        return p;
    }
    let service = make_service(p, pid);
    unsafe { send!(delegate(p), c"peripheral:didDiscoverServices:", Id => p, Id => error(4); ()) };
    if fault == 4 {
        return p;
    }
    unsafe {
        send!(delegate(p), c"peripheral:didDiscoverCharacteristicsForService:error:",
            Id => p, Id => service, Id => error(5); ());
    }
    if fault == 5 {
        return p;
    }
    let response = device(p, |dev| dev.channels[1]);
    unsafe {
        send!(delegate(p), c"peripheral:didUpdateNotificationStateForCharacteristic:error:",
            Id => p, Id => response, Id => error(6); ());
    }
    if fault == 6 {
        return p;
    }
    if n % 8 == 1 && pid != S2_PID_PRO {
        command_timeout();
        assert!(device(p, |dev| dev.alternate));
    }
    respond(p, pid, fault);
    p
}

fn respond(p: Id, pid: u16, fault: u32) {
    let n = trial();
    let mut shipment = 0;
    for _ in 0..24 {
        let Some(cmd) = device(p, |dev| dev.sent.take()) else {
            break;
        };
        let mut rsp = [0; 80];
        rsp[..2].copy_from_slice(&[cmd[0], 1]);
        let mut len = 8;
        if cmd[0] == S2_CMD_MEMORY {
            rsp[8..16].copy_from_slice(&cmd[8..16]);
            let count = usize::from(cmd[8]);
            len = 16 + count;
            let out = &mut rsp[16..];
            match u32::from_le_bytes(cmd[12..16].try_into().unwrap()) {
                S2_ADDR_INFO => {
                    out[2..16].copy_from_slice(b"SYNTHETIC00000");
                    out[18] = if fault == 7 { 0 } else { 0x7e };
                    out[19] = 5;
                    out[20..22].copy_from_slice(&pid.to_le_bytes());
                    if !n.is_multiple_of(4) {
                        for (j, b) in out[25..34].iter_mut().enumerate() {
                            *b = (n as usize + 3 * j) as u8;
                        }
                    }
                    if fault == 8 {
                        len = 17;
                    }
                }
                S2_ADDR_SHIPMENT => {
                    out.fill(0xff);
                    if shipment < n % 4 {
                        out[..4].fill(0);
                    }
                    shipment += 1;
                }
                S2_ADDR_GYRO_CAL => {
                    let values = [22., 0.001, -0.002, 0.003].map(f32::to_le_bytes);
                    out[..16].copy_from_slice(values.as_flattened());
                }
                _ => {
                    for (j, b) in out[..count].iter_mut().enumerate() {
                        *b = (n as usize + 17 * j) as u8;
                    }
                    if count == 11 && !n.is_multiple_of(2) {
                        out[..11].fill(0xff);
                    }
                }
            }
        }
        if (cmd[0] == S2_CMD_PAIR && cmd[3] == S2_SUB_PAIR_KEY1 && n.is_multiple_of(9))
            || (fault == 9 && cmd[0] == S2_CMD_FEATURE && cmd[3] == S2_SUB_FEATURE_ENABLE)
        {
            command_timeout();
            continue;
        }
        value(p, 1, &rsp[..7]);
        value(p, 1, &rsp[..len]);
    }
}

fn sample(p: Id, mask: u32, i: u32) {
    let n = trial();
    let mut bytes: [u8; 63] = std::array::from_fn(|j| (n + j as u32 * 13 + i * 3) as u8);
    bytes[..4].copy_from_slice(&(15 * i).to_le_bytes());
    bytes[4..8].copy_from_slice(&mask.to_le_bytes());
    bytes[23] = if i.is_multiple_of(5) { 7 } else { 0 };
    let (alternate, pid) = device(p, |dev| (dev.alternate, dev.pid));
    if alternate {
        bytes[2] = (i % 16) as u8;
        bytes[3] = 4;
        bytes[if pid == S2_PID_JOYCON_R { 15 } else { 14 }] = 30;
    }
    value(p, if alternate { 5 } else { 2 }, &bytes);
}

fn configure(n: u32) {
    let storage = object(c"NSMutableDictionary");
    session(|s| {
        s.trial = n;
        s.wanted = !n.is_multiple_of(2);
        s.blocked = false;
        s.tick = 40 * SECOND;
        s.storage = storage;
    });
    if n.is_multiple_of(5) {
        let offsets = array(&[1, 2, 3].map(number));
        set_object(NIL, NIL, offsets, ns(c"sw2.gyroOffset.SYNTHETIC00000"));
    }
    // The fixture interposes all async work and runs single-threaded.
    unsafe {
        if n.is_multiple_of(11) {
            std::env::remove_var("DM_SW2_HOST");
        } else {
            std::env::set_var("DM_SW2_HOST", "01:02:03:04:05:06");
        }
        for (name, divisor, yes, no) in [
            ("DM_SW2_GYRO_DPS", 4, "-1", "0.061"),
            ("DM_SW2_MAP", 3, "2,-1,-3,-5,4,6", "bad"),
            ("DM_SW2_MOTION", 6, "0", "1"),
            ("DM_SW2_MOTION_SIDE", 4, "R", "L"),
            ("DM_PAD_MERGE", 8, "1", "0"),
            ("DM_SW2_VERBOSE", 16, "1", "0"),
        ] {
            std::env::set_var(name, if n.is_multiple_of(divisor) { yes } else { no });
        }
    }
}

fn reports(p: Id, n: u32) {
    assert!(!unsafe { dm_switch2_pads() }.is_null());
    let other = (n % 4 == 3).then(|| connect_pad(S2_PID_JOYCON_R, 0));
    value(p, 2, &[0; 59]);
    value(p, 2, &[0; 81]);
    for i in 0..12 {
        session(|s| {
            s.tick += 15_000_000;
            s.blocked = i == 3;
        });
        if i == 4 {
            unsafe { dm_switch2_active(0) };
        }
        if i == 5 {
            unsafe { dm_switch2_active(1) };
            session(|s| s.wanted = true);
            fire(SECOND);
        }
        sample(p, 0x3000000 | ((n * 31 + i) & 0xfff), i);
        if let Some(other) = other {
            sample(other, 0x200 | i, i);
        } else {
            let rumble = Haptics {
                player: 0,
                epoch: 0,
                motors: [
                    [
                        if i < 6 { i as f32 / 5. } else { 0. },
                        (100 + n) as f32,
                        0.,
                        320.,
                    ],
                    [0., 200., if i < 6 { 0.8 } else { 0. }, 500.],
                ],
            };
            unsafe { dm_switch2_rumble(&rumble) };
            fire(15_000_000);
        }
    }
    if let Some(other) = other {
        // Hold both rail buttons to split the pair, then L and R to rejoin.
        const RAILS: u32 = 0x300000;
        const LEFT: u32 = 0x400000;
        const RIGHT: u32 = 0x40;
        sample(p, RAILS, 20);
        session(|s| s.tick += 3_100_000_000);
        sample(p, RAILS, 21);
        sample(p, LEFT, 22);
        sample(other, RIGHT, 22);
        session(|s| s.tick += 3_100_000_000);
        sample(other, RIGHT, 23);
        disconnect(other);
    }
    if n.is_multiple_of(3) {
        unsafe {
            send!(delegate(p), c"peripheral:didModifyServices:", Id => p, Id => array(&[]); ())
        };
    }
    if !n.is_multiple_of(5) {
        disconnect(p);
    }
}

fn run_trial(n: u32) {
    println!("trial {n}");
    configure(n);
    let mut map = [-1; 27];
    map[16..18].copy_from_slice(&[0, 1]); // GL, GR
    let front = Front {
        attach: Some(attach),
        detach: Some(detach),
        read: Some(read_pad),
        player: Some(player),
        blocked: Some(blocked),
        map: if n.is_multiple_of(3) {
            null()
        } else {
            map.as_ptr()
        },
    };
    assert_ne!(unsafe { dm_switch2_start(&front) }, 0);
    for state in 3..=5 {
        session(|s| s.central_state = state);
        let (d, manager) = central();
        unsafe { send!(d, c"centralManagerDidUpdateState:", Id => manager; ()) };
    }
    expire();
    expire();
    let pid = match n % 4 {
        0 => S2_PID_PRO,
        1 => S2_PID_JOYCON_R,
        _ => S2_PID_JOYCON_L,
    };
    let fault = n % 23;
    let p = connect_pad(pid, fault);
    if (fault == 0 || fault > 9) && !n.is_multiple_of(37) {
        reports(p, n);
    }
    unsafe {
        dm_switch2_teardown();
        dm_switch2_teardown();
        assert!(dm_switch2_pads().is_null());
    }
    session(|s| assert!(s.timers.is_empty() && s.players.iter().all(|p| p.is_null())));
    // Work queued by the old session must not affect a new one.
    if n.is_multiple_of(13) {
        assert_ne!(unsafe { dm_switch2_start(&front) }, 0);
    }
    command_timeout();
    expire();
    if n.is_multiple_of(13) {
        unsafe { dm_switch2_teardown() };
    }
    session(|s| {
        assert!(s.delayed.is_empty() && s.commands.is_empty() && s.timers.is_empty());
        s.devices.clear();
        s.services.clear();
        s.channels.clear();
        s.storage = NIL;
    });
}

fn main() {
    let outer = unsafe { objc_autoreleasePoolPush() };
    register_mocks();
    let empty = Front::default();
    assert_eq!(unsafe { dm_switch2_start(&empty) }, 0);
    assert!(central().1.is_null());
    unsafe { std::env::set_var("DM_SW2", "1") };
    assert_eq!(unsafe { dm_switch2_start(&empty) }, 0);
    assert!(central().1.is_null());
    session(|s| s.usage = true);
    for n in 0..256 {
        let pool = unsafe { objc_autoreleasePoolPush() };
        run_trial(n);
        unsafe { objc_autoreleasePoolPop(pool) };
    }
    unsafe { objc_autoreleasePoolPop(outer) };
}
