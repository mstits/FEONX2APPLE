// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Independent physical keyboards for DM_KBD_PLAYER=each on the Mac.
//! The front end starts the manager and handles every callback on the main
//! run loop. Prompt polling can synchronously read or release the keys again.
use crate::mapping::{
    KeyState, key_state_buttons, key_state_clear, key_state_event, key_state_sticks,
};
use std::{
    cell::{Cell, RefCell},
    ffi::{CStr, c_char, c_void},
    ptr::{self, null, null_mut},
    rc::Rc,
};

type Id = *mut c_void;
type Object = *const c_void;
type Text = *const c_char;
type Callback = unsafe extern "C" fn(Id, i32, Id, Id);

const UTF8: u32 = 0x0800_0100;
const CF_INT: isize = 9;
const KEYBOARD_PAGE: u32 = 7;
const LISTEN_EVENT: u32 = 1;
const INDEPENDENT_DEVICES: u32 = 8;
const CP_IDLE: u32 = 0;
const CP_OPEN: u32 = 1;

unsafe extern "C" {
    fn dm_log(format: Text, ...);
    fn CFRelease(object: Object);
    fn CFRetain(object: Object) -> Object;
    fn CFGetTypeID(object: Object) -> usize;
    fn CFEqual(a: Object, b: Object) -> u8;
    fn CFArrayGetCount(array: Object) -> isize;
    fn CFArrayGetValueAtIndex(array: Object, index: isize) -> Object;
    fn CFBooleanGetTypeID() -> usize;
    fn CFBooleanGetValue(value: Object) -> u8;
    fn CFNumberGetTypeID() -> usize;
    fn CFNumberGetValue(value: Object, kind: isize, out: Id) -> u8;
    fn CFNumberCreate(alloc: Object, kind: isize, value: Object) -> Object;
    fn CFStringGetTypeID() -> usize;
    fn CFStringGetCString(value: Object, out: *mut c_char, len: isize, encoding: u32) -> u8;
    fn CFStringCreateWithCString(alloc: Object, bytes: Text, encoding: u32) -> Object;
    fn CFDictionaryCreate(
        alloc: Object,
        keys: *const Object,
        values: *const Object,
        count: isize,
        key_callbacks: Object,
        value_callbacks: Object,
    ) -> Object;
    static kCFTypeDictionaryKeyCallBacks: u8;
    static kCFTypeDictionaryValueCallBacks: u8;
    fn CFRunLoopGetMain() -> Id;
    static kCFRunLoopCommonModes: Object;

    fn IOHIDCheckAccess(request: u32) -> u32;
    fn IOHIDRequestAccess(request: u32) -> bool;
    fn IOHIDManagerCreate(alloc: Object, options: u32) -> Id;
    fn IOHIDManagerSetDeviceMatching(manager: Id, dict: Object);
    fn IOHIDManagerRegisterDeviceMatchingCallback(manager: Id, cb: Option<Callback>, ctx: Id);
    fn IOHIDManagerRegisterDeviceRemovalCallback(manager: Id, cb: Option<Callback>, ctx: Id);
    fn IOHIDManagerScheduleWithRunLoop(manager: Id, run: Id, mode: Object);
    fn IOHIDDeviceGetProperty(dev: Object, key: Object) -> Object;
    fn IOHIDDeviceCopyMatchingElements(dev: Object, dict: Object, options: u32) -> Id;
    fn IOHIDDeviceOpen(dev: Object, options: u32) -> i32;
    fn IOHIDDeviceClose(dev: Object, options: u32) -> i32;
    fn IOHIDDeviceRegisterInputValueCallback(dev: Object, cb: Option<Callback>, ctx: Id);
    fn IOHIDDeviceScheduleWithRunLoop(dev: Id, run: Id, mode: Object);
    fn IOHIDDeviceUnscheduleFromRunLoop(dev: Id, run: Id, mode: Object);
    fn IOHIDValueGetElement(value: Id) -> Id;
    fn IOHIDValueGetIntegerValue(value: Id) -> isize;
    fn IOHIDElementGetUsagePage(element: Id) -> u32;
    fn IOHIDElementGetUsage(element: Id) -> u32;
    fn IOHIDElementGetType(element: Id) -> u32;
}

