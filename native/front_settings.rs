// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Live macOS Settings menu. AppKit asks the delegate to rebuild the rows
//! before each open. Recheck provenance at action time as well, so a stale
//! item cannot override a choice fixed by the launch environment.
use crate::{
    frame_cap,
    front::{class, ns},
    front_hud::{fps_on, fps_overlay_set, hud_live_available, hud_on, set_hud},
    front_prefs::{
        default_in, feo_dm_mac_setting_persist_choice, lock_subtitle, set_subtitle, setting_lock,
    },
    game_profile::dm_game_cur,
    mac_l10n::{dm_mac_l10n_apply, dm_mac_menu_str},
    metal_library::{Id, Owned, objc_msgSend, sel_registerName, send},
};
use std::{
    ffi::{CStr, c_char, c_void},
    ptr::null_mut,
    sync::OnceLock,
};

type Text = *const c_char;
type Ref = *const c_void;
const NIL: Id = null_mut();
const MODE: &CStr = c"DM_OPMODE";
const FPS: &CStr = c"DM_SHOW_FPS";
const HUD: &CStr = c"DM_METAL_HUD";
const RUMBLE: &CStr = c"DM_RUMBLE";
const EDITABLE: i32 = 0;
const FIXED_LAUNCH: i32 = 2;
const SHIFT_COMMAND: usize = (1 << 17) | (1 << 20);

unsafe extern "C" {
    fn dm_log(fmt: Text, ...);
    fn dm_opmode() -> i32;
    fn dm_set_opmode(mode: i32);
    fn dm_haptics_enabled() -> i32;
    fn dm_haptics_set_enabled(on: i32);
    fn dm_audio_muted() -> i32;
    fn dm_audio_mute_set(on: i32);
    fn getenv(key: Text) -> *mut c_char;
    fn objc_retain(obj: Id) -> Id;
    fn objc_allocateClassPair(parent: Id, name: Text, extra: usize) -> Id;
    fn objc_registerClassPair(cls: Id);
    fn objc_getProtocol(name: Text) -> Id;
    fn class_addProtocol(cls: Id, protocol: Id) -> bool;
    fn class_addMethod(cls: Id, selector: Id, imp: Ref, types: Text) -> bool;
    fn objc_setAssociatedObject(object: Id, key: Ref, value: Id, policy: usize);
}

fn title(key: &CStr, fallback: &CStr) -> Id {
    unsafe { dm_mac_menu_str(key.as_ptr(), ns(fallback)) }
}
fn flag(on: bool) -> Id {
    ns(if on { c"1" } else { c"0" })
}
unsafe fn save(key: &CStr, on: bool, default: bool) {
    unsafe {
        // The frame counter always defaults to off. The other defaults
        // come from the per-game launcher settings when present.
        let value = flag(on);
        let fallback = flag(default);
        let def = if key == FPS {
            fallback
        } else {
            default_in(key, fallback, NIL)
        };
        feo_dm_mac_setting_persist_choice(NIL, key.as_ptr(), value, def);
    }
}
unsafe extern "C" fn pick_mode(_: Id, _: Id, item: Id) {
    unsafe {
        if setting_lock(MODE) != EDITABLE {
            return;
        }
        let docked = send!(item, c"tag"; isize) != 0;
        dm_set_opmode(docked.into());
        save(MODE, docked, (*dm_game_cur()).opmode != 0);
        dm_log(
            c"[dm] front end: console mode %s (in-game menu)".as_ptr(),
            if docked { c"docked" } else { c"handheld" }.as_ptr(),
        );
    }
}

unsafe extern "C" fn toggle_fps(_: Id, _: Id, _: Id) {
    unsafe {
        if setting_lock(FPS) != EDITABLE {
            return;
        }
        let next = !fps_on();
        fps_overlay_set(next);
        save(FPS, next, false);
        if !next {
            dm_log(c"[dm] front end: frame-rate counter off".as_ptr());
        }
    }
}

unsafe extern "C" fn toggle_host_fps_cap(_: Id, _: Id, item: Id) {
    // A shortcut can arrive after the pacing backend has shut down.
    if let Some(on) = frame_cap::toggle() {
        unsafe { send!(item, c"setState:", isize => isize::from(on); ()) }
    }
}

