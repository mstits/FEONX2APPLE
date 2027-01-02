// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! macOS controller routing. The main queue owns all pads and slots. A
//! transport lends a handle from attach through detach. GC objects are retained
//! here, and copied blocks carry a generation so late callbacks cannot reach a
//! new owner. Never borrow the registry mutably across an AppKit callback.
use crate::{
    controls::*,
    mapping::{pad_map_apply, pad_map_apply_back},
    metal_library::{Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string},
    switch2_proto::PadState,
};
use std::{
    cell::{Cell, RefCell},
    ffi::{CStr, CString, c_char, c_void},
    ptr::{self, null, null_mut},
    rc::Rc,
};

type Text = *const c_char;
type Object = *const c_void;
type Sink = unsafe extern "C" fn(Object);
type Count = unsafe extern "C" fn(i32);
const NIL: Id = null_mut();
const BACK: u64 = 3 << 61;
const PLAYERS: usize = 8;
static KEYBOARD: u8 = 0;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Touch {
    id: u32,
    x: f32,
    y: f32,
}

// Match the public Switch 2 front-end ABI. The transport may keep the map
// pointer while active, including across preference changes.
#[repr(C)]
struct SwitchPad {
    st: PadState,
    alone: i32,
    name: [c_char; 48],
    next: *mut SwitchPad,
}
#[repr(C)]
struct SwitchFront {
    attach: unsafe extern "C" fn(Id) -> i32,
    detach: unsafe extern "C" fn(Id),
    read: unsafe extern "C" fn(Id),
    player: unsafe extern "C" fn(Id) -> i32,
    blocked: unsafe extern "C" fn() -> i32,
    map: Object,
}
const _: () = {
    assert!(size_of::<SwitchPad>() == 448);
    assert!(size_of::<SwitchFront>() == 48);
};

unsafe extern "C" {
    fn dm_log(fmt: Text, ...);
    fn getenv(key: Text) -> *mut c_char;
    fn atoi(value: Text) -> i32;
    fn front_cp_poll() -> i32;
    fn front_game_input();
    fn front_home_poll();
    fn front_mac_screenshot_take();
    fn dm_pad_players(mask: u32);
    fn dm_pad_set_player(p: i32, buttons: u64, lx: i32, ly: i32, rx: i32, ry: i32);
    fn dm_joy_set(p: i32, side: i32, b: u64, x: i32, y: i32);
    fn dm_joy_attach(p: i32, sides: u32);
    fn dm_pad_motion(p: i32, sample: Object);
    fn dm_motion_clear(p: i32);
    fn dm_motion_set(p: i32, acc: *const f32, rot: *const f32);
    fn dm_motion_set_hid(p: i32, acc: *const f32, rot: *const f32, t: u64);
    fn dm_motion_clear_hid(p: i32);
    fn dm_motion_clear_joy(p: i32, side: i32);
    fn dm_haptics_apple_controller(p: i32, c: Id);
    fn dm_haptics_apple_set_sink(p: i32, sink: Option<Sink>);
    fn dm_haptics_apple_hold(on: i32);
    fn dm_touch_set(t: *const Touch, n: i32);
    fn stick_deadzone_env(right: i32) -> i32;
    fn stick_deadzone_apply_f(x: f32, y: f32, dz: f32, ox: *mut f32, oy: *mut f32);

    fn controller_panel_start();
    fn controller_panel_refresh();
    fn controller_map_for(model: Text, map: *mut i32, pads: *mut i32, gyro: *mut i32);
    fn controller_button_map() -> Object;
    fn dm_switch2_start(front: *const SwitchFront) -> i32;
    fn dm_switch2_active(on: i32);
    fn dm_switch2_pads() -> *mut SwitchPad;
    fn dm_switch2_rumble(state: Object);
    fn s2_pad_input(p: &PadState, buttons: *mut u64, sticks: *mut [i32; 4]) -> i32;
    fn s2_pad_home(p: &PadState) -> i32;
    fn s2_pad_ab(p: &PadState, a: *mut i32, b: *mut i32);
    fn s2_pad_capture(p: &PadState) -> i32;
    fn dm_jc1_start(merge: i32);
    fn dm_jc1_active(on: i32);
    fn dm_jc1_rumble(s: Object);
    fn jc1_rumble_clear_all();
    fn jc1_gc_unread(c: Id) -> i32;
    fn jc1_manager_active() -> i32;
    fn jc1_sync_all();
    fn jc1pad_name(p: Id) -> Text;
    fn jc1_pad_state(p: Id, buttons: *mut u64, sticks: *mut i32) -> i32;
    fn jc1pad_buttons(p: Id, home: *mut i32, a: *mut i32, b: *mut i32, can: *mut i32);

    fn hidpad_start();
    fn hidpad_name(p: Id) -> Text;
    fn hidpad_state(p: Id, buttons: *mut u64, sticks: *mut i32);
    fn hidpad_full(p: Id) -> i32;
    fn hidpad_twin_or_virtual(p: Id) -> i32;
    fn hidpad_lights(p: Id, player: i32);
    fn hidpad_rumbles(p: Id) -> i32;
    fn dm_hidpad_rumble(s: Object);
    fn hidpad_rumble_clear_all();
    fn hidpad_gc_event(c: Id);
    fn hidpad_gc_connected(c: Id);
    fn hidpad_gc_disconnected(c: Id);
    fn hidpad_gc_unread(c: Id) -> i32;
    fn hidpad_twins_eval(gone: Id);
    fn hidpad_twins_take(gone: Id);
    fn hidpad_twins_release();
    fn hidpad_retry();
    fn gippad_start();
    fn gippad_name(p: Id) -> Text;
    fn gippad_state(p: Id, buttons: *mut u64, sticks: *mut i32, guide: *mut i32);
    fn dm_motion_pro_start(
        changed: unsafe extern "C" fn(),
        gc_sticks: unsafe extern "C" fn(i32, *mut i32) -> i32,
        stick_changed: unsafe extern "C" fn(i32),
    );
    fn dm_motion_pro_active(on: i32);
    fn dm_motion_pro_players(count: *const i32, player: *const i32);
    fn pro_model_of_controller(category: Text, vendor: Text) -> i32;
    fn dm_pro_sticks(player: i32, nonzero: *const i32, st: *mut i32) -> i32;
    fn pro_sticks_enabled() -> i32;
}

fn env_on(name: &CStr, default: bool) -> bool {
    unsafe {
        let v = getenv(name.as_ptr());
        if v.is_null() { default } else { atoi(v) != 0 }
    }
}
fn env_is(name: &CStr, value: &CStr) -> bool {
    unsafe {
        let v = getenv(name.as_ptr());
        !v.is_null() && CStr::from_ptr(v) == value
    }
}
#[derive(Clone, Copy, Default)]
struct Input {
    buttons: u64,
    sticks: [i32; 4],
}
impl Input {
    fn send(self, player: i32) {
        unsafe {
            if self.buttons != 0
                || self
                    .sticks
                    .iter()
                    .any(|v| v.unsigned_abs() > 32767 * 15 / 100)
            {
                front_game_input()
            }
            let [lx, ly, rx, ry] = self.sticks;
            dm_pad_set_player(player, self.buttons, lx, ly, rx, ry);
        }
    }
    fn merge(&mut self, other: Input) {
        self.buttons |= other.buttons;
        for (old, new) in self.sticks.iter_mut().zip(other.sticks) {
            if new.unsigned_abs() > old.unsigned_abs() {
                *old = new
            }
        }
    }
}
#[derive(Clone, Copy)]
struct Mapping {
    map: [i32; 24],
    pads: [i32; 2],
    gyro: bool,
}
impl Mapping {
    fn load(model: &CStr) -> Self {
        let (mut map, mut pads, mut gyro) = ([-1; 24], [0; 2], 1);
        unsafe {
            controller_map_for(
                model.as_ptr(),
                map.as_mut_ptr(),
                pads.as_mut_ptr(),
                &mut gyro,
            )
        }
        Self {
            map,
            pads,
            gyro: gyro != 0,
        }
    }
}
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Gc,
    Hid,
    Gip,
    Joy,
    Switch,
}
struct Pad {
    key: usize,
    kind: Kind,
    handle: Id,
    gc: Owned,
    slot: Cell<i32>,
    name: RefCell<CString>,
    model: RefCell<CString>,
    mapping: Cell<Mapping>,
    input: Cell<Input>,
    sink: Cell<i32>,
    gate: Cell<f64>,
    gyro: Cell<Gyro>,
    labelled: bool,
    is_pro: bool,
}
#[derive(Default, Clone, Copy)]
struct Gyro {
    generation: usize,
    first: Option<[f64; 3]>,
    live: bool,
}

#[derive(Default, Clone, Copy)]
struct Focus {
    app_out: bool,
    window_out: bool,
    mini: bool,
    modal: bool,
    quit: bool,
    applet: bool,
    background: bool,
}
impl Focus {
    fn listening(self) -> bool {
        !self.mini && !self.modal && (self.background || (!self.app_out && !self.window_out))
    }
    fn active(self) -> bool {
        self.listening() && !self.quit && !self.applet
    }
}