#[derive(Clone, Copy)]
#[repr(C)]
pub(crate) struct Front {
    pub(crate) slot_of: extern "C" fn(Object) -> i32,
    pub(crate) join: extern "C" fn(Object, Text) -> i32,
    pub(crate) leave: extern "C" fn(Object, i32),
    pub(crate) can_input: extern "C" fn() -> i32,
    pub(crate) prompt_phase: extern "C" fn() -> u32,
    pub(crate) prompt_poll: extern "C" fn() -> i32,
    pub(crate) prompt_key: extern "C" fn(i32, i32),
    pub(crate) on_activity: extern "C" fn(),
    pub(crate) publish: extern "C" fn(i32, u64, i32, i32, i32, i32),
    pub(crate) keys: *const [i8; 128],
}
const _: () = assert!(size_of::<Front>() == 80 && size_of::<KeyState>() == 132);

// The manager lives for the front end's lifetime. Copying the Rc before a
// callback keeps the list stable during reentry. Changes only copy the list
// when nested inside another traversal. Key reports never allocate.
thread_local! {
    static MANAGER: Cell<Id> = const { Cell::new(null_mut()) };
    static FRONT: Cell<Option<Front>> = const { Cell::new(None) };
    static DEVICES: RefCell<Rc<Vec<Rc<Keyboard>>>> = RefCell::new(Rc::new(Vec::new()));
}

fn devices() -> Rc<Vec<Rc<Keyboard>>> {
    DEVICES.with_borrow(Rc::clone)
}

// USB Keyboard/Keypad usages to macOS virtual key codes. Both ISO and US
// backslashes resolve to 42. Command is handled before ordinary keys.
#[unsafe(no_mangle)]
pub extern "C" fn kbd_hid_usage_to_keycode(usage: u32) -> i32 {
    const LETTERS: [i8; 26] = [
        0, 11, 8, 2, 14, 3, 5, 4, 34, 38, 40, 37, 46, 45, 31, 35, 12, 15, 1, 17, 32, 9, 13, 7, 16,
        6,
    ];
    const DIGITS: [i8; 10] = [18, 19, 20, 21, 23, 22, 26, 28, 25, 29];
    const SYMBOLS: [i8; 17] = [
        36, 53, 51, 48, 49, 27, 24, 33, 30, 42, 42, 41, 39, 50, 43, 47, 44,
    ];
    const FUNCTION: [i8; 12] = [122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111];
    const NAV: [i8; 9] = [115, 116, 117, 119, 121, 124, 123, 125, 126];
    const KEYPAD: [i8; 17] = [
        71, 75, 67, 78, 69, 76, 83, 84, 85, 86, 87, 88, 89, 91, 92, 82, 65,
    ];
    const MODIFIERS: [i8; 7] = [59, 56, 58, -1, 62, 60, 61];
    let u = usage as usize;
    i32::from(match u {
        0x04..=0x1d => LETTERS[u - 4],
        0x1e..=0x27 => DIGITS[u - 0x1e],
        0x28..=0x38 => SYMBOLS[u - 0x28],
        0x3a..=0x45 => FUNCTION[u - 0x3a],
        0x4a..=0x52 => NAV[u - 0x4a],
        0x53..=0x63 => KEYPAD[u - 0x53],
        0x64 => 10,
        0x67 => 81,
        0xe0..=0xe6 => MODIFIERS[u - 0xe0],
        _ => -1,
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn kbd_hid_should_join(down: i32, held: u32) -> i32 {
    (down != 0 && held != 0).into()
}

#[unsafe(no_mangle)]
pub extern "C" fn kbd_hid_is_real_props(virtual_dev: i32, has_input: i32, max_report: i32) -> i32 {
    (virtual_dev == 0 && (has_input != 0 || max_report > 0)).into()
}

// Only +1 references from Create, Copy and Retain enter this wrapper.
struct Owned(Object);

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) }
    }
}

impl Owned {
    fn take(raw: Object) -> Option<Self> {
        (!raw.is_null()).then(|| Self(raw))
    }

    fn string(value: &CStr) -> Option<Self> {
        Self::take(unsafe { CFStringCreateWithCString(null(), value.as_ptr(), UTF8) })
    }

