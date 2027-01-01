// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! macOS main menu. AppKit routes command keys through the menu even when
//! the game view is first responder. Build the full tree before localization.
use crate::{
    front::{class, ns},
    front_hdr::install_hdr_menu,
    front_settings::dm_mac_menu_finalize,
    front_shot::shot_target,
    metal_library::{Id, Owned, objc_msgSend, sel_registerName, send},
    pad_panel::front_controllers_menu,
};
use std::{
    ffi::{CStr, c_void},
    ptr::null_mut,
};

const NIL: Id = null_mut();
const TOP_SPACES: i32 = 2;
const COMMAND: usize = 1 << 20;
const SHIFT: usize = 1 << 17;
const CONTROL: usize = 1 << 18;

unsafe extern "C" {
    fn feo_front_extra_menus(bar: Id);
    fn dm_audio_muted() -> i32;
    fn dm_stick_motion_enabled() -> i32;
    fn objc_setAssociatedObject(object: Id, key: *const c_void, value: Id, policy: usize);
}

unsafe fn menu(title: Id) -> Owned {
    unsafe {
        let raw = send!(class(c"NSMenu"), c"alloc"; Id);
        Owned(send!(raw, c"initWithTitle:", Id => title; Id))
    }
}

unsafe fn add(menu: Id, title: Id, action: Option<&CStr>, key: &CStr) -> Id {
    unsafe {
        let sel = action.map_or(NIL, |s| sel_registerName(s.as_ptr()));
        send!(menu, c"addItemWithTitle:action:keyEquivalent:", Id => title, Id => sel, Id => ns(key); Id)
    }
}

unsafe fn shortcut(menu: Id, title: &CStr, action: &CStr, key: &CStr, target: Id) -> Id {
    unsafe {
        let item = add(menu, ns(title), Some(action), key);
        send!(item, c"setKeyEquivalentModifierMask:", usize => COMMAND | SHIFT; ());
        send!(item, c"setTarget:", Id => target; ());
        item
    }
}

unsafe fn check(item: Id, on: bool) {
    unsafe { send!(item, c"setState:", isize => isize::from(on); ()) }
}

unsafe fn window_items(window: Id, view: Id, top: i32, strict_focus: i32) {
    unsafe {
        let full = add(
            window,
            ns(c"Enter Full Screen"),
            Some(c"toggleFullScreen:"),
            c"f",
        );
        send!(full, c"setKeyEquivalentModifierMask:", usize => CONTROL | COMMAND; ());

        // A locked choice still displays its current state, but has no action.
        let toggle_top = (top != TOP_SPACES).then_some(c"toggleKeepOnTop:");
        let keep = add(window, ns(c"Keep on Top"), toggle_top, c"");
        send!(keep, c"setTarget:", Id => view; ());
        check(keep, send!(view, c"keepOnTop"; bool));

        let toggle_pause = (strict_focus == 0).then_some(c"togglePauseOnFocusLoss:");
        let pause = add(window, ns(c"Pause When Unfocused"), toggle_pause, c"");
        send!(pause, c"setTarget:", Id => view; ());
        check(pause, send!(view, c"pauseOnFocusLoss"; bool));

        let mute = shortcut(window, c"Mute Sound", c"toggleMuteSound:", c"m", view);
        check(mute, dm_audio_muted() != 0);
        install_hdr_menu(window);
    }
}

unsafe fn controls_menu(bar: Id, view: Id) {
    unsafe {
        let label = ns(c"Controls");
        let controls = menu(label);
        let motion = shortcut(
            controls.0,
            c"Right Stick Motion",
            c"toggleStickMotion:",
            c"g",
            view,
        );
        check(motion, dm_stick_motion_enabled() != 0);
        shortcut(
            controls.0,
            c"Reassign Players",
            c"reassignPlayers:",
            c"p",
            view,
        );

        // Window is the most recently appended menu. Other entries vary by app.
        let index = send!(bar, c"numberOfItems"; isize) - 1;
        let item = send!(bar, c"insertItemWithTitle:action:keyEquivalent:atIndex:",
            Id => label, Id => NIL, Id => ns(c""), isize => index; Id);
        send!(item, c"setSubmenu:", Id => controls.0; ());
    }
}

unsafe fn screenshot_items(app: Id, window: Id) {
    static SHOT_KEY: u8 = 0;
    unsafe {
        let target = shot_target();
        // AppKit menu targets are weak. The application owns this one until
        // the next installation, including across autorelease pool drains.
        objc_setAssociatedObject(app, (&raw const SHOT_KEY).cast(), target, 1);
        let line = send!(class(c"NSMenuItem"), c"separatorItem"; Id);
        send!(window, c"addItem:", Id => line; ());
        shortcut(window, c"Take Screenshot", c"takeScreenshot:", c"s", target);
        let show = add(
            window,
            ns(c"Show Screenshots"),
            Some(c"showScreenshots:"),
            c"",
        );
        send!(show, c"setTarget:", Id => target; ());
    }
}

/// Run on the main thread with the application, game view and profile title.
pub(crate) unsafe fn setup(app: Id, view: Id, title: Id, top: i32, strict_focus: i32) {
    unsafe {
        let bar = Owned(send!(class(c"NSMenu"), c"new"; Id));
        let application = Owned(send!(class(c"NSMenu"), c"new"; Id));
        let label = ns(c"Window");
        let window = menu(label);
        let entry = add(bar.0, ns(c""), None, c"");
        send!(entry, c"setSubmenu:", Id => application.0; ());
        let quit = send!(ns(c"Quit "), c"stringByAppendingString:", Id => title; Id);
        add(application.0, quit, Some(c"terminate:"), c"q");
        feo_front_extra_menus(bar.0);

        let entry = add(bar.0, label, None, c"");
        send!(entry, c"setSubmenu:", Id => window.0; ());
        window_items(window.0, view, top, strict_focus);
        controls_menu(bar.0, view);
        screenshot_items(app, window.0);
        let controllers = add(bar.0, ns(c"Controllers"), None, c"");
        send!(controllers, c"setSubmenu:", Id => front_controllers_menu(); ());
        dm_mac_menu_finalize(bar.0);
        send!(app, c"setMainMenu:", Id => bar.0; ());
    }
}