struct Registry {
    devices: RefCell<Vec<Rc<Pad>>>,
    slots: RefCell<Slots>,
    next: Cell<usize>,
    merge: Cell<bool>,
    press: Cell<bool>,
    own: Cell<bool>,
    letters: Cell<bool>,
    focus: Cell<Focus>,
    mouse: Cell<Option<Touch>>,
    touching: Cell<bool>,
    capture: Cell<bool>,
    last: Cell<i32>,
    callback: Cell<Option<Count>>,
    haptic_owner: Cell<Option<usize>>,
    sinks: [Cell<Option<Sink>>; PLAYERS],
    pro: Cell<Id>,
    previous: Cell<Id>,
    steam: Cell<Id>,
}
thread_local! { static PADS: Registry = const { Registry::new() }; }
impl Registry {
    const fn new() -> Self {
        Self {
            devices: RefCell::new(Vec::new()),
            // Slots contains only owner pointers and bytes. Zero is the ABI reset.
            slots: RefCell::new(unsafe { std::mem::zeroed() }),
            next: Cell::new(1),
            merge: Cell::new(false),
            press: Cell::new(false),
            own: Cell::new(false),
            letters: Cell::new(false),
            focus: Cell::new(Focus {
                app_out: false,
                window_out: false,
                mini: false,
                modal: false,
                quit: false,
                applet: false,
                background: false,
            }),
            mouse: Cell::new(None),
            touching: Cell::new(false),
            capture: Cell::new(false),
            last: Cell::new(-1),
            callback: Cell::new(None),
            haptic_owner: Cell::new(None),
            sinks: [const { Cell::new(None) }; PLAYERS],
            pro: Cell::new(NIL),
            previous: Cell::new(NIL),
            steam: Cell::new(NIL),
        }
    }
    fn generation(&self) -> usize {
        let key = self.next.get();
        self.next.set(key.wrapping_add(1));
        key
    }
    fn snapshot(&self) -> Vec<Rc<Pad>> {
        self.devices.borrow().clone()
    }
    fn find(&self, kind: Kind, h: Id) -> Option<Rc<Pad>> {
        self.devices
            .borrow()
            .iter()
            .find(|p| p.kind == kind && p.handle == h)
            .cloned()
    }
    fn lookup(&self, key: usize) -> Option<Rc<Pad>> {
        self.devices.borrow().iter().find(|p| p.key == key).cloned()
    }
    fn count(&self) -> i32 {
        self.devices
            .borrow()
            .iter()
            .filter(|p| p.slot.get() >= 0)
            .count() as i32
    }
    fn notify(&self) {
        let count = self.count();
        if self.last.replace(count) != count
            && let Some(cb) = self.callback.get()
        {
            unsafe { cb(count) }
        }
    }
    fn players(&self) {
        unsafe {
            let mask = pad_slot_mask(&self.slots.borrow());
            dm_pad_players(if self.merge.get() {
                (mask != 0).into()
            } else {
                mask
            })
        }
    }
    fn player(&self, p: &Pad) -> i32 {
        if self.merge.get() && p.slot.get() >= 0 {
            0
        } else {
            p.slot.get()
        }
    }
    fn touches(&self) {
        // In the pinned host Triton discovery is retired. Only the mouse can
        // supply a touch here. Never erase an independent scripted touch.
        let touch = self.mouse.get();
        if self.touching.replace(touch.is_some()) || touch.is_some() {
            unsafe {
                dm_touch_set(
                    touch.as_ref().map_or(null(), ptr::from_ref),
                    touch.is_some().into(),
                )
            }
        }
    }
    fn publish(&self, p: &Pad) {
        unsafe {
            front_cp_poll();
        }
        let active = self.focus.get().active();
        if self.merge.get() {
            let mut out = Input::default();
            if active {
                for pad in self.devices.borrow().iter().filter(|p| p.slot.get() >= 0) {
                    out.merge(pad.mapped())
                }
            }
            out.send(0)
        } else if p.slot.get() >= 0 {
            if active { p.mapped() } else { Input::default() }.send(p.slot.get());
        }
        self.touches();
    }
    fn add(&self, kind: Kind, h: Id, name: CString, model: CString, category: &str) -> Rc<Pad> {
        let gc = Owned(if kind == Kind::Gc {
            unsafe { objc_retain(h) }
        } else {
            NIL
        });
        let is_pro = category == "Switch Pro Controller";
        let pad = Rc::new(Pad {
            key: self.generation(),
            kind,
            handle: h,
            gc,
            slot: Cell::new(-1),
            mapping: Cell::new(Mapping::load(&model)),
            name: RefCell::new(name),
            model: RefCell::new(model),
            input: Cell::default(),
            sink: Cell::new(0),
            gate: Cell::new(0.),
            gyro: Cell::default(),
            labelled: is_pro || category.contains("Joy-Con"),
            is_pro,
        });
        self.devices.borrow_mut().push(pad.clone());
        pad
    }
    fn remove(&self, p: &Pad) {
        self.devices.borrow_mut().retain(|d| d.key != p.key)
    }
    fn ready(&self, p: &Pad, buttons: u64) -> bool {
        unsafe { pad_slot_ready(&mut self.slots.borrow_mut(), p.owner(), buttons) != 0 }
    }
}
impl Pad {
    fn owner(&self) -> Id {
        ptr::without_provenance_mut(self.key)
    }
    fn mapped(&self) -> Input {
        let mut input = self.input.get();
        let mut mask = input.buttons & 0x00ff_ffff;
        let map = self.mapping.get().map;
        input.buttons = if input.buttons & BACK != 0 {
            unsafe { pad_map_apply_back(controller_button_map().cast(), input.buttons & BACK) }
        } else {
            0
        };
        while mask != 0 {
            let dest = map[mask.trailing_zeros() as usize];
            if matches!(dest, 0..=15 | 63) {
                input.buttons |= 1 << dest;
            }
            mask &= mask - 1;
        }
        input
    }
    fn first_press(&self, r: &Registry) -> bool {
        !r.merge.get() && (r.press.get() || unsafe { hidpad_twin_or_virtual(self.handle) == 0 })
    }
}

