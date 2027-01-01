// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Main-thread device startup and process-lifetime input observers.
use crate::{
    front::class,
    front_home::{bg_start, dc_count_changed, hq_log_setting, hq_start},
    front_input::{init_bindings, init_input, kbd_player_start, key_event},
    haptics_apple::dm_haptics_apple_init,
    metal_library::{Id, objc_msgSend, sel_registerName, send},
};
use std::{ffi::c_char, ptr::null_mut};

unsafe extern "C" {
    fn feo_front_keymap() -> Id;
    fn front_controllers_start();
    fn front_controllers_set_count_cb(callback: Option<unsafe extern "C" fn(i32)>);
    fn getenv(name: *const c_char) -> *mut c_char;
    fn atoi(value: *const c_char) -> i32;
    fn exit(status: i32) -> !;
    static GCControllerDidConnectNotification: Id;
    static NSWindowWillCloseNotification: Id;
    static _NSConcreteStackBlock: [Id; 32];
}

// Both registration APIs copy the supplied block. Neither needs a capture.
// key_event filters on the host's window and NotificationCenter filters
// the close observer on the registered object.
#[repr(C)]
struct Block<R> {
    isa: Id,
    flags: i32,
    reserved: i32,
    invoke: unsafe extern "C" fn(Id, Id) -> R,
    descriptor: *const [usize; 2],
}

impl<R> Block<R> {
    fn new(invoke: unsafe extern "C" fn(Id, Id) -> R) -> Self {
        static DESCRIPTOR: [usize; 2] = [0, size_of::<Block<()>>()];
        Self {
            isa: (&raw const _NSConcreteStackBlock).cast_mut().cast(),
            flags: 0,
            reserved: 0,
            invoke,
            descriptor: &DESCRIPTOR,
        }
    }
}

unsafe extern "C" fn connected(_: Id, _: Id) {
    unsafe { hq_log_setting() }
}

unsafe extern "C" fn key(_: Id, event: Id) -> Id {
    unsafe { key_event(event) }
}

unsafe extern "C" fn closed(_: Id, _: Id) {
    // Run the save writer and other exit handlers on a normal close.
    unsafe { exit(0) }
}

unsafe fn observe(name: Id, object: Id, main_queue: bool, callback: unsafe extern "C" fn(Id, Id)) {
    unsafe {
        let center = send!(class(c"NSNotificationCenter"), c"defaultCenter"; Id);
        let queue = if main_queue {
            send!(class(c"NSOperationQueue"), c"mainQueue"; Id)
        } else {
            null_mut()
        };
        let block = Block::new(callback);
        send!(center, c"addObserverForName:object:queue:usingBlock:",
            Id => name, Id => object, Id => queue, *const Block<()> => &block; Id);
    }
}

/// The game window and the host window pointer must already be installed.
/// AppKit calls this once on the main thread inside the launch autorelease pool.
pub(crate) unsafe fn setup(win: Id) {
    const KEY_DOWN: u64 = 1 << 10;
    const KEY_UP: u64 = 1 << 11;
    const FLAGS_CHANGED: u64 = 1 << 12;
    unsafe {
        dm_haptics_apple_init();
        let keys = feo_front_keymap();
        init_bindings(send!(keys, c"UTF8String"; *const c_char));
        hq_start();
        bg_start();
        front_controllers_start();
        kbd_player_start();
        // Registration immediately publishes the current count.
        front_controllers_set_count_cb(Some(dc_count_changed));
        hq_log_setting();
        observe(
            GCControllerDidConnectNotification,
            null_mut(),
            true,
            connected,
        );

        let setting = getenv(c"DM_PAD_BACKGROUND".as_ptr());
        let background = !setting.is_null() && atoi(setting) != 0;
        init_input(
            background.into(),
            send!(win, c"isKeyWindow"; bool).into(),
            send!(win, c"isMiniaturized"; bool).into(),
        );
        let monitor = Block::new(key);
        send!(class(c"NSEvent"), c"addLocalMonitorForEventsMatchingMask:handler:",
            u64 => KEY_DOWN | KEY_UP | FLAGS_CHANGED, *const Block<Id> => &monitor; Id);
        observe(NSWindowWillCloseNotification, win, false, closed);
    }
}