    fn number(value: i32) -> Option<Self> {
        Self::take(unsafe { CFNumberCreate(null(), CF_INT, ptr::from_ref(&value).cast()) })
    }

    fn match_keyboard() -> Option<Self> {
        let page_key = Self::string(c"DeviceUsagePage")?;
        let usage_key = Self::string(c"DeviceUsage")?;
        let page = Self::number(1)?; // Generic Desktop
        let usage = Self::number(6)?; // Keyboard
        Self::take(unsafe {
            CFDictionaryCreate(
                null(),
                [page_key.0, usage_key.0].as_ptr(),
                [page.0, usage.0].as_ptr(),
                2,
                (&raw const kCFTypeDictionaryKeyCallBacks).cast(),
                (&raw const kCFTypeDictionaryValueCallBacks).cast(),
            )
        })
    }
}

// SAFETY: dev is a live IOHIDDevice from the matching callback. Properties
// are borrowed for the duration of this inspection. An explicit empty
// element array is authoritative, even with a positive report size.
unsafe fn inspect(dev: Id) -> Option<[u8; 64]> {
    let property = |key| {
        let key = Owned::string(key)?;
        Some(unsafe { IOHIDDeviceGetProperty(dev, key.0) })
    };
    unsafe {
        let transport = property(c"Transport")?;
        if !transport.is_null()
            && CFGetTypeID(transport) == CFStringGetTypeID()
            && CFEqual(transport, Owned::string(c"Virtual")?.0) != 0
        {
            return None;
        }
        let flag = property(c"HIDVirtualDevice")?;
        if !flag.is_null() {
            let mut n = 0i32;
            let ty = CFGetTypeID(flag);
            if (ty == CFBooleanGetTypeID() && CFBooleanGetValue(flag) != 0)
                || (ty == CFNumberGetTypeID()
                    && CFNumberGetValue(flag, CF_INT, ptr::from_mut(&mut n).cast()) != 0
                    && n != 0)
            {
                return None;
            }
        }
        let mut report = 0i32;
        let mut has_input = false;
        if let Some(elems) = Owned::take(IOHIDDeviceCopyMatchingElements(dev, null(), 0)) {
            has_input = (0..CFArrayGetCount(elems.0)).any(|i| {
                let el = CFArrayGetValueAtIndex(elems.0, i).cast_mut();
                !el.is_null()
                    && (1..=4).contains(&IOHIDElementGetType(el))
                    && IOHIDElementGetUsagePage(el) == KEYBOARD_PAGE
            });
        } else {
            let size = property(c"MaxInputReportSize")?;
            if !size.is_null() && CFGetTypeID(size) == CFNumberGetTypeID() {
                CFNumberGetValue(size, CF_INT, ptr::from_mut(&mut report).cast());
            }
        }
        if kbd_hid_is_real_props(0, has_input.into(), report) == 0 {
            return None;
        }
        let product = property(c"Product")?;
        let mut name = [0; 64];
        if product.is_null()
            || CFGetTypeID(product) != CFStringGetTypeID()
            || CFStringGetCString(product, name.as_mut_ptr().cast(), 64, UTF8) == 0
            || name[0] == 0
        {
            name[..9].copy_from_slice(b"Keyboard\0");
        }
        Some(name)
    }
}

struct Keyboard {
    device: Owned,
    name: [u8; 64],
    keys: RefCell<KeyState>,
    modifiers: Cell<u8>,
}

impl Keyboard {
    fn owner(&self) -> Object {
        ptr::from_ref(self).cast()
    }

    fn held(&self) -> u32 {
        self.keys.borrow().held
    }

    fn publish(&self, front: Front, player: i32) {
        let held = self.held();
        let [mut lx, mut ly, mut rx, mut ry] = [0; 4];
        unsafe { key_state_sticks(held, &mut lx, &mut ly, &mut rx, &mut ry) }
        (front.publish)(player, key_state_buttons(held), lx, ly, rx, ry);
    }

