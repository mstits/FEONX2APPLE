// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Mac HDR output, menu and saved Window menu choices. Only the requested
//! layer mode and EDR poll flag cross threads. AppKit owns the main thread.
use crate::front::{class, layer, ns, win};
use crate::metal_library::{Id, Owned, objc_msgSend, sel_registerName, send};
use std::{
    ffi::{CStr, c_char, c_void},
    ptr::null_mut,
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicI32, Ordering::SeqCst},
    },
};

type Cf = *const c_void;
type Text = *const c_char;
const NIL: Id = null_mut();
const TITLES: [&CStr; 3] = [c"Off", c"BT.2446", c"Game's HDR"];

unsafe extern "C" {
    fn dm_log(format: Text, ...);
    fn mtl_present_edr(potential: f32, live: f32);
    fn mtl_hdr_requested() -> i32;
    fn mtl_hdr_set_requested(mode: i32);
    fn mtl_hdr_game_native() -> i32;
    fn mtl_hdr_mode_shown(requested: i32, native: i32) -> i32;
    fn mtl_hdr_mode_allowed(mode: i32, native: i32, edr: i32) -> i32;
    fn mtl_hdr_mode_next(shown: i32, native: i32, edr: i32) -> i32;
    fn feo_dm_mac_launcher_json_rows(override_file: Id) -> Id;
    fn feo_dm_mac_setting_persist_choice(domain: Id, env: Text, value: Id, default: Id) -> bool;

    static _dispatch_main_q: u8;
    fn dispatch_async_f(queue: Id, context: Id, handler: unsafe extern "C" fn(Id));
    static kCGColorSpaceSRGB: Cf;
    static kCGColorSpaceExtendedLinearSRGB: Cf;
    fn CGColorSpaceCreateWithName(name: Cf) -> Cf;
    fn CGColorSpaceRelease(space: Cf);
    fn CGColorSpaceCopyName(space: Cf) -> Cf;
    fn CFRelease(obj: Cf);
    fn CFStringGetCString(value: Cf, buf: *mut c_char, len: isize, encoding: u32) -> u8;
    fn CFBundleGetMainBundle() -> Cf;
    fn CFBundleGetIdentifier(bundle: Cf) -> Cf;
    fn CFBundleGetValueForInfoDictionaryKey(bundle: Cf, key: Cf) -> Cf;
    fn CFPreferencesSetAppValue(key: Cf, value: Cf, domain: Cf);
    fn CFPreferencesAppSynchronize(domain: Cf) -> u8;

    fn objc_allocateClassPair(base: Id, name: Text, extra: usize) -> Id;
    fn objc_registerClassPair(class: Id);
    fn objc_getProtocol(name: Text) -> Id;
    fn class_addProtocol(class: Id, protocol: Id) -> bool;
    fn class_addMethod(class: Id, selector: Id, imp: Cf, types: Text) -> bool;
    fn objc_setAssociatedObject(object: Id, key: Cf, value: Id, policy: usize);
}

static WANT: AtomicI32 = AtomicI32::new(0);
static PENDING: AtomicBool = AtomicBool::new(false);
static mut APPLIED: i32 = 0;
static mut MENU: Id = NIL;