#[unsafe(no_mangle)]
extern "C" fn controller_panel_count() -> usize {
    // The mapping panel also shows pads waiting for their first input.
    // Disconnect handling and player counts still use assigned slots only.
    PADS.with(|r| r.devices.borrow().len())
}
#[unsafe(no_mangle)]
unsafe extern "C" fn controller_panel_pad(
    index: usize,
    name: *mut Text,
    model: *mut Text,
    player: *mut i32,
    map: *mut i32,
    pads: *mut i32,
    gyro: *mut i32,
) -> Id {
    PADS.with(|r| unsafe {
        let devices = r.devices.borrow();
        let Some(p) = devices.get(index) else {
            return NIL;
        };
        let m = p.mapping.get();
        *name = p.name.borrow().as_ptr();
        *model = p.model.borrow().as_ptr();
        *player = r.player(p);
        map.copy_from_nonoverlapping(m.map.as_ptr(), 24);
        pads.copy_from_nonoverlapping(m.pads.as_ptr(), 2);
        *gyro = m.gyro.into();
        p.owner()
    })
}
#[unsafe(no_mangle)]
unsafe extern "C" fn controller_panel_update(
    model: Text,
    map: *const i32,
    pads: *const i32,
    gyro: i32,
    reset: i32,
) {
    PADS.with(|r| unsafe {
        for p in r.snapshot() {
            let mut m = p.mapping.get();
            let old = m.gyro;
            if model.is_null() {
                m.map.as_mut_ptr().copy_from_nonoverlapping(map, 16)
            } else if CStr::from_ptr(model) == p.model.borrow().as_c_str() {
                m.map[16..]
                    .as_mut_ptr()
                    .copy_from_nonoverlapping(map.add(16), 8);
                m.pads = pads.cast::<[i32; 2]>().read();
                m.gyro = gyro != 0;
            } else {
                continue;
            }
            p.mapping.set(m);
            if reset == 1 || (reset == 2 && m.gyro != old) {
                r.recenter(&p)
            }
        }
    })
}
#[unsafe(no_mangle)]
extern "C" fn controller_panel_reload() {
    PADS.with(|r| {
        for p in r.snapshot() {
            let m = Mapping::load(&p.model.borrow());
            if p.mapping.replace(m).gyro != m.gyro {
                r.recenter(&p)
            }
        }
    })
}
#[unsafe(no_mangle)]
extern "C" fn controller_panel_recenter(handle: Id) {
    PADS.with(|r| {
        if let Some(p) = r.lookup(handle.addr()) {
            r.recenter(&p)
        }
    })
}
#[unsafe(no_mangle)]
extern "C" fn controller_panel_publish() {
    PADS.with(|r| {
        for p in r.snapshot() {
            r.publish(&p)
        }
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn front_controllers_mouse(t: *const Touch) {
    PADS.with(|r| {
        let touch = unsafe { t.as_ref() }
            .filter(|_| r.focus.get().active())
            .map(|t| Touch { id: 0, ..*t });
        r.mouse.set(touch);
        r.touches()
    })
}
#[unsafe(no_mangle)]
extern "C" fn front_controllers_connected_count() -> i32 {
    PADS.with(Registry::count)
}
#[unsafe(no_mangle)]
extern "C" fn front_controllers_waiting() -> i32 {
    PADS.with(|r| {
        if r.merge.get() {
            0
        } else {
            r.devices.borrow().len() as i32 - r.count()
        }
    })
}
#[unsafe(no_mangle)]
unsafe extern "C" fn front_controllers_set_count_cb(cb: Option<Count>) {
    PADS.with(|r| {
        r.callback.set(cb);
        r.last.set(-1);
        r.notify()
    })
}

impl Pad {
    fn rumble(&self) -> Option<Sink> {
        match self.kind {
            Kind::Switch => Some(dm_switch2_rumble),
            Kind::Joy => Some(dm_jc1_rumble),
            Kind::Hid if unsafe { hidpad_rumbles(self.handle) != 0 } => Some(dm_hidpad_rumble),
            _ => None,
        }
    }
    fn has_haptics(&self) -> bool {
        self.rumble().is_some()
            || (self.kind == Kind::Gc
                && unsafe {
                    let h = send!(self.handle,c"haptics";Id);
                    let loc = send!(h,c"supportedLocalities";Id);
                    send!(loc,c"count";usize) > 0
                })
    }
    fn lights(&self, player: i32) {
        unsafe {
            if self.kind != Kind::Gc || jc1_gc_unread(self.handle) != 0 {
                return;
            }
            let old = send!(self.handle,c"playerIndex";isize);
            let lit = (0..4).contains(&player);
            send!(self.handle,c"setPlayerIndex:",isize=>if lit{player as isize}else{-1};());
            if lit {
                dm_log(
                    c"controller '%s': player %d lights on".as_ptr(),
                    self.name.borrow().as_ptr(),
                    player + 1,
                )
            } else if (0..4).contains(&old) {
                dm_log(
                    c"controller '%s': player lights off".as_ptr(),
                    self.name.borrow().as_ptr(),
                )
            }
        }
    }
}
impl Registry {
    fn sink(&self, player: i32, sink: Option<Sink>) {
        let Some(slot) = self.sinks.get(player as usize) else {
            return;
        };
        if slot.get().map(|s| s as usize) != sink.map(|s| s as usize) {
            slot.set(sink);
            unsafe { dm_haptics_apple_set_sink(player, sink) }
        }
    }
    fn route(&self, p: Option<&Pad>, player: i32) {
        let sink = p.and_then(Pad::rumble);
        self.sink(player, sink);
        if sink.is_none() {
            unsafe { dm_haptics_apple_controller(player, p.map_or(NIL, |p| p.gc.0)) }
        }
    }
    fn merge_haptics(&self) {
        let current = self.haptic_owner.get();
        if current
            .and_then(|k| self.lookup(k))
            .is_some_and(|d| d.slot.get() >= 0 && d.has_haptics())
        {
            return;
        }
        let devices = self.snapshot();
        let mut pads = devices.iter().filter(|p| p.slot.get() >= 0);
        let target = pads
            .clone()
            .find(|d| d.has_haptics())
            .or_else(|| pads.next());
        let key = target.map(|d| d.key);
        if self.haptic_owner.replace(key) != key {
            self.route(target.map(Rc::as_ref), 0)
        }
    }
    fn connect(&self, p: &Pad) {
        if p.slot.get() >= 0 {
            return;
        }
        unsafe {
            let take = if self.press.get() {
                pad_slot_take_lowest
            } else {
                pad_slot_take
            };
            let slot = take(
                &mut self.slots.borrow_mut(),
                p.owner(),
                p.name.borrow().as_ptr(),
            );
            if slot < 0 {
                dm_log(
                    c"controller '%s': all %d players are taken".as_ptr(),
                    p.name.borrow().as_ptr(),
                    PLAYERS as i32,
                );
                return;
            }
            p.slot.set(slot);
            p.lights(self.player(p));
            self.attach_motion(p);
            self.pro_changed();
            if self.merge.get() {
                self.merge_haptics()
            } else {
                self.route(Some(p), slot)
            }
            self.players();
            dm_log(
                c"controller '%s': player %d".as_ptr(),
                p.name.borrow().as_ptr(),
                self.player(p) + 1,
            );
            controller_panel_refresh();
            front_cp_poll();
            self.notify();
        }
    }
    fn disconnect(&self, p: &Pad) {
        unsafe {
            let slot = p.slot.get();
            if slot >= 0 {
                self.reset_motion(p);
                p.lights(-1)
            }
            pad_slot_free(&mut self.slots.borrow_mut(), p.owner());
            if slot < 0 {
                return;
            }
            p.slot.set(-1);
            self.pro_changed();
            p.input.set(Input::default());
            if matches!(p.kind, Kind::Hid | Kind::Joy | Kind::Switch) {
                self.sink(if self.merge.get() { 0 } else { slot }, None)
            }
            p.sink.set(0);
            if self.merge.get() {
                self.merge_haptics();
                self.publish(p)
            } else {
                dm_haptics_apple_controller(slot, NIL);
                Input::default().send(slot)
            }
            self.players();
            self.touches();
            controller_panel_refresh();
            front_cp_poll();
            if self.focus.get().listening() {
                front_home_poll()
            }
            self.notify()
        }
    }
    fn take_keyboard(&self) {
        if self.own.get() {
            unsafe {
                pad_slot_take(
                    &mut self.slots.borrow_mut(),
                    (&raw const KEYBOARD).cast(),
                    c"keyboard".as_ptr(),
                );
            }
        }
    }
}
#[unsafe(no_mangle)]
extern "C" fn front_controllers_kbd_slot_of(owner: Object) -> i32 {
    PADS.with(|r| {
        if r.merge.get() {
            0
        } else {
            unsafe { pad_slot_of(&r.slots.borrow(), owner) }
        }
    })
}
#[unsafe(no_mangle)]
unsafe extern "C" fn front_controllers_kbd_slot_join(owner: Object, name: Text) -> i32 {
    PADS.with(|r| unsafe {
        let p = pad_slot_take_lowest(&mut r.slots.borrow_mut(), owner, name);
        let name = if name.is_null() {
            c"keyboard".as_ptr()
        } else {
            name
        };
        if p < 0 {
            dm_log(
                c"keyboard '%s': a key pressed, but all %d players are taken".as_ptr(),
                name,
                PLAYERS as i32,
            );
            return -1;
        }
        dm_log(
            c"keyboard '%s': a key pressed: player %d".as_ptr(),
            name,
            p + 1,
        );
        r.players();
        front_cp_poll();
        p
    })
}
#[unsafe(no_mangle)]
extern "C" fn front_controllers_kbd_slot_leave(owner: Object, p: i32) {
    if p < 0 {
        return;
    }
    PADS.with(|r| unsafe {
        pad_slot_free(&mut r.slots.borrow_mut(), owner);
        r.players();
        Input::default().send(p);
        front_cp_poll();
    })
}
#[unsafe(no_mangle)]
extern "C" fn front_controllers_reassign() {
    PADS.with(|r| unsafe {
        if r.merge.get() {
            return;
        }
        let devices = r.snapshot();
        for d in &devices {
            let slot = d.slot.get();
            if slot >= 0 {
                r.reset_motion(d);
                d.lights(-1);
                d.slot.set(-1);
                if matches!(d.kind, Kind::Switch | Kind::Joy | Kind::Hid) {
                    r.sink(slot, None)
                }
                dm_haptics_apple_controller(slot, NIL);
                Input::default().send(slot);
            }
            if d.kind == Kind::Hid {
                d.sink.set(0);
                hidpad_lights(d.handle, -1)
            }
        }
        for p in 0..PLAYERS as i32 {
            dm_haptics_apple_controller(p, NIL);
            dm_haptics_apple_set_sink(p, None);
            dm_motion_clear_hid(p);
            dm_motion_clear_joy(p, 0);
            dm_motion_clear_joy(p, 1);
            clear_joy(p);
            dm_joy_attach(p, 0);
            Input::default().send(p);
        }
        jc1_rumble_clear_all();
        hidpad_rumble_clear_all();
        pad_slots_reset(r.slots.as_ptr());
        for d in &devices {
            let held = d.input.get().buttons;
            let held = if d.kind == Kind::Switch {
                pad_map_apply(controller_button_map().cast(), held)
            } else {
                held
            };
            if held != 0 {
                pad_slot_hold_until_release(&mut r.slots.borrow_mut(), d.owner())
            }
        }
        r.take_keyboard();
        r.press.set(true);
        jc1_sync_all();
        r.players();
        controller_panel_refresh();
        front_cp_poll();
        dm_log(
            c"front end: player slots cleared; press a button on each controller to reassign"
                .as_ptr(),
        );
    })
}
fn clear_joy(p: i32) {
    unsafe {
        dm_joy_set(p, 0, 0, 0, 0);
        dm_joy_set(p, 1, 0, 0, 0)
    }
}
fn captured() -> bool {
    unsafe {
        let mut pad = dm_switch2_pads();
        while let Some(p) = pad.as_ref() {
            if s2_pad_capture(&p.st) != 0 {
                return true;
            }
            pad = p.next;
        }
    }
    false
}
fn handle_name(kind: Kind, h: Id) -> CString {
    unsafe {
        let name = match kind {
            Kind::Joy => jc1pad_name(h),
            Kind::Hid => hidpad_name(h),
            Kind::Gip => gippad_name(h),
            Kind::Switch => (*h.cast::<SwitchPad>()).name.as_ptr(),
            Kind::Gc => unreachable!(),
        };
        CStr::from_ptr(name).to_owned()
    }
}
fn model_for(kind: Kind, name: &CStr) -> CString {
    let prefix = match kind {
        Kind::Hid => "HID",
        Kind::Gip => "USB",
        _ => "Nintendo",
    };
    CString::new(format!("{prefix} / {}", name.to_string_lossy())).unwrap()
}
impl Registry {
    fn attach(&self, kind: Kind, h: Id) -> i32 {
        let name = handle_name(kind, h);
        let model = model_for(kind, &name);
        let p = self.add(kind, h, name, model, "");
        unsafe {
            let wait = match kind {
                Kind::Hid => p.first_press(self),
                Kind::Joy => !self.merge.get(),
                _ => self.press.get() && !self.merge.get(),
            };
            if wait {
                let label = match kind {
                    Kind::Gip => c"USB",
                    Kind::Switch => c"Bluetooth",
                    _ => c"HID",
                };
                let suffix = if self.press.get() && kind != Kind::Joy {
                    c" (DM_PAD_PRESS_TO_JOIN)"
                } else {
                    c""
                };
                dm_log(
                    c"controller '%s' (%s) connected: press a button to play%s".as_ptr(),
                    p.name.borrow().as_ptr(),
                    label.as_ptr(),
                    suffix.as_ptr(),
                );
                front_cp_poll();
            }
            if matches!(kind, Kind::Joy | Kind::Hid) {
                self.read(&p)
            } else if !wait {
                self.connect(&p);
                if kind == Kind::Switch {
                    if p.slot.get() < 0 {
                        self.remove(&p);
                        controller_panel_refresh();
                        self.notify();
                        return 0;
                    }
                    self.read(&p)
                } else if p.slot.get() < 0 {
                    front_cp_poll();
                }
            }
            if p.slot.get() < 0 {
                controller_panel_refresh();
            }
            if kind != Kind::Hid {
                self.notify()
            }
            1
        }
    }
    fn detach(&self, kind: Kind, h: Id) {
        if kind == Kind::Switch {
            self.capture.set(captured())
        }
        if let Some(p) = self.find(kind, h) {
            self.disconnect(&p);
            self.remove(&p);
            unsafe {
                controller_panel_refresh();
                if kind == Kind::Gip {
                    front_cp_poll();
                }
            }
            self.notify();
        }
    }
    fn read(&self, p: &Pad) {
        let h = p.handle;
        let mut input = Input::default();
        let mut buttons = 0;
        let sticks = input.sticks.as_mut_ptr();
        unsafe {
            match p.kind {
                Kind::Gc => {
                    self.read_gc(p, capture(h));
                    return;
                }
                Kind::Hid => hidpad_state(h, &mut buttons, sticks),
                Kind::Gip => gippad_state(h, &mut buttons, sticks, &mut 0),
                Kind::Joy => {
                    if jc1_pad_state(h, &mut buttons, sticks) == 0 {
                        return;
                    }
                    let name = jc1pad_name(h);
                    if CStr::from_ptr(name) != p.name.borrow().as_c_str() {
                        let name = CStr::from_ptr(name).to_owned();
                        let model = model_for(p.kind, &name);
                        p.mapping.set(Mapping::load(&model));
                        p.name.replace(name);
                        p.model.replace(model);
                        controller_panel_refresh();
                    }
                }
                Kind::Switch => {
                    if self.focus.get().listening() {
                        front_home_poll()
                    }
                    if self.focus.get().active() {
                        let cap = captured();
                        if !self.capture.replace(cap) && cap {
                            front_mac_screenshot_take()
                        }
                    }
                    if s2_pad_input(
                        &(*h.cast::<SwitchPad>()).st,
                        &mut buttons,
                        &mut input.sticks,
                    ) == 0
                    {
                        return;
                    }
                }
            }
            input.buttons = buttons
                & if p.kind == Kind::Switch {
                    BACK | u32::MAX as u64
                } else {
                    u32::MAX as u64
                };
            p.input.set(input);
            if matches!(p.kind, Kind::Gip | Kind::Joy) && self.focus.get().listening() {
                front_home_poll()
            }
            if p.slot.get() < 0 {
                let join = match p.kind {
                    Kind::Hid => !p.first_press(self) || self.ready(p, input.buttons),
                    Kind::Gip => self.press.get() && self.ready(p, buttons),
                    Kind::Switch => {
                        self.press.get()
                            && self.ready(p, pad_map_apply(controller_button_map().cast(), buttons))
                    }
                    Kind::Joy => self.merge.get() || buttons != 0,
                    Kind::Gc => false,
                };
                if !join {
                    return;
                }
                self.connect(p);
            }
            if p.kind == Kind::Hid {
                let player = self.player(p);
                hidpad_lights(h, player);
                if player >= 0 && hidpad_rumbles(h) != 0 && p.sink.replace(player + 1) != player + 1
                {
                    if self.merge.get() {
                        self.merge_haptics()
                    } else {
                        self.route(Some(p), player)
                    }
                }
            }
            if p.kind != Kind::Gip || p.slot.get() >= 0 {
                self.publish(p)
            }
        }
    }
}
macro_rules! transport {
    ($kind:ident,$read:ident,$detach:ident) => {
        #[unsafe(no_mangle)]
        extern "C" fn $read(h: Id) {
            PADS.with(|r| {
                if let Some(p) = r.find(Kind::$kind, h) {
                    r.read(&p)
                }
            })
        }
        #[unsafe(no_mangle)]
        extern "C" fn $detach(h: Id) {
            PADS.with(|r| r.detach(Kind::$kind, h))
        }
    };
}
transport!(Hid, hidpad_read, hidpad_detach);
transport!(Gip, gippad_read, gippad_detach);
transport!(Joy, jc1pad_read, jc1pad_detach);
transport!(Switch, s2pad_read, s2pad_detach);
#[unsafe(no_mangle)]
extern "C" fn hidpad_attach(h: Id) {
    PADS.with(|r| r.attach(Kind::Hid, h));
}
#[unsafe(no_mangle)]
extern "C" fn gippad_attach(h: Id) {
    PADS.with(|r| r.attach(Kind::Gip, h));
}
#[unsafe(no_mangle)]
extern "C" fn jc1pad_attach(h: Id) {
    PADS.with(|r| r.attach(Kind::Joy, h));
}
extern "C" fn s2pad_attach(h: Id) -> i32 {
    PADS.with(|r| r.attach(Kind::Switch, h))
}
fn player(kind: Kind, h: Id) -> i32 {
    PADS.with(|r| {
        if r.merge.get() && kind != Kind::Hid {
            0
        } else {
            r.find(kind, h).map_or(-1, |p| r.player(&p))
        }
    })
}
#[unsafe(no_mangle)]
extern "C" fn hidpad_player(h: Id) -> i32 {
    player(Kind::Hid, h)
}
#[unsafe(no_mangle)]
extern "C" fn jc1pad_player(h: Id) -> i32 {
    player(Kind::Joy, h)
}
extern "C" fn s2pad_player(h: Id) -> i32 {
    player(Kind::Switch, h)
}
#[unsafe(no_mangle)]
extern "C" fn jc1pad_blocked() -> i32 {
    PADS.with(|r| (!r.focus.get().active()).into())
}
#[unsafe(no_mangle)]
extern "C" fn hidpad_models_changed() {
    PADS.with(|r| r.changed(NIL))
}
#[unsafe(no_mangle)]
extern "C" fn jc1_models_changed() {
    hidpad_models_changed()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hidpad_motion(h: Id, acc: *const f32, rot: *const f32, ns: u64) {
    PADS.with(|r| {
        if r.focus.get().active()
            && !r.merge.get()
            && let Some(d) = r.find(Kind::Hid, h)
            && d.slot.get() >= 0
            && d.mapping.get().gyro
        {
            unsafe { dm_motion_set_hid(d.slot.get(), acc, rot, ns) }
        }
    })
}
#[unsafe(no_mangle)]
extern "C" fn hidpad_can_compare(c: Id) -> i32 {
    PADS.with(|r| unsafe {
        let f = r.focus.get();
        (!f.app_out
            && !f.window_out
            && f.active()
            && !send!(send!(c,c"input";Id),c"elementValueDidChangeHandler";Id).is_null())
        .into()
    })
}

unsafe extern "C" {
    fn objc_retain(x: Id) -> Id;
    fn objc_getProtocol(name: Text) -> Id;
    static GCInputButtonA: Id;
    static GCInputButtonB: Id;
    static GCInputButtonX: Id;
    static GCInputButtonY: Id;
    static GCInputLeftThumbstickButton: Id;
    static GCInputRightThumbstickButton: Id;
    static GCInputLeftShoulder: Id;
    static GCInputRightShoulder: Id;
    static GCInputLeftTrigger: Id;
    static GCInputRightTrigger: Id;
    static GCInputButtonMenu: Id;
    static GCInputButtonOptions: Id;
    static GCInputDirectionPad: Id;
    static GCInputXboxPaddleOne: Id;
    static GCInputXboxPaddleTwo: Id;
    static GCInputXboxPaddleThree: Id;
    static GCInputXboxPaddleFour: Id;
    static GCInputLeftPaddle: Id;
    static GCInputRightPaddle: Id;
    static GCInputDualShockTouchpadButton: Id;
    static GCInputButtonHome: Id;
    static GCInputButtonShare: Id;
    static GCInputLeftThumbstick: Id;
    static GCInputRightThumbstick: Id;
    fn GCInputBackLeftButton(position: isize) -> Id;
    fn GCInputBackRightButton(position: isize) -> Id;
    static GCControllerDidConnectNotification: Id;
    static GCControllerDidDisconnectNotification: Id;
    static NSApplicationDidResignActiveNotification: Id;
    static NSApplicationDidBecomeActiveNotification: Id;
    static _NSConcreteStackBlock: [Id; 32];
    static _dispatch_main_q: u8;
    fn dispatch_async_f(queue: Id, context: Id, handler: unsafe extern "C" fn(Id));
}
// The framework copies these stack blocks. Only integer identities are
// captured. GC's input, legacy Home and gyro handlers run on the main queue.
#[repr(C)]
struct Block {
    isa: Id,
    flags: i32,
    reserved: i32,
    invoke: *const c_void,
    descriptor: *const [usize; 2],
    key: usize,
    generation: usize,
}
impl Block {
    fn new(invoke: Object, key: usize) -> Self {
        static DESC: [usize; 2] = [0, size_of::<Block>()];
        Self {
            isa: (&raw const _NSConcreteStackBlock).cast_mut().cast(),
            flags: 0,
            reserved: 0,
            invoke,
            descriptor: &DESC,
            key,
            generation: 0,
        }
    }
}
fn main_queue() -> Id {
    (&raw const _dispatch_main_q).cast_mut().cast()
}
fn gc_class() -> Id {
    unsafe { objc_getClass(c"GCController".as_ptr()) }
}
fn gamepad(c: Id) -> Id {
    unsafe { send!(c,c"extendedGamepad";Id) }
}
fn profile(c: Id) -> Id {
    unsafe { send!(send!(c,c"physicalInputProfile";Id),c"buttons";Id) }
}
fn capture(c: Id) -> Id {
    unsafe { send!(send!(c,c"input";Id),c"capture";Id) }
}
fn get(values: Id, name: Id) -> Id {
    unsafe { send!(values,c"objectForKeyedSubscript:",Id=>name;Id) }
}
fn pressed(input: Id) -> bool {
    unsafe { send!(input,c"isPressed";bool) }
}
fn axes(stick: Id) -> [f32; 2] {
    unsafe {
        [
            send!(send!(stick,c"xAxis";Id),c"value";f32),
            send!(send!(stick,c"yAxis";Id),c"value";f32),
        ]
    }
}
fn text_or(obj: Id, default: &CStr) -> CString {
    unsafe {
        let s = send!(obj,c"UTF8String";Text);
        if s.is_null() {
            default.to_owned()
        } else {
            CStr::from_ptr(s).to_owned()
        }
    }
}
fn keep_system(c: Id) {
    unsafe {
        let buttons = profile(c);
        for name in [GCInputButtonHome, GCInputButtonShare] {
            send!(get(buttons,name),c"setPreferredSystemGestureState:",isize=>2;())
        }
    }
}
fn gc_buttons(state: Id, labels: bool) -> u64 {
    unsafe {
        let buttons = send!(state,c"buttons";Id);
        let mut mask = 0;
        let bit = |name| send!(get(buttons,name),c"pressedInput";Id);
        for (i, name) in [
            GCInputButtonA,
            GCInputButtonB,
            GCInputButtonX,
            GCInputButtonY,
            GCInputLeftThumbstickButton,
            GCInputRightThumbstickButton,
            GCInputLeftShoulder,
            GCInputRightShoulder,
            GCInputLeftTrigger,
            GCInputRightTrigger,
            GCInputButtonMenu,
            GCInputButtonOptions,
        ]
        .into_iter()
        .enumerate()
        {
            let input = bit(name);
            let down = if matches!(i, 8 | 9)
                && send!(input,c"conformsToProtocol:",Id=>objc_getProtocol(c"GCLinearInput".as_ptr());bool)
            {
                send!(input,c"value";f32) > 0.25
            } else {
                pressed(input)
            };
            if down {
                mask |= 1u64 << if i < 4 && !labels { i ^ 1 } else { i }
            }
        }
        let pad = get(send!(state,c"dpads";Id), GCInputDirectionPad);
        for (i, key) in [
            send!(pad,c"left";Id),
            send!(pad,c"up";Id),
            send!(pad,c"right";Id),
            send!(pad,c"down";Id),
        ]
        .into_iter()
        .enumerate()
        {
            if pressed(key) {
                mask |= 1u64 << (12 + i)
            }
        }
        for (i, name) in [
            (16, GCInputXboxPaddleOne),
            (17, GCInputXboxPaddleTwo),
            (18, GCInputXboxPaddleThree),
            (19, GCInputXboxPaddleFour),
            (16, GCInputBackLeftButton(0)),
            (17, GCInputBackRightButton(0)),
            (18, GCInputBackLeftButton(1)),
            (19, GCInputBackRightButton(1)),
            (16, GCInputLeftPaddle),
            (17, GCInputRightPaddle),
            (21, GCInputDualShockTouchpadButton),
            (22, GCInputButtonHome),
            (23, GCInputButtonShare),
        ] {
            if pressed(bit(name)) {
                mask |= 1u64 << i
            }
        }
        mask
    }
}
fn gc_stick([x, y]: [f32; 2], right: i32) -> [i32; 2] {
    let (mut a, mut b) = (0., 0.);
    unsafe {
        let pct = stick_deadzone_env(right);
        let dz = if pct < 0 { 0.10 } else { pct as f32 / 100. };
        stick_deadzone_apply_f(x, y, dz, &mut a, &mut b)
    }
    [a, b].map(|v| (v * 32767.).round_ties_even() as i32)
}
impl Registry {
    fn read_gc(&self, p: &Pad, state: Id) {
        unsafe {
            if send!(state,c"lastEventTimestamp";f64) <= p.gate.get() {
                return;
            }
            let buttons = gc_buttons(state, p.labelled || self.letters.get());
            let dpads = send!(state,c"dpads";Id);
            let left = axes(get(dpads, GCInputLeftThumbstick));
            let right = axes(get(dpads, GCInputRightThumbstick));
            let [lx, ly] = gc_stick(left, 0);
            let [rx, ry] = gc_stick(right, 1);
            let mut input = Input {
                buttons,
                sticks: [lx, ly, rx, ry],
            };
            p.input.set(input);
            if p.slot.get() < 0 {
                if !self.ready(p, buttons)
                    && (self.press.get() || input.sticks.iter().all(|n| n.unsigned_abs() < 4096))
                {
                    return;
                }
                self.connect(p);
            }
            if p.is_pro
                && p.slot.get() >= 0
                && pro_sticks_enabled() != 0
                && hidpad_gc_unread(p.handle) == 0
            {
                let nz = [left[0], left[1], right[0], right[1]].map(|v| i32::from(v != 0.));
                dm_pro_sticks(self.player(p), nz.as_ptr(), input.sticks.as_mut_ptr());
                p.input.set(input)
            }
            if !self.focus.get().listening() {
                p.input.set(Input::default())
            } else if p.slot.get() >= 0 {
                front_home_poll()
            }
            self.publish(p);
        }
    }
    fn add_gc(&self, c: Id) {
        unsafe {
            let name = text_or(send!(c,c"vendorName";Id), c"Game Controller");
            let category = text_or(send!(c,c"productCategory";Id), c"Extended Gamepad");
            let category = category.to_string_lossy();
            let model = CString::new(format!("{} / {category}", name.to_string_lossy())).unwrap();
            let d = self.add(Kind::Gc, c, name, model, &category);
            if send!(c,c"playerIndex";isize) != -1 {
                d.lights(-1)
            }
            keep_system(c);
            let input = send!(c,c"input";Id);
            send!(input,c"setQueue:",Id=>main_queue();());
            let initial = send!(input,c"capture";Id);
            d.gate.set(
                send!(initial,c"lastEventTimestamp";f64) + send!(initial,c"lastEventLatency";f64),
            );
            let home = Block::new(home_changed as Object, d.key);
            let share = Block::new(share_changed as Object, d.key);
            let elements = Block::new(element_changed as Object, d.key);
            send!(send!(gamepad(c),c"buttonHome";Id),c"setPressedChangedHandler:",*const Block=>&home;());
            send!(get(profile(c),GCInputButtonShare),c"setPressedChangedHandler:",*const Block=>&share;());
            send!(input,c"setElementValueDidChangeHandler:",*const Block=>&elements;());
        }
    }
    fn changed(&self, gone: Id) {
        unsafe {
            let now = send!(gc_class(),c"controllers";Id);
            let n = send!(now,c"count";usize);
            if !self.merge.get() {
                hidpad_twins_eval(gone);
                hidpad_twins_release()
            }
            for p in self.snapshot().iter().filter(|p| p.kind == Kind::Gc) {
                let c = p.handle;
                if c == gone
                    || !send!(now,c"containsObject:",Id=>c;bool)
                    || jc1_gc_unread(c) != 0
                    || hidpad_gc_unread(c) != 0
                {
                    send!(send!(gamepad(c),c"buttonHome";Id),c"setPressedChangedHandler:",Id=>NIL;());
                    send!(get(profile(c),GCInputButtonShare),c"setPressedChangedHandler:",Id=>NIL;());
                    send!(send!(c,c"input";Id),c"setElementValueDidChangeHandler:",Id=>NIL;());
                    self.disconnect(p);
                    self.remove(p)
                }
            }
            for i in 0..n {
                let c = send!(now,c"objectAtIndex:",usize=>i;Id);
                if c == gone {
                    continue;
                }
                if jc1_gc_unread(c) != 0 {
                    keep_system(c)
                } else if !gamepad(c).is_null() {
                    if hidpad_gc_unread(c) != 0 {
                        keep_system(c)
                    } else if self.find(Kind::Gc, c).is_none() {
                        self.add_gc(c)
                    }
                }
            }
            self.pro_changed();
            controller_panel_refresh();
            self.notify();
            if !self.merge.get() {
                hidpad_twins_take(gone)
            }
            hidpad_retry()
        }
    }
    fn pro_changed(&self) {
        let mut counts = [0; 3];
        let mut players = [-1; 3];
        let mut pro = NIL;
        unsafe {
            for p in self.devices.borrow().iter().filter(|p| p.kind == Kind::Gc) {
                let c = p.handle;
                if hidpad_gc_unread(c) != 0 || jc1_gc_unread(c) != 0 {
                    continue;
                }
                let category = send!(send!(c,c"productCategory";Id),c"UTF8String";Text);
                let vendor = send!(send!(c,c"vendorName";Id),c"UTF8String";Text);
                let index = pro_model_of_controller(category, vendor) as usize;
                if index < 3 {
                    counts[index] += 1;
                    players[index] = self.player(p);
                    if index == 0 {
                        pro = c
                    }
                }
            }
            self.previous
                .set(self.pro.replace(if counts[0] == 1 { pro } else { NIL }));
            dm_motion_pro_players(counts.as_ptr(), players.as_ptr());
            self.previous.set(NIL);
        }
    }
    fn pro_player(&self, c: Id, player: i32) -> Option<Rc<Pad>> {
        self.find(Kind::Gc, c).filter(|p| self.player(p) == player)
    }
    fn reset_motion(&self, p: &Pad) {
        let player = self.player(p);
        if player < 0 {
            return;
        }
        p.gyro.set(Gyro::default());
        unsafe {
            if p.kind == Kind::Hid && hidpad_full(p.handle) != 0 {
                dm_motion_clear_hid(player)
            }
            if p.kind == Kind::Gc {
                let m = send!(p.handle,c"motion";Id);
                send!(m,c"setValueChangedHandler:",Id=>NIL;());
                if send!(m,c"sensorsRequireManualActivation";bool) {
                    send!(m,c"setSensorsActive:",bool=>false;())
                }
                dm_motion_clear(player);
            } else if !self.merge.get() {
                dm_pad_motion(player, null())
            }
        }
    }
    fn attach_motion(&self, p: &Pad) {
        if p.kind != Kind::Gc
            || p.slot.get() < 0
            || !self.focus.get().active()
            || !p.mapping.get().gyro
            || !env_on(c"DM_MOTION", true)
        {
            return;
        }
        unsafe {
            dm_motion_clear(self.player(p));
            let m = send!(p.handle,c"motion";Id);
            if !send!(m,c"hasRotationRate";bool) {
                return;
            }
            if send!(m,c"sensorsRequireManualActivation";bool) {
                send!(m,c"setSensorsActive:",bool=>true;())
            }
            let mut block = Block::new(motion_changed as Object, p.key);
            block.generation = self.generation();
            p.gyro.set(Gyro {
                generation: block.generation,
                ..Gyro::default()
            });
            send!(m,c"setValueChangedHandler:",*const Block=>&block;());
        }
    }
    fn recenter(&self, p: &Pad) {
        self.reset_motion(p);
        self.attach_motion(p)
    }
}
#[repr(C)]
struct Vector([f64; 3]);
unsafe extern "C" fn motion_changed(block: &Block, m: Id) {
    PADS.with(|r| unsafe {
        let Some(p) = r.lookup(block.key) else { return };
        let mut gyro = p.gyro.get();
        if block.generation != gyro.generation || p.slot.get() < 0 {
            return;
        }
        let raw = send!(m,c"rotationRate";Vector).0;
        let rot = raw.map(|v| v as f32);
        // A reported capability alone does not establish a live gyro.
        if !gyro.live {
            if !rot.iter().all(|v| v.is_finite()) {
                return;
            }
            let Some(first) = gyro.first else {
                gyro.first = Some(raw);
                p.gyro.set(gyro);
                return;
            };
            if first == raw {
                return;
            }
            gyro.live = true;
            p.gyro.set(gyro)
        }
        let acc = if send!(m,c"hasGravityAndUserAcceleration";bool) {
            let g = send!(m,c"gravity";Vector).0;
            let a = send!(m,c"userAcceleration";Vector).0;
            std::array::from_fn(|i| g[i] + a[i])
        } else {
            send!(m,c"acceleration";Vector).0
        }
        .map(|v| v as f32);
        dm_motion_set(r.player(&p), acc.as_ptr(), rot.as_ptr())
    })
}
unsafe extern "C" fn home_changed(block: &Block, _: Id, _: f32, _: bool) {
    PADS.with(|r| unsafe {
        if let Some(p) = r.lookup(block.key) {
            hidpad_gc_event(p.handle);
            if r.focus.get().listening() {
                if p.slot.get() < 0 {
                    r.read(&p)
                } else {
                    front_home_poll()
                }
            }
        }
    })
}
unsafe extern "C" fn share_changed(_: &Block, _: Id, _: f32, down: bool) {
    if down {
        unsafe { dispatch_async_f(main_queue(), NIL, screenshot) }
    }
}
unsafe extern "C" fn screenshot(_: Id) {
    if jc1pad_blocked() == 0 {
        unsafe { front_mac_screenshot_take() }
    }
}
unsafe extern "C" fn element_changed(block: &Block, input: Id, _: Id) {
    PADS.with(|r| unsafe {
        if let Some(p) = r.lookup(block.key) {
            hidpad_gc_event(p.handle);
            r.read_gc(&p, send!(input,c"capture";Id))
        }
    })
}
extern "C" fn pro_changed() {
    PADS.with(Registry::pro_changed)
}
fn readable(c: Id) -> bool {
    unsafe { !gamepad(c).is_null() && hidpad_gc_unread(c) == 0 && jc1_gc_unread(c) == 0 }
}
unsafe extern "C" fn pro_sticks(player: i32, nz: *mut i32) -> i32 {
    PADS.with(|r|unsafe{
        let c=r.pro.get();
        if r.pro_player(c,player).is_none() || !readable(c){return 0}
        let g=gamepad(c);let input=send!(c,c"input";Id);
        let dpads=if send!(input,c"respondsToSelector:",Id=>sel_registerName(c"unmappedInput".as_ptr());bool){
            send!(send!(input,c"unmappedInput";Id),c"dpads";Id)
        }else{NIL};
        let sticks=[send!(g,c"leftThumbstick";Id),send!(g,c"rightThumbstick";Id)];
        for (i,name) in [GCInputLeftThumbstick,GCInputRightThumbstick].into_iter().enumerate(){
            let mapped=axes(sticks[i]);let raw=axes(get(dpads,name));
            for j in 0..2{*nz.add(i*2+j)=(mapped[j]!=0. || raw[j]!=0.).into()}
        }
        1
    })
}
extern "C" fn pro_stick_changed(player: i32) {
    PADS.with(|r| {
        let p = r
            .pro_player(r.pro.get(), player)
            .or_else(|| r.pro_player(r.previous.get(), player));
        if let Some(p) = p
            && readable(p.handle)
        {
            r.read(&p)
        }
    })
}

#[derive(Default)]
struct Buttons {
    home: i32,
    a: i32,
    b: i32,
    can: i32,
}
impl Pad {
    fn physical_buttons(&self, applet: bool) -> Buttons {
        let mut out = Buttons::default();
        let mut mask = 0;
        let mut sticks = [0; 4];
        unsafe {
            match self.kind {
                Kind::Gc => {
                    let g = gamepad(self.handle);
                    out.can = (!g.is_null()).into();
                    out.home = pressed(send!(g,c"buttonHome";Id)).into();
                    out.a = pressed(send!(g,c"buttonA";Id)).into();
                    out.b = pressed(send!(g,c"buttonB";Id)).into();
                }
                Kind::Gip => {
                    gippad_state(self.handle, &mut mask, sticks.as_mut_ptr(), &mut out.home);
                    out.can = 1
                }
                Kind::Joy => jc1pad_buttons(
                    self.handle,
                    &mut out.home,
                    &mut out.a,
                    &mut out.b,
                    &mut out.can,
                ),
                Kind::Switch => {
                    let st = &(*self.handle.cast::<SwitchPad>()).st;
                    out.can = (st.pro.have != 0 || st.right.have != 0).into();
                    out.home = s2_pad_home(st);
                    s2_pad_ab(st, &mut out.a, &mut out.b);
                }
                Kind::Hid if applet => hidpad_state(self.handle, &mut mask, sticks.as_mut_ptr()),
                Kind::Hid => (),
            }
        }
        out.a |= (mask & 1) as i32;
        out.b |= ((mask >> 1) & 1) as i32;
        out
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn front_controllers_quit_buttons(
    home: *mut i32,
    a: *mut i32,
    b: *mut i32,
    can: *mut i32,
) -> Id {
    PADS.with(|r| unsafe {
        let mut out = Buttons::default();
        let mut holder: Id = NIL;
        if r.focus.get().listening() {
            for p in r.devices.borrow().iter().filter(|p| p.slot.get() >= 0) {
                let v = p.physical_buttons(false);
                if holder.is_null() && v.home != 0 {
                    holder = p.gc.0
                }
                out.home |= v.home;
                out.a |= v.a;
                out.b |= v.b;
                out.can |= v.can;
            }
        }
        *home = out.home;
        *a = out.a;
        *b = out.b;
        if !can.is_null() {
            *can = out.can
        }
        holder
    })
}
#[unsafe(no_mangle)]
unsafe extern "C" fn front_controllers_applet_buttons(a: *mut i32, b: *mut i32) {
    PADS.with(|r| unsafe {
        *a = 0;
        *b = 0;
        for p in r.devices.borrow().iter() {
            let v = p.physical_buttons(true);
            *a |= v.a;
            *b |= v.b;
        }
    })
}
#[unsafe(no_mangle)]
unsafe extern "C" fn front_controllers_menu_dirs(up: *mut i32, down: *mut i32) {
    PADS.with(|r| unsafe {
        *up = 0;
        *down = 0;
        if !r.focus.get().listening() {
            return;
        }
        for p in r.devices.borrow().iter().filter(|p| p.slot.get() >= 0) {
            let input = p.input.get();
            *up |= i32::from(input.buttons & (1 << 13) != 0 || input.sticks[1] > 16383);
            *down |= i32::from(input.buttons & (1 << 15) != 0 || input.sticks[1] < -16383);
            if p.kind == Kind::Gc {
                let g = gamepad(p.handle);
                let d = send!(g,c"dpad";Id);
                let y = axes(send!(g,c"leftThumbstick";Id))[1];
                *up |= i32::from(pressed(send!(d,c"up";Id)) || y > 0.5);
                *down |= i32::from(pressed(send!(d,c"down";Id)) || y < -0.5);
            }
        }
    })
}
impl Registry {
    fn monitor(&self) {
        let focus = self.focus.get();
        unsafe {
            send!(gc_class(),c"setShouldMonitorBackgroundEvents:",bool=>focus.background && focus.active();())
        }
    }
    fn update(&self, f: Focus) {
        let was = self.focus.replace(f).active();
        let active = f.active();
        self.monitor();
        unsafe {
            dm_haptics_apple_hold((!active).into());
            dm_motion_pro_active(active.into());
            dm_switch2_active(active.into());
            dm_jc1_active(active.into());
            if !active {
                self.capture.set(false);
                self.mouse.set(None);
                for p in self.snapshot() {
                    self.reset_motion(&p);
                    if !f.listening() {
                        p.input.set(Input::default())
                    }
                    self.publish(&p);
                    if matches!(p.kind, Kind::Joy | Kind::Switch) && p.slot.get() >= 0 {
                        clear_joy(self.player(&p))
                    }
                }
                self.touches()
            } else if !was {
                for p in self.snapshot().into_iter().filter(|p| p.slot.get() >= 0) {
                    self.attach_motion(&p);
                    self.read(&p)
                }
                front_home_poll()
            }
        }
    }
}
macro_rules! focus {
    ($name:ident,$field:ident,$value:expr,$check:expr) => {
        #[unsafe(no_mangle)]
        extern "C" fn $name(active: i32) {
            PADS.with(|r| {
                let mut f = r.focus.get();
                let v = (active != 0) == $value;
                if !$check || f.$field != v {
                    f.$field = v;
                    r.update(f)
                }
            })
        }
    };
}
focus!(front_controllers_focus, app_out, false, false);
focus!(front_controllers_window, window_out, false, false);
focus!(front_controllers_miniaturized, mini, true, false);
focus!(front_controllers_modal, modal, true, false);
focus!(front_controllers_quit_prompt, quit, true, true);
focus!(front_controllers_applet, applet, true, true);

// Upstream retired the direct Triton driver. Its manager still signals
// hotplug and filters malformed and vendor-report collections before generic
// HID admission. GameController keeps ownership, including of native fallback.
type Match = unsafe extern "C" fn(Id, i32, Id, Id);
unsafe extern "C" {
    fn CFRelease(o: Object);
    fn CFGetTypeID(o: Object) -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFNumberGetValue(o: Object, kind: isize, value: Id) -> u8;
    fn CFRunLoopGetMain() -> Id;
    static kCFRunLoopCommonModes: Object;
    fn IOHIDManagerCreate(alloc: Object, options: u32) -> Id;
    fn IOHIDManagerSetDeviceMatchingMultiple(m: Id, arr: Object);
    fn IOHIDManagerRegisterDeviceMatchingCallback(m: Id, cb: Option<Match>, ctx: Id);
    fn IOHIDManagerRegisterDeviceRemovalCallback(m: Id, cb: Option<Match>, ctx: Id);
    fn IOHIDManagerScheduleWithRunLoop(m: Id, rl: Id, mode: Object);
    fn IOHIDManagerOpen(m: Id, flags: u32) -> i32;
    fn IOHIDDeviceGetProperty(d: Object, k: Object) -> Object;
    fn IOHIDDeviceCopyMatchingElements(d: Object, dict: Object, opts: u32) -> Id;
    fn IOHIDDeviceGetService(d: Id) -> u32;
    fn IOHIDElementGetType(e: Id) -> u32;
    fn IOHIDElementGetReportID(e: Id) -> u32;
    fn IOHIDElementGetReportSize(e: Id) -> u32;
    fn IOHIDElementGetReportCount(e: Id) -> u32;
    fn IOHIDElementIsArray(e: Id) -> u8;
    fn IORegistryEntryGetRegistryEntryID(service: u32, out: *mut u64) -> i32;
    fn IOObjectConformsTo(service: u32, class: Text) -> u32;
    fn IOObjectRetain(service: u32) -> i32;
    fn IOObjectRelease(service: u32) -> i32;
    fn IORegistryEntryGetParentEntry(service: u32, plane: Text, parent: *mut u32) -> i32;
    fn CFStringGetTypeID() -> usize;
    fn IORegistryEntrySearchCFProperty(
        entry: u32,
        plane: Text,
        key: Object,
        alloc: Object,
        opts: u32,
    ) -> Object;
}
fn number(v: Object) -> isize {
    let mut n = -1isize;
    unsafe {
        if !v.is_null() && CFGetTypeID(v) == CFNumberGetTypeID() {
            CFNumberGetValue(v, 10, (&raw mut n).cast());
        }
    }
    n
}
fn hid_number(h: Id, key: &CStr) -> isize {
    unsafe { number(IOHIDDeviceGetProperty(h, string(key))) }
}
fn protocol(h: Id) -> Option<bool> {
    unsafe {
        let elems = IOHIDDeviceCopyMatchingElements(h, null(), 0);
        if elems.is_null() {
            return None;
        }
        let mut bits = [0u64; 3];
        for i in 0..send!(elems,c"count";usize) {
            let e = send!(elems,c"objectAtIndex:",usize=>i;Id);
            if !(1..=4).contains(&IOHIDElementGetType(e)) {
                continue;
            }
            let slot = match IOHIDElementGetReportID(e) {
                0x42 => 0,
                0x45 => 1,
                0x47 => 2,
                _ => continue,
            };
            let count = if IOHIDElementIsArray(e) != 0 {
                IOHIDElementGetReportCount(e)
            } else {
                1
            };
            bits[slot] = bits[slot]
                .saturating_add(u64::from(IOHIDElementGetReportSize(e)) * u64::from(count));
        }
        CFRelease(elems);
        Some(bits.iter().any(|v| *v >= 45 * 8))
    }
}
// Each Puck port is a separate controller. The receiver itself cannot
// identify one. For Bluetooth use only the OS physical ID, never a serial.
fn steam_identity(h: Id, puck: bool) -> bool {
    unsafe {
        let class = if puck {
            c"IOUSBHostInterface"
        } else {
            c"IOUSBHostDevice"
        };
        let mut entry = IOHIDDeviceGetService(h);
        IOObjectRetain(entry);
        for _ in 0..64 {
            if entry == 0 {
                break;
            }
            if IOObjectConformsTo(entry, class.as_ptr()) != 0 {
                let mut id = 0;
                IORegistryEntryGetRegistryEntryID(entry, &mut id);
                IOObjectRelease(entry);
                return id != 0;
            }
            let mut parent = 0;
            IORegistryEntryGetParentEntry(entry, c"IOService".as_ptr(), &mut parent);
            IOObjectRelease(entry);
            entry = parent;
        }
        if entry != 0 {
            IOObjectRelease(entry);
        }
        let id = IOHIDDeviceGetProperty(h, string(c"PhysicalDeviceUniqueID"));
        !id.is_null()
            && CFGetTypeID(id) == CFStringGetTypeID()
            && send!(id.cast_mut(), c"length"; usize) > 0
    }
}
#[unsafe(no_mangle)]
extern "C" fn hidpad_available(h: Id) -> i32 {
    unsafe {
        let vid = hid_number(h, c"VendorID");
        let pid = hid_number(h, c"ProductID");
        if vid == 0x057e && matches!(pid, 0x2006 | 0x2007) && jc1_manager_active() != 0 {
            return 0;
        }
        if vid != 0x28de
            || !(0x1302..=0x1305).contains(&pid)
            || PADS.with(|r| r.steam.get().is_null())
        {
            return 1;
        }
        let service = IOHIDDeviceGetService(h);
        let mut id = 0;
        IORegistryEntryGetRegistryEntryID(service, &mut id);
        let page = hid_number(h, c"PrimaryUsagePage");
        let usage = hid_number(h, c"PrimaryUsage");
        if id == 0 || page < 0 || usage < 0 {
            return 0;
        }
        let gamepad = page == 1 && matches!(usage, 4 | 5);
        let report = protocol(h);
        let v = IORegistryEntrySearchCFProperty(
            service,
            c"IOService".as_ptr(),
            string(c"bInterfaceNumber"),
            null(),
            3,
        );
        let iface = number(v);
        if !v.is_null() {
            CFRelease(v)
        }
        let puck = pid >= 0x1304;
        let unknown = puck && iface < 0;
        if unknown && (!gamepad || report == Some(true)) {
            return 0;
        }
        let vendor = report == Some(true) && (!puck || (2..=5).contains(&iface));
        if !vendor && !gamepad && !send!(gc_class(),c"supportsHIDDevice:",Id=>h;bool) {
            return 0;
        }
        if unknown || !steam_identity(h, puck) {
            dm_log(c"[RED] Steam Controller HID has no stable physical identity; retaining fallback input.".as_ptr());
        }
        (report.is_some() && !vendor).into()
    }
}
unsafe extern "C" fn added(_: Id, result: i32, _: Id, _: Id) {
    if result == 0 {
        hidpad_models_changed()
    }
}
unsafe extern "C" fn removed(_: Id, _: i32, _: Id, _: Id) {
    hidpad_models_changed();
    unsafe { controller_panel_refresh() }
}
fn watch_steam(r: &Registry) {
    if env_is(c"DM_STEAM_HID", c"0") {
        return;
    }
    unsafe {
        let m = IOHIDManagerCreate(null(), 8);
        if m.is_null() {
            return;
        }
        r.steam.set(m);
        let matches = send!(objc_getClass(c"NSMutableArray".as_ptr()),c"array";Id);
        for pid in 0x1302..=0x1305 {
            let dict = send!(objc_getClass(c"NSMutableDictionary".as_ptr()),c"dictionary";Id);
            for (key, v) in [(c"VendorID", 0x28de), (c"ProductID", pid)] {
                let num = send!(objc_getClass(c"NSNumber".as_ptr()),c"numberWithInt:",i32=>v;Id);
                send!(dict,c"setObject:forKey:",Id=>num,Id=>string(key);());
            }
            send!(matches,c"addObject:",Id=>dict;());
        }
        IOHIDManagerSetDeviceMatchingMultiple(m, matches);
        IOHIDManagerRegisterDeviceMatchingCallback(m, Some(added), NIL);
        IOHIDManagerRegisterDeviceRemovalCallback(m, Some(removed), NIL);
        IOHIDManagerScheduleWithRunLoop(m, CFRunLoopGetMain(), kCFRunLoopCommonModes);
        let status = IOHIDManagerOpen(m, 0);
        if status != 0 {
            dm_log(c"[RED] Steam Controller HID access unavailable (0x%x); check macOS Input Monitoring permissions".as_ptr(),status)
        }
    }
}
unsafe extern "C" fn notify(block: &Block, n: Id) {
    unsafe {
        if block.key >= 2 {
            front_controllers_focus((block.key == 3).into());
            return;
        }
        let c = send!(n,c"object";Id);
        let gone = if block.key == 0 {
            hidpad_gc_connected(c);
            NIL
        } else {
            hidpad_gc_disconnected(c);
            c
        };
        PADS.with(|r| r.changed(gone))
    }
}
fn observe(name: Id, key: usize) {
    unsafe {
        let center = send!(objc_getClass(c"NSNotificationCenter".as_ptr()),c"defaultCenter";Id);
        let queue = send!(objc_getClass(c"NSOperationQueue".as_ptr()),c"mainQueue";Id);
        let b = Block::new(notify as Object, key);
        send!(center,c"addObserverForName:object:queue:usingBlock:",Id=>name,Id=>NIL,Id=>queue,*const Block=>&b;Id);
    }
}
#[unsafe(no_mangle)]
extern "C" fn front_controllers_start() {
    PADS.with(|r| unsafe {
        controller_panel_start();
        let merge = env_on(c"DM_PAD_MERGE", false);
        r.merge.set(merge);
        r.own.set(!merge && env_is(c"DM_KBD_PLAYER", c"own"));
        r.press.set(!merge && env_on(c"DM_PAD_PRESS_TO_JOIN", false));
        let letters = getenv(c"DM_PAD_LETTERS".as_ptr());
        r.letters.set(!letters.is_null() && atoi(letters) > 0);
        let background = env_on(c"DM_PAD_BACKGROUND", false);
        r.focus.set(Focus {
            background,
            ..r.focus.get()
        });
        if r.press.get() {
            dm_log(
                c"front end: a controller becomes a player at its first button press, the lowest player free (DM_PAD_PRESS_TO_JOIN)".as_ptr(),
            );
        }
        if r.letters.get() {
            dm_log(
                c"front end: non-Nintendo face buttons mapped by Xbox letters (DM_PAD_LETTERS)".as_ptr(),
            );
        }
        if background {
            dm_log(
                c"front end: controllers stay active out of focus (DM_PAD_BACKGROUND); minimizing still releases them".as_ptr(),
            );
        }
        let (left, right) = (stick_deadzone_env(0), stick_deadzone_env(1));
        if left >= 0 || right >= 0 {
            dm_log(
                c"front end: controller stick deadzone override: L=%d%% R=%d%% (-1 keeps backend default)".as_ptr(),
                left,
                right,
            );
        }
        r.take_keyboard();
        watch_steam(r);
        observe(GCControllerDidConnectNotification, 0);
        observe(GCControllerDidDisconnectNotification, 1);
        dm_jc1_start(merge.into());
        r.changed(NIL);
        hidpad_start();
        gippad_start();
        // The transport copies this table synchronously, borrowing only the
        // panel's permanent map storage.
        let front = SwitchFront {
            attach: s2pad_attach,
            detach: s2pad_detach,
            read: s2pad_read,
            player: s2pad_player,
            blocked: jc1pad_blocked,
            map: controller_button_map(),
        };
        dm_switch2_start(&front);
        dm_motion_pro_start(pro_changed, pro_sticks, pro_stick_changed);
        dm_motion_pro_active(r.focus.get().active().into());
        r.monitor();
        observe(NSApplicationDidResignActiveNotification, 2);
        observe(NSApplicationDidBecomeActiveNotification, 3);
    })
}