unsafe extern "C" fn toggle_hud(_: Id, _: Id, _: Id) {
    unsafe {
        if !hud_live_available() || setting_lock(HUD) != EDITABLE {
            return;
        }
        let next = !hud_on();
        set_hud(next);
        save(HUD, next, false);
        dm_log(
            c"[dm] front end: Metal performance HUD %s (in-game menu)".as_ptr(),
            if next { c"on" } else { c"off" }.as_ptr(),
        );
    }
}

unsafe extern "C" fn toggle_rumble(_: Id, _: Id, _: Id) {
    unsafe {
        if setting_lock(RUMBLE) != EDITABLE {
            return;
        }
        let next = dm_haptics_enabled() == 0;
        dm_haptics_set_enabled(next.into());
        save(RUMBLE, next, true);
        dm_log(
            c"[dm] front end: game rumble %s (in-game menu)".as_ptr(),
            if next { c"on" } else { c"off" }.as_ptr(),
        );
    }
}

unsafe extern "C" fn toggle_audio(_: Id, _: Id, _: Id) {
    // Only the Window menu persists a mute choice. This toggle is transient.
    unsafe {
        let next = dm_audio_muted() == 0;
        dm_audio_mute_set(next.into());
        dm_log(
            c"[dm] front end: game audio %s (in-game menu)".as_ptr(),
            if next { c"muted" } else { c"unmuted" }.as_ptr(),
        );
    }
}

unsafe fn new_menu(label: Id) -> Owned {
    unsafe {
        let raw = send!(class(c"NSMenu"), c"alloc"; Id);
        let menu = Owned(send!(raw, c"initWithTitle:", Id => label; Id));
        send!(menu.0, c"setAutoenablesItems:", bool => false; ());
        menu
    }
}
unsafe fn add_item(menu: Id, label: Id, action: Id) -> Id {
    unsafe {
        send!(menu, c"addItemWithTitle:action:keyEquivalent:", Id => label, Id => action, Id => ns(c""); Id)
    }
}
unsafe fn choice(menu: Id, target: Id, label: Id, action: &CStr, on: bool, enabled: bool) -> Id {
    unsafe {
        let selector = if enabled {
            sel_registerName(action.as_ptr())
        } else {
            NIL
        };
        let item = add_item(menu, label, selector);
        send!(item, c"setTarget:", Id => target; ());
        send!(item, c"setState:", isize => isize::from(on); ());
        send!(item, c"setEnabled:", bool => enabled; ());
        item
    }
}
unsafe fn modes(menu: Id, target: Id) {
    unsafe {
        let lock = setting_lock(MODE);
        let docked = dm_opmode() != 0;
        let heading = title(c"settings.consoleMode", c"Console Mode");
        let sub = new_menu(heading);
        let mut current = NIL;
        for (mode, label) in [
            (true, title(c"settings.docked", c"Docked")),
            (false, title(c"settings.handheld", c"Handheld")),
        ] {
            let item = choice(
                sub.0,
                target,
                label,
                c"pickConsoleMode:",
                mode == docked,
                lock == EDITABLE,
            );
            send!(item, c"setTag:", isize => isize::from(mode); ());
            if mode == docked {
                current = label;
            }
        }
        let parent = add_item(menu, heading, NIL);
        send!(parent, c"setSubmenu:", Id => sub.0; ());
        if lock != EDITABLE {
            set_subtitle(parent, lock_subtitle(lock, current));
        }
    }
}

unsafe fn toggle(
    menu: Id,
    target: Id,
    label: Id,
    env: Option<&CStr>,
    action: &CStr,
    on: bool,
    available: bool,
) {
    unsafe {
        let lock = env.map_or(EDITABLE, |key| setting_lock(key));
        let item = choice(
            menu,
            target,
            label,
            action,
            on,
            available && lock == EDITABLE,
        );
        if lock != EDITABLE {
            set_subtitle(item, lock_subtitle(lock, NIL));
        } else if !available && env.is_none() {
            set_subtitle(item, lock_subtitle(FIXED_LAUNCH, NIL));
        }
    }
}