    fn key(&self, front: Front, usage: u32, down: bool) {
        // Track each side independently. A bound Shift is still a modifier
        // when pressed under Command. Releases must pass through shortcuts.
        let flag = match usage {
            0xe1 => 1,
            0xe5 => 2,
            0xe3 => 4,
            0xe7 => 8,
            _ => 0,
        };
        if flag != 0 {
            let old = self.modifiers.get();
            self.modifiers
                .set(if down { old | flag } else { old & !flag });
        }
        let modifiers = self.modifiers.get();
        if flag >= 4 || (down && modifiers & 12 != 0) {
            return;
        }
        let code = kbd_hid_usage_to_keycode(usage);
        if code < 0 {
            return;
        }
        let phase = (front.prompt_phase)();
        if phase != CP_IDLE && matches!(code, 36 | 53) {
            if down && phase == CP_OPEN {
                (front.prompt_key)((code == 36).into(), (code == 53).into());
            }
            return;
        }
        // The callback table borrows the front end's live map. No mutable
        // borrow of this device survives a call back to the front end.
        let changed = unsafe {
            key_state_event(
                &mut *self.keys.borrow_mut(),
                front.keys,
                code as u32,
                down.into(),
                (modifiers & 3 != 0).into(),
            )
        };
        if changed == 0 {
            return;
        }
        let mut player = (front.slot_of)(self.owner());
        if player < 0 {
            if kbd_hid_should_join(down.into(), self.held()) == 0 {
                return;
            }
            player = (front.join)(self.owner(), self.name.as_ptr().cast());
            if player < 0 {
                return;
            }
        }
        if down {
            (front.on_activity)();
        }
        if (front.prompt_poll)() == 0 {
            self.publish(front, player);
        }
    }
}

unsafe extern "C" fn input(ctx: Id, status: i32, _: Id, value: Id) {
    let Some(front) = FRONT.get() else { return };
    if status != 0 || value.is_null() || (front.can_input)() == 0 || ctx.is_null() {
        return;
    }
    // ctx is opaque. Resolve it against the retained set instead of
    // dereferencing memory from an event queued before removal.
    let list = devices();
    let Some(keyboard) = list.iter().find(|k| k.owner() == ctx) else {
        return;
    };
    unsafe {
        let el = IOHIDValueGetElement(value);
        if !el.is_null() && IOHIDElementGetUsagePage(el) == KEYBOARD_PAGE {
            keyboard.key(
                front,
                IOHIDElementGetUsage(el),
                IOHIDValueGetIntegerValue(value) != 0,
            );
        }
    }
}

unsafe fn add(dev: Id) {
    if dev.is_null() || devices().iter().any(|d| d.device.0 == dev) {
        return;
    }
    let Some(name) = (unsafe { inspect(dev) }) else {
        return;
    };
    unsafe {
        let status = IOHIDDeviceOpen(dev, 0);
        if status != 0 {
            dm_log(c"[dm] [RED] keyboard '%s' (HID): cannot open it (0x%x); other keyboards still work".as_ptr(),
                name.as_ptr(), status as u32);
            return;
        }
        let keyboard = Rc::new(Keyboard {
            device: Owned(CFRetain(dev)),
            name,
            // key_state is a byte array and a u32. Zero means released.
            keys: RefCell::new(std::mem::zeroed()),
            modifiers: Cell::new(0),
        });
        DEVICES.with_borrow_mut(|list| Rc::make_mut(list).insert(0, Rc::clone(&keyboard)));
        IOHIDDeviceRegisterInputValueCallback(dev, Some(input), keyboard.owner().cast_mut());
        IOHIDDeviceScheduleWithRunLoop(dev, CFRunLoopGetMain(), kCFRunLoopCommonModes);
        dm_log(
            c"[dm] keyboard '%s' connected (DM_KBD_PLAYER=each)".as_ptr(),
            name.as_ptr(),
        );
    }
}

unsafe extern "C" fn matched(_: Id, status: i32, _: Id, dev: Id) {
    if status == 0
        && let Some(front) = FRONT.get()
    {
        unsafe { add(dev) }
        (front.prompt_poll)();
    }
}