fn main_async(job: unsafe extern "C" fn(Id)) {
    unsafe { dispatch_async_f((&raw const _dispatch_main_q).cast_mut().cast(), NIL, job) }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn front_layer_hdr(mode: i32) {
    if WANT.swap(mode, SeqCst) != mode {
        main_async(apply_requested);
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn front_edr_poll() {
    if !PENDING.swap(true, SeqCst) {
        main_async(poll);
    }
}

unsafe extern "C" fn poll(_: Id) {
    PENDING.store(false, SeqCst);
    unsafe { hdr_screen(send!(win(), c"screen"; Id)) };
}

pub(crate) unsafe fn hdr_screen(screen: Id) {
    if !screen.is_null() {
        unsafe {
            mtl_present_edr(
                send!(screen, c"maximumPotentialExtendedDynamicRangeColorComponentValue"; f64)
                    as f32,
                send!(screen, c"maximumExtendedDynamicRangeColorComponentValue"; f64) as f32,
            );
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn front_hdr_layer_apply(layer: Id, mode: i32) {
    if layer.is_null() {
        return;
    }
    const BGRA8_UNORM: usize = 80;
    const RGBA16_FLOAT: usize = 115;
    let hdr = mode != 0;
    let transaction = class(c"CATransaction");
    unsafe {
        send!(transaction, c"begin"; ());
        send!(transaction, c"setDisableActions:", bool => true; ());
        send!(layer, c"setWantsExtendedDynamicRangeContent:", bool => hdr; ());
        send!(layer, c"setPixelFormat:", usize => if hdr { RGBA16_FLOAT } else { BGRA8_UNORM }; ());
        // A format change can replace the colour space. Label the output last.
        let space = CGColorSpaceCreateWithName(if hdr {
            kCGColorSpaceExtendedLinearSRGB
        } else {
            kCGColorSpaceSRGB
        });
        send!(layer, c"setColorspace:", Cf => space; ());
        CGColorSpaceRelease(space);
        send!(transaction, c"commit"; ());
    }
}

unsafe fn space_name(space: Cf, buf: &mut [c_char; 96]) -> Text {
    if space.is_null() {
        return c"none (not colour-matched)".as_ptr();
    }
    unsafe {
        let s = CGColorSpaceCopyName(space);
        if !s.is_null() {
            let ok = CFStringGetCString(s, buf.as_mut_ptr(), buf.len() as isize, 0x08000100);
            CFRelease(s);
            if ok != 0 {
                return buf.as_ptr();
            }
        }
    }
    c"an unnamed colour space".as_ptr()
}

unsafe extern "C" fn apply_requested(_: Id) {
    let mode = WANT.load(SeqCst);
    let layer = layer();
    unsafe {
        if mode == APPLIED || layer.is_null() {
            return;
        }
        APPLIED = mode;
        front_hdr_layer_apply(layer, mode);
        let desc = if mode != 0 {
            c"HDR layer (RGBA16Float, extended range, linear)"
        } else {
            c"SDR layer (BGRA8Unorm)"
        };
        let mut buf = [0; 96];
        dm_log(
            c"[dm] front end: %s, in %s".as_ptr(),
            desc.as_ptr(),
            space_name(send!(layer, c"colorspace"; Cf), &mut buf),
        );
        hdr_screen(send!(win(), c"screen"; Id));
        menu_log(c"layer");
    }
}

fn overridden(env: &[u8]) -> bool {
    ["DM_ENV_FILE_KEYS", "DM_ENV_LAUNCH_KEYS"]
        .into_iter()
        .any(|key| {
            std::env::var_os(key)
                .is_some_and(|v| v.as_encoded_bytes().split(|&b| b == b' ').any(|k| k == env))
        })
}

fn kind(obj: Id, name: &CStr) -> bool {
    unsafe { send!(obj, c"isKindOfClass:", Id => class(name); bool) }
}

fn elements(array: Id) -> impl Iterator<Item = Id> {
    let count = if kind(array, c"NSArray") {
        unsafe { send!(array, c"count"; usize) }
    } else {
        0
    };
    (0..count).map(move |i| unsafe { send!(array, c"objectAtIndex:", usize => i; Id) })
}

fn get(row: Id, key: &CStr) -> Id {
    if kind(row, c"NSDictionary") {
        unsafe { send!(row, c"objectForKey:", Id => ns(key); Id) }
    } else {
        NIL
    }
}

fn matches_env(row: Id, key: Id) -> bool {
    let name = get(row, c"env");
    unsafe { send!(name, c"isEqual:", Id => key; bool) }
}

fn launcher_row(env: &CStr) -> Id {
    let key = ns(env);
    elements(unsafe { feo_dm_mac_launcher_json_rows(NIL) })
        .find(|&row| matches_env(row, key))
        .unwrap_or(NIL)
}

fn domain(bundle: Cf) -> Id {
    if bundle.is_null() {
        NIL
    } else {
        unsafe { CFBundleGetIdentifier(bundle).cast_mut() }
    }
}

pub(crate) unsafe fn mute_save_choice(muted: i32) {
    let state = if muted != 0 { c"muted" } else { c"unmuted" };
    let dom = domain(unsafe { CFBundleGetMainBundle() });
    let log = if std::env::var_os("DM_SAVED_CHOICES").as_deref() == Some("0".as_ref()) {
        c"[dm] front end: sound %s for this run (DM_SAVED_CHOICES=0)"
    } else if dom.is_null() || launcher_row(c"DM_AUDIO_MUTE").is_null() {
        c"[dm] front end: sound %s for this run (the app's settings do not list it to keep)"
    } else {
        let value = if muted != 0 { ns(c"1") } else { NIL };
        unsafe {
            CFPreferencesSetAppValue(ns(c"launcher.DM_AUDIO_MUTE"), value, dom);
            CFPreferencesAppSynchronize(dom);
        }
        if overridden(b"DM_AUDIO_MUTE") {
            c"[dm] front end: sound %s kept as the saved choice; the next start still takes DM_AUDIO_MUTE from env.txt or its launch environment"
        } else {
            c"[dm] front end: sound %s kept as the saved choice for the next start"
        }
    };
    unsafe { dm_log(log.as_ptr(), state.as_ptr()) }
}

// Older bundles may list the allowed HDR values only in Info.plist.
fn bundle_lists_hdr(bundle: Cf, value: Id) -> bool {
    if bundle.is_null() {
        return false;
    }
    let rules =
        unsafe { CFBundleGetValueForInfoDictionaryKey(bundle, ns(c"DMSettings")).cast_mut() };
    let key = ns(c"DM_HDR");
    let values = elements(rules)
        .filter(|&row| matches_env(row, key))
        .map(|row| get(row, c"values"))
        .find(|p| !p.is_null())
        .unwrap_or(NIL);
    elements(values).any(|v| unsafe { send!(v, c"isEqual:", Id => value; bool) })
}

fn save_hdr(mode: usize) {
    let bundle = unsafe { CFBundleGetMainBundle() };
    let dom = domain(bundle);
    let value = ns([c"0", c"1", c"2"][mode]);
    let row = launcher_row(c"DM_HDR");
    let default = get(row, c"default");
    let default = if kind(default, c"NSString") {
        default
    } else {
        ns(c"0")
    };
    let listed = elements(get(row, c"options")).any(|pair| {
        elements(pair)
            .next()
            .is_some_and(|v| unsafe { send!(v, c"isEqual:", Id => value; bool) })
    });
    let log = if dom.is_null() || (!listed && !bundle_lists_hdr(bundle, value)) {
        c"[dm] front end: HDR %s for this run (the app's settings do not list it to keep)"
    } else {
        unsafe { feo_dm_mac_setting_persist_choice(dom, c"DM_HDR".as_ptr(), value, default) };
        if overridden(b"DM_HDR") {
            c"[dm] front end: HDR %s kept as the saved choice, next start still takes DM_HDR from env.txt or launch environment"
        } else {
            c"[dm] front end: HDR %s kept as the saved choice for the next start"
        }
    };
    unsafe { dm_log(log.as_ptr(), TITLES[mode].as_ptr()) }
}

struct MenuState {
    native: i32,
    edr: i32,
    shown: i32,
}

impl MenuState {
    unsafe fn current() -> Self {
        unsafe {
            let native = mtl_hdr_game_native();
            let screen = send!(win(), c"screen"; Id);
            let edr = i32::from(
                !screen.is_null()
                    && send!(screen, c"maximumPotentialExtendedDynamicRangeColorComponentValue"; f64)
                        > 1.0,
            );
            let shown = mtl_hdr_mode_shown(mtl_hdr_requested(), native);
            Self { native, edr, shown }
        }
    }

    fn next(&self) -> i32 {
        unsafe { mtl_hdr_mode_next(self.shown, self.native, self.edr) }
    }
}

unsafe fn menu_log(why: &CStr) {
    static mut LAST: i32 = -1;
    unsafe {
        if mtl_hdr_requested() == 0 {
            return;
        }
        let MenuState { native, edr, shown } = MenuState::current();
        let key = shown | (native << 2) | (edr << 3);
        if key == LAST {
            return;
        }
        LAST = key;
        let game = if native != 0 {
            c"offered"
        } else {
            c"greyed out (the game does not import nn::vi::QueryDisplayHdrStatus)"
        };
        let screen = if edr != 0 {
            c"offered (the screen has EDR headroom)"
        } else {
            c"greyed out (the screen has no EDR headroom; the mode is kept)"
        };
        dm_log(
            c"[dm] front end: HDR menu (%s): %s ticked; Game's HDR %s, the HDR modes %s".as_ptr(),
            why.as_ptr(),
            TITLES[shown as usize].as_ptr(),
            game.as_ptr(),
            screen.as_ptr(),
        );
    }
}

pub(crate) unsafe fn hdr_menu_screen() {
    unsafe {
        if !MENU.is_null() {
            send!(MENU, c"update"; ());
            menu_log(c"screen");
        }
    }
}

unsafe fn choose(mode: i32, how: &CStr) {
    let Some(title) = TITLES.get(mode as usize) else {
        return;
    };
    unsafe {
        mtl_hdr_set_requested(mode);
        dm_log(
            c"[dm] front end: HDR %s (%s): DM_HDR=%d".as_ptr(),
            title.as_ptr(),
            how.as_ptr(),
            mode,
        );
        save_hdr(mode as usize);
        menu_log(how);
        send!(MENU, c"update"; ());
    }
}

unsafe extern "C" fn pick(_: Id, _: Id, item: Id) {
    unsafe {
        let tag = send!(item, c"tag"; isize) as i32;
        if tag != mtl_hdr_mode_shown(mtl_hdr_requested(), mtl_hdr_game_native())
            || tag != mtl_hdr_requested()
        {
            choose(tag, c"menu");
        }
    }
}

unsafe extern "C" fn cycle(_: Id, _: Id, _: Id) {
    unsafe {
        let state = MenuState::current();
        let next = state.next();
        if state.edr != 0 && next != state.shown {
            choose(next, c"⌃⌘H");
        }
    }
}

unsafe extern "C" fn validate(_: Id, _: Id, item: Id) -> bool {
    unsafe {
        let state = MenuState::current();
        if send!(item, c"action"; Id) == sel_registerName(c"cycle:".as_ptr()) {
            return state.edr != 0 && state.next() != state.shown;
        }
        let tag = send!(item, c"tag"; isize);
        send!(item, c"setState:", isize => isize::from(tag == state.shown as isize); ());
        mtl_hdr_mode_allowed(tag as i32, state.native, state.edr) != 0
    }
}

unsafe extern "C" fn needs_update(_: Id, _: Id, _: Id) {
    unsafe { menu_log(c"opened") }
}

fn delegate_class() -> Id {
    static CLASS: OnceLock<usize> = OnceLock::new();
    *CLASS.get_or_init(|| unsafe {
        let cls = objc_allocateClassPair(class(c"NSObject"), c"DmHdrMenu".as_ptr(), 0);
        assert!(!cls.is_null());
        for proto in [c"NSMenuDelegate", c"NSMenuItemValidation"] {
            let p = objc_getProtocol(proto.as_ptr());
            if !p.is_null() {
                class_addProtocol(cls, p);
            }
        }
        for (name, imp, types) in [
            (c"pick:", pick as Cf, c"v@:@"),
            (c"cycle:", cycle as Cf, c"v@:@"),
            (c"validateMenuItem:", validate as Cf, c"B@:@"),
            (c"menuNeedsUpdate:", needs_update as Cf, c"v@:@"),
        ] {
            assert!(class_addMethod(
                cls,
                sel_registerName(name.as_ptr()),
                imp,
                types.as_ptr()
            ));
        }
        objc_registerClassPair(cls);
        cls as usize
    }) as Id
}

unsafe fn add(menu: Id, title: &CStr, action: Id, key: &CStr) -> Id {
    unsafe {
        send!(menu, c"addItemWithTitle:action:keyEquivalent:", Id => ns(title), Id => action, Id => ns(key); Id)
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn install_hdr_menu(window_menu: Id) {
    static DELEGATE_KEY: u8 = 0;
    const CONTROL_COMMAND: usize = (1 << 18) | (1 << 20);
    unsafe {
        let delegate = Owned(send!(delegate_class(), c"new"; Id));
        let raw = send!(class(c"NSMenu"), c"alloc"; Id);
        let menu = send!(raw, c"initWithTitle:", Id => ns(c"HDR"); Id);
        // AppKit's delegates and targets are weak. Tie their owner to the menu.
        objc_setAssociatedObject(menu, (&raw const DELEGATE_KEY).cast(), delegate.0, 1);
        send!(menu, c"setDelegate:", Id => delegate.0; ());
        for (tag, title) in TITLES.iter().enumerate() {
            let item = add(menu, title, sel_registerName(c"pick:".as_ptr()), c"");
            send!(item, c"setTag:", isize => tag as isize; ());
            send!(item, c"setTarget:", Id => delegate.0; ());
        }
        let items = class(c"NSMenuItem");
        send!(menu, c"addItem:", Id => send!(items, c"separatorItem"; Id); ());
        let item = add(
            menu,
            c"Next HDR Mode",
            sel_registerName(c"cycle:".as_ptr()),
            c"h",
        );
        send!(item, c"setKeyEquivalentModifierMask:", usize => CONTROL_COMMAND; ());
        send!(item, c"setTarget:", Id => delegate.0; ());
        send!(window_menu, c"addItem:", Id => send!(items, c"separatorItem"; Id); ());
        let parent = add(window_menu, c"HDR", NIL, c"");
        send!(parent, c"setSubmenu:", Id => menu; ());
        // The process holds the +1 returned by init until the next installation.
        let previous = Owned(MENU);
        MENU = menu;
        drop(previous);
    }
}