unsafe extern "C" fn update(target: Id, _: Id, menu: Id) {
    unsafe {
        let separator = || {
            let item = send!(class(c"NSMenuItem"), c"separatorItem"; Id);
            send!(menu, c"addItem:", Id => item; ());
        };
        send!(menu, c"removeAllItems"; ());
        modes(menu, target);
        separator();
        toggle(
            menu,
            target,
            title(c"settings.showFPS", c"Show Frame Rate"),
            Some(FPS),
            c"toggleShowFPS:",
            fps_on(),
            true,
        );
        if let Some(on) = frame_cap::status() {
            let item = choice(
                menu,
                target,
                title(c"settings.hostFPSCap", c"Host FPS cap"),
                c"toggleHostFPSCap:",
                on,
                true,
            );
            // AppKit matches the shifted character for letter shortcuts.
            send!(item, c"setKeyEquivalent:", Id => ns(c"L"); ());
            send!(item, c"setKeyEquivalentModifierMask:", usize => SHIFT_COMMAND; ());
            set_subtitle(
                item,
                title(c"settings.sessionOnly", c"For this session only"),
            );
        }
        toggle(
            menu,
            target,
            title(c"settings.performanceHUD", c"Performance HUD"),
            Some(HUD),
            c"togglePerformanceHUD:",
            hud_on(),
            hud_live_available(),
        );
        separator();
        toggle(
            menu,
            target,
            title(c"settings.gameRumble", c"Game Rumble"),
            Some(RUMBLE),
            c"toggleRumble:",
            dm_haptics_enabled() != 0,
            true,
        );
        let audio = getenv(c"DM_AUDIO".as_ptr());
        let enabled = audio.is_null() || CStr::from_ptr(audio) != c"0";
        toggle(
            menu,
            target,
            title(c"settings.muteAudio", c"Mute Game Audio"),
            None,
            c"toggleMuteAudio:",
            dm_audio_muted() != 0,
            enabled,
        );
    }
}

fn delegate_class() -> Id {
    static CLASS: OnceLock<usize> = OnceLock::new();
    *CLASS.get_or_init(|| unsafe {
        let cls = objc_allocateClassPair(class(c"NSObject"), c"DmSettingsMenuDelegate".as_ptr(), 0);
        assert!(!cls.is_null());
        let proto = objc_getProtocol(c"NSMenuDelegate".as_ptr());
        if !proto.is_null() {
            class_addProtocol(cls, proto);
        }
        for (name, imp) in [
            (c"menuNeedsUpdate:", update as Ref),
            (c"pickConsoleMode:", pick_mode as Ref),
            (c"toggleShowFPS:", toggle_fps as Ref),
            (c"toggleHostFPSCap:", toggle_host_fps_cap as Ref),
            (c"togglePerformanceHUD:", toggle_hud as Ref),
            (c"toggleRumble:", toggle_rumble as Ref),
            (c"toggleMuteAudio:", toggle_audio as Ref),
        ] {
            assert!(class_addMethod(
                cls,
                sel_registerName(name.as_ptr()),
                imp,
                c"v@:@".as_ptr()
            ));
        }
        objc_registerClassPair(cls);
        cls as usize
    }) as Id
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_mac_menu_finalize(bar: Id) {
    if bar.is_null() {
        return;
    }
    static DELEGATE_KEY: u8 = 0;
    unsafe {
        let delegate = Owned(send!(delegate_class(), c"new"; Id));
        let label = title(c"settings.menu", c"Settings");
        let menu = new_menu(label);
        // The delegate and targets are weak. Keep their owner on the menu.
        objc_setAssociatedObject(menu.0, (&raw const DELEGATE_KEY).cast(), delegate.0, 1);
        send!(menu.0, c"setDelegate:", Id => delegate.0; ());
        update(delegate.0, NIL, menu.0);
        let raw = send!(class(c"NSMenuItem"), c"alloc"; Id);
        let entry = Owned(
            send!(raw, c"initWithTitle:action:keyEquivalent:", Id => label, Id => NIL, Id => ns(c""); Id),
        );
        send!(entry.0, c"setSubmenu:", Id => menu.0; ());
        let position = isize::from(send!(bar, c"numberOfItems"; isize) > 0);
        send!(bar, c"insertItem:atIndex:", Id => entry.0, isize => position; ());
        // Move Window to the end before translating the remaining English labels.
        let window = send!(bar, c"itemWithTitle:", Id => ns(c"Window"); Id);
        if !window.is_null() {
            let keep = Owned(objc_retain(window));
            send!(bar, c"removeItem:", Id => keep.0; ());
            send!(bar, c"addItem:", Id => keep.0; ());
        }
        dm_mac_l10n_apply(bar);
    }
}