unsafe extern "C" fn removed(_: Id, _: i32, _: Id, dev: Id) {
    let Some(front) = FRONT.get() else { return };
    let found = DEVICES.with_borrow_mut(|list| {
        let i = list.iter().position(|d| d.device.0 == dev)?;
        Some(Rc::make_mut(list).remove(i))
    });
    let Some(keyboard) = found else { return };
    unsafe {
        IOHIDDeviceRegisterInputValueCallback(dev, None, null_mut());
        IOHIDDeviceUnscheduleFromRunLoop(dev, CFRunLoopGetMain(), kCFRunLoopCommonModes);
        IOHIDDeviceClose(dev, 0);
    }
    let player = (front.slot_of)(keyboard.owner());
    if player >= 0 {
        (front.leave)(keyboard.owner(), player);
    }
    unsafe {
        dm_log(
            c"[dm] keyboard '%s' disconnected".as_ptr(),
            keyboard.name.as_ptr(),
        )
    }
    drop(keyboard);
    (front.prompt_poll)();
}

#[unsafe(no_mangle)]
pub extern "C" fn kbd_hid_active() -> i32 {
    (!MANAGER.get().is_null()).into()
}

#[unsafe(no_mangle)]
pub extern "C" fn kbd_hid_waiting() -> i32 {
    let Some(front) = FRONT.get() else { return 0 };
    devices()
        .iter()
        .filter(|d| (front.slot_of)(d.owner()) < 0)
        .count() as i32
}

/// # Safety
/// Non-null outputs are initialized, writable ints on the main run loop.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kbd_hid_ab(a: *mut i32, b: *mut i32) {
    let Some(front) = FRONT.get() else { return };
    let mut buttons = 0;
    for d in devices().iter() {
        if (front.slot_of)(d.owner()) >= 0 {
            buttons |= key_state_buttons(d.held());
        }
    }
    for (out, mask) in [(a, 1), (b, 2)] {
        if !out.is_null() && buttons & mask != 0 {
            unsafe { *out |= 1 }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kbd_hid_reread() {
    let Some(front) = FRONT.get() else { return };
    for d in devices().iter() {
        let player = (front.slot_of)(d.owner());
        if player >= 0 {
            d.publish(front, player);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kbd_hid_release_keys(clear_mods: i32) {
    let Some(front) = FRONT.get() else { return };
    for d in devices().iter() {
        unsafe { key_state_clear(&mut *d.keys.borrow_mut()) }
        if clear_mods != 0 {
            d.modifiers.set(0);
        }
        let player = (front.slot_of)(d.owner());
        if player >= 0 {
            (front.publish)(player, 0, 0, 0, 0, 0);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kbd_hid_release() {
    kbd_hid_release_keys(1);
}

/// # Safety
/// Main run loop only. The table is copied. Every callback must be valid
/// and its key map live and initialized for the lifetime of the manager.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn kbd_hid_start(front: *const Front) -> i32 {
    if kbd_hid_active() != 0 {
        return 1;
    }
    let Some(front) = (unsafe { front.as_ref() }).copied() else {
        return 0;
    };
    if front.keys.is_null() {
        return 0;
    }
    unsafe {
        if IOHIDCheckAccess(LISTEN_EVENT) != 0 {
            IOHIDRequestAccess(LISTEN_EVENT);
            dm_log(c"[dm] independent keyboards: macOS Input Monitoring access required; allow this app in System Settings > Privacy & Security > Input Monitoring and restart it (using Separate mode for this run)".as_ptr());
            return 0;
        }
        let Some(filter) = Owned::match_keyboard() else {
            return 0;
        };
        let manager = IOHIDManagerCreate(null(), INDEPENDENT_DEVICES);
        if manager.is_null() {
            return 0;
        }
        IOHIDManagerSetDeviceMatching(manager, filter.0);
        FRONT.set(Some(front));
        IOHIDManagerRegisterDeviceMatchingCallback(manager, Some(matched), null_mut());
        IOHIDManagerRegisterDeviceRemovalCallback(manager, Some(removed), null_mut());
        IOHIDManagerScheduleWithRunLoop(manager, CFRunLoopGetMain(), kCFRunLoopCommonModes);
        MANAGER.set(manager);
        dm_log(
            c"[dm] front end: independent physical keyboards active (DM_KBD_PLAYER=each)".as_ptr(),
        );
        1
    }
}
