// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! The Mac Cheats menu and utility panel. AppKit calls these delegates on the
//! main thread. The engine owns all entries, values and persistence. Re-read
//! the current list on every menu open, including after a file reload.
use crate::{
    front::{Point, Rect, Size, app, class, ns, win},
    front_catalog::feo_front_catalog,
    front_dialog::modal_alert_run,
    game_profile::dm_game_cur,
    mac_l10n::{
        dm_mac_l10n_apply, dm_mac_l10n_apply_alert, dm_mac_l10n_apply_cheats_rows,
        dm_mac_l10n_apply_view, dm_mac_l10n_apply_window, dm_mac_l10n_translate_cheat_title,
        dm_mac_l10n_translate_cheat_tooltip,
    },
    metal_library::{Id, Owned, objc_msgSend, sel_registerName, send},
};
use std::{
    cell::{Cell, OnceCell, RefCell},
    ffi::{CStr, c_char, c_void},
    ptr::null_mut,
    rc::Rc,
    sync::OnceLock,
};

#[path = "front_cheats_files.rs"]
mod files;
#[path = "front_cheats_layout.rs"]
mod layout;
#[path = "front_cheats_panel.rs"]
mod panel;

type Text = *const c_char;
type Imp = *const c_void;
const NIL: Id = null_mut();
const SECTION_START: i32 = 2;
const SECTION_END: i32 = 4;
const PAIR_ON: i32 = 8;
const PAIR_OFF: i32 = 16;
const ONCE: i32 = 32;
const ASK: i32 = 64;
const HOST: i32 = 128;
const WEAK: i32 = 256;

unsafe extern "C" {
    fn dm_cheats_build() -> Text;
    fn dm_cheats_version() -> Text;
    fn dm_cheats_dir_path() -> Text;
    fn dm_cheats_master() -> i32;
    fn dm_cheats_master_set(value: i32);
    fn dm_cheats_safe() -> i32;
    fn dm_cheats_safe_restore();
    fn dm_cheats_reload();
    fn dm_cheats_report() -> Text;
    fn dm_cheats_found() -> i32;
    fn dm_cheats_ncheats() -> i32;
    fn dm_cheats_nsources() -> i32;
    fn dm_cheats_source(i: i32) -> Text;
    fn dm_cheats_nskipped() -> i32;
    fn dm_cheats_skipped_name(i: i32) -> Text;
    fn dm_cheats_skipped_why(i: i32) -> Text;
    fn dm_cheats_nothers() -> i32;
    fn dm_cheats_other(i: i32) -> Text;
    fn dm_cheats_other_version(i: i32) -> Text;
    fn dm_cheat_name_at(i: i32) -> Text;
    fn dm_cheat_why_at(i: i32) -> Text;
    fn dm_cheat_section_at(i: i32) -> Text;
    fn dm_cheat_note_at(i: i32) -> Text;
    fn dm_cheat_type_at(i: i32) -> Text;
    fn dm_cheat_value_bounds(i: i32) -> Text;
    fn dm_cheat_value_get(i: i32, out: *mut c_char, cap: usize) -> i32;
    fn dm_cheat_value_set(i: i32, text: Text) -> i32;
    fn dm_cheat_preview(i: i32, out: *mut c_char, cap: usize) -> i32;
    fn dm_cheat_flags_at(i: i32) -> i32;
    fn dm_cheat_kind_at(i: i32) -> i32;
    fn dm_cheat_on_at(i: i32) -> i32;
    fn dm_cheat_toggle(i: i32);
    fn dm_log(format: Text, ...);
    fn getenv(name: Text) -> *mut c_char;
    fn atoi(value: Text) -> i32;
    fn mkdir(path: Text, mode: u16) -> i32;
    fn objc_allocateClassPair(base: Id, name: Text, bytes: usize) -> Id;
    fn objc_registerClassPair(cls: Id);
    fn objc_getProtocol(name: Text) -> Id;
    fn class_addProtocol(cls: Id, proto: Id) -> bool;
    fn class_addMethod(cls: Id, selector: Id, imp: Imp, types: Text) -> bool;
    fn objc_retain(object: Id) -> Id;
    fn objc_autorelease(object: Id) -> Id;
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    fn objc_setAssociatedObject(object: Id, key: Imp, value: Id, policy: usize);
    fn dispatch_async_f(queue: Id, context: Id, callback: unsafe extern "C" fn(Id));
    fn dispatch_get_global_queue(priority: isize, flags: usize) -> Id;
    static _dispatch_main_q: u8;
    static NSPasteboardTypeString: Id;
    static NSPasteboardTypeFileURL: Id;
    static NSPasteboardURLReadingFileURLsOnlyKey: Id;
    static NSApplicationDidResignActiveNotification: Id;
    static NSApplicationDidBecomeActiveNotification: Id;
    static NSFontWeightRegular: f64;
    static NSURLVolumeIsLocalKey: Id;
    static NSURLFileResourceIdentifierKey: Id;
    fn NSHomeDirectory() -> Id;
    fn NSBeep();
}

fn sel(name: &CStr) -> Id {
    unsafe { sel_registerName(name.as_ptr()) }
}

unsafe fn register(
    parent: &CStr,
    name: &CStr,
    protocols: &[&CStr],
    methods: &[(&CStr, Imp, &CStr)],
) -> Id {
    unsafe {
        let cls = objc_allocateClassPair(class(parent), name.as_ptr(), 0);
        assert!(!cls.is_null());
        for protocol in protocols {
            let p = objc_getProtocol(protocol.as_ptr());
            if !p.is_null() {
                class_addProtocol(cls, p);
            }
        }
        for &(name, imp, signature) in methods {
            assert!(class_addMethod(cls, sel(name), imp, signature.as_ptr()));
        }
        objc_registerClassPair(cls);
        cls
    }
}

// Dispatch callbacks take ownership of any retained context.
unsafe fn later(context: Id, callback: unsafe extern "C" fn(Id)) {
    unsafe {
        dispatch_async_f(
            (&raw const _dispatch_main_q).cast_mut().cast(),
            context,
            callback,
        )
    }
}

fn bytes(s: &[u8], encoding: usize) -> Id {
    unsafe {
        let raw = send!(class(c"NSString"), c"alloc"; Id);
        objc_autorelease(
            send!(raw, c"initWithBytes:length:encoding:", *const u8 => s.as_ptr(),
            usize => s.len(), usize => encoding; Id),
        )
    }
}

fn string(s: &str) -> Id {
    bytes(s.as_bytes(), 4)
}

fn text(s: Id) -> String {
    unsafe {
        let p = send!(s, c"UTF8String"; *const u8);
        if p.is_null() {
            return String::new();
        }
        let n = send!(s, c"lengthOfBytesUsingEncoding:", usize => 4; usize);
        String::from_utf8_lossy(std::slice::from_raw_parts(p, n)).into_owned()
    }
}

fn nonempty(s: Text) -> bool {
    !s.is_null() && unsafe { *s != 0 }
}

// The engine can truncate a UTF-8 name at its byte limit. For older files
// preserve the pinned Shift-JIS and Windows-1252 fallback order.
fn engine(s: Text) -> String {
    if !nonempty(s) {
        return String::new();
    }
    let raw = unsafe { CStr::from_ptr(s) }.to_bytes();
    for cut in 0..=3.min(raw.len()) {
        if let Ok(t) = std::str::from_utf8(&raw[..raw.len() - cut]) {
            return t.to_owned();
        }
    }
    let sjis = bytes(raw, 8);
    text(if sjis.is_null() { bytes(raw, 12) } else { sjis })
}

fn array(values: &[Id]) -> Id {
    unsafe {
        send!(class(c"NSArray"), c"arrayWithObjects:count:", *const Id => values.as_ptr(),
              usize => values.len(); Id)
    }
}

fn elements(list: Id) -> impl Iterator<Item = Id> {
    let len = unsafe { send!(list, c"count"; usize) };
    (0..len).map(move |i| unsafe { send!(list, c"objectAtIndex:", usize => i; Id) })
}

#[repr(C)]
struct Range {
    location: usize,
    length: usize,
}

fn display_name(i: i32) -> String {
    static SUFFIX: OnceLock<usize> = OnceLock::new();
    unsafe {
        let name = engine(dm_cheat_name_at(i));
        if dm_cheat_flags_at(i) & PAIR_ON == 0 {
            return name;
        }
        let regex = *SUFFIX.get_or_init(|| {
            let pattern = string(r"(\s*[-:_]\s*|\s+|\s*[(\[]\s*)on\s*[)\]]?\s*$");
            let re = send!(class(c"NSRegularExpression"), c"regularExpressionWithPattern:options:error:",
                Id => pattern, usize => 1, *mut Id => null_mut(); Id);
            objc_retain(re) as usize
        }) as Id;
        let label = string(&name);
        let range = Range {
            location: 0,
            length: send!(label, c"length"; usize),
        };
        let base = send!(regex, c"stringByReplacingMatchesInString:options:range:withTemplate:",
            Id => label, usize => 0, Range => range, Id => ns(c""); Id);
        if send!(base, c"length"; usize) == 0 {
            name
        } else {
            text(base)
        }
    }
}

fn has_row(i: i32) -> bool {
    unsafe { dm_cheat_flags_at(i) & (PAIR_OFF | SECTION_START | SECTION_END) == 0 }
}

// Compare original bytes, as the pin does. Different sections can have
// identical display text after recovery of an incomplete UTF-8 sequence.
fn section_header(previous: &mut Vec<u8>, i: i32) -> Option<String> {
    let section = unsafe { dm_cheat_section_at(i) };
    if !nonempty(section) {
        previous.clear();
        return None;
    }
    let raw = unsafe { CStr::from_ptr(section) }.to_bytes();
    if previous == raw {
        return None;
    }
    previous.clear();
    previous.extend_from_slice(raw);
    Some(engine(section))
}

fn row_state(i: i32) -> isize {
    unsafe {
        let kind = dm_cheat_kind_at(i);
        isize::from(kind == 1 || (kind == 0 && dm_cheat_on_at(i) != 0))
    }
}

fn title(i: i32) -> String {
    unsafe {
        let mut name = display_name(i);
        let why = dm_cheat_why_at(i);
        if dm_cheat_kind_at(i) == 1 {
            name.push_str(" — master code (always on)");
        } else if nonempty(why) {
            name.push_str(&engine(why));
        } else if dm_cheat_flags_at(i) & HOST != 0 {
            name.push_str(" (nxnative only)");
        }
        name
    }
}

fn tip(i: i32, title: &str) -> Id {
    unsafe {
        let mut t = title.to_owned();
        let note = dm_cheat_note_at(i);
        if nonempty(note) {
            t.push('\n');
            t.push_str(&engine(note));
        }
        let flags = dm_cheat_flags_at(i);
        for (flag, message) in [
            (
                HOST,
                "Run by nxnative itself: it keeps the highest value seen since it was turned on; other engines see an empty entry.",
            ),
            (
                ONCE,
                "Applied once: it writes one pass, then turns itself off.",
            ),
            (
                PAIR_ON,
                "Switching it off puts the game's original code back.",
            ),
            (WEAK, "Resolved weakly for this build: check its effect."),
        ] {
            if flags & flag != 0 {
                t.push('\n');
                t.push_str(message);
            }
        }
        string(&t)
    }
}

fn build_label(id: Text, version: Text) -> String {
    let id = engine(id);
    if nonempty(version) {
        format!("{} (build {id})", engine(version))
    } else {
        format!("build {id}")
    }
}

fn current_build() -> String {
    unsafe { build_label(dm_cheats_build(), dm_cheats_version()) }
}

fn other_build(i: i32) -> String {
    unsafe { build_label(dm_cheats_other(i), dm_cheats_other_version(i)) }
}

unsafe fn paste(value: Id) {
    unsafe {
        let pb = send!(class(c"NSPasteboard"), c"generalPasteboard"; Id);
        send!(pb, c"clearContents"; isize);
        send!(pb, c"setString:forType:", Id => value, Id => NSPasteboardTypeString; bool);
    }
}

fn copy_build_id() -> bool {
    unsafe {
        let build = dm_cheats_build();
        if !nonempty(build) {
            return false;
        }
        paste(string(&engine(build)));
        true
    }
}

unsafe extern "C" fn open_folder(_: Id, _: Id, _: Id) {
    unsafe {
        let path = dm_cheats_dir_path();
        if nonempty(path) {
            mkdir(path, 0o755);
            let workspace = send!(class(c"NSWorkspace"), c"sharedWorkspace"; Id);
            let url =
                send!(class(c"NSURL"), c"fileURLWithPath:", Id => ns(CStr::from_ptr(path)); Id);
            send!(workspace, c"openURL:", Id => url; bool);
        }
    }
}

unsafe fn add(menu: Id, title: Id, target: Id, action: Option<&CStr>, key: &CStr) -> Id {
    unsafe {
        let item = send!(menu, c"addItemWithTitle:action:keyEquivalent:", Id => title,
            Id => action.map_or(NIL, sel), Id => ns(key); Id);
        if !target.is_null() {
            send!(item, c"setTarget:", Id => target; ());
        }
        item
    }
}

unsafe fn disabled(menu: Id, label: &str) {
    unsafe {
        let item = add(menu, string(label), NIL, None, c"");
        send!(item, c"setEnabled:", bool => false; ());
    }
}

unsafe fn separator(menu: Id) {
    unsafe {
        let line = send!(class(c"NSMenuItem"), c"separatorItem"; Id);
        send!(menu, c"addItem:", Id => line; ());
    }
}

unsafe extern "C" fn update(target: Id, _: Id, menu: Id) {
    unsafe {
        send!(menu, c"removeAllItems"; ());
        if nonempty(dm_cheats_build()) {
            disabled(menu, &format!("This game: {}", current_build()));
            add(
                menu,
                ns(c"Copy Build ID"),
                target,
                Some(c"copyBuildID:"),
                c"",
            );
            separator(menu);
        }
        let show = add(
            menu,
            ns(c"Show Cheats Window"),
            target,
            Some(c"showPanel:"),
            c"c",
        );
        send!(show, c"setKeyEquivalentModifierMask:", usize => (1 << 17) | (1 << 20); ());
        let master = add(menu, ns(c"Cheats On"), target, Some(c"toggleMaster:"), c"");
        send!(master, c"setState:", isize => isize::from(dm_cheats_master() != 0); ());
        if dm_cheats_safe() != 0 {
            add(
                menu,
                ns(c"Restore Saved Cheats (safe mode)"),
                target,
                Some(c"restoreSafe:"),
                c"",
            );
        }
        separator(menu);
        let mut section = Vec::new();
        for i in 0..dm_cheats_ncheats() {
            if !has_row(i) {
                continue;
            }
            if let Some(name) = section_header(&mut section, i) {
                disabled(menu, &format!("— {name} —"));
            }
            let active = dm_cheat_kind_at(i) == 0;
            let title = title(i);
            let tip = tip(i, &title);
            let label = if dm_cheat_flags_at(i) & ONCE != 0 {
                format!("{title} (apply once)")
            } else {
                title
            };
            let it = add(menu, string(&label), NIL, None, c"");
            if active {
                send!(it, c"setTarget:", Id => target; ());
                send!(it, c"setAction:", Id => sel(c"toggleCheat:"); ());
                send!(it, c"setTag:", isize => i as isize; ());
            }
            send!(it, c"setEnabled:", bool => active; ());
            send!(it, c"setState:", isize => row_state(i); ());
            send!(it, c"setToolTip:", Id => tip; ());
        }
        for i in 0..dm_cheats_nothers() {
            disabled(
                menu,
                &format!(
                    "Cheats for {} (another version of the game)",
                    other_build(i)
                ),
            );
        }
        if dm_cheats_found() == 0 {
            disabled(menu, &format!("No cheats for {}", current_build()));
        }
        separator(menu);
        add(
            menu,
            ns(c"Reload cheats"),
            target,
            Some(c"reloadCheats:"),
            c"r",
        );
        let have = nonempty(dm_cheats_dir_path());
        let open = add(
            menu,
            ns(c"Open cheats folder"),
            target,
            have.then_some(c"openCheatsFolder:"),
            c"",
        );
        send!(open, c"setEnabled:", bool => have; ());
        dm_mac_l10n_apply(menu);
    }
}

unsafe extern "C" fn toggle(_: Id, _: Id, item: Id) {
    unsafe {
        let i = send!(item, c"tag"; isize) as i32;
        dm_cheat_toggle(i);
        send!(item, c"setState:", isize => isize::from(dm_cheat_on_at(i) != 0); ());
        panel::refresh();
    }
}

unsafe extern "C" fn master(_: Id, _: Id, _: Id) {
    unsafe { dm_cheats_master_set(i32::from(dm_cheats_master() == 0)) }
    panel::refresh();
}

unsafe extern "C" fn restore(_: Id, _: Id, _: Id) {
    unsafe { dm_cheats_safe_restore() }
    panel::refresh();
}

unsafe extern "C" fn reload(_: Id, _: Id, _: Id) {
    unsafe { dm_cheats_reload() }
    panel::refresh();
}

unsafe extern "C" fn copy_id(_: Id, _: Id, _: Id) {
    copy_build_id();
}

unsafe extern "C" fn show(_: Id, _: Id, _: Id) {
    panel::show();
}

unsafe extern "C" fn launch_panel(_: Id) {
    panel::show();
}

fn delegate() -> Id {
    static CLASS: OnceLock<usize> = OnceLock::new();
    *CLASS.get_or_init(|| unsafe {
        register(
            c"NSObject",
            c"DmCheatsMenuDelegate",
            &[c"NSMenuDelegate"],
            &[
                (c"menuNeedsUpdate:", update as Imp, c"v@:@"),
                (c"toggleCheat:", toggle as Imp, c"v@:@"),
                (c"toggleMaster:", master as Imp, c"v@:@"),
                (c"restoreSafe:", restore as Imp, c"v@:@"),
                (c"reloadCheats:", reload as Imp, c"v@:@"),
                (c"copyBuildID:", copy_id as Imp, c"v@:@"),
                (c"openCheatsFolder:", open_folder as Imp, c"v@:@"),
                (c"showPanel:", show as Imp, c"v@:@"),
            ],
        ) as usize
    }) as Id
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_front_extra_menus(bar: Id) {
    static TARGET: u8 = 0;
    unsafe {
        let target = Owned(send!(delegate(), c"new"; Id));
        let label = ns(c"Cheats");
        let raw = send!(class(c"NSMenu"), c"alloc"; Id);
        let menu = Owned(send!(raw, c"initWithTitle:", Id => label; Id));
        // The delegate and targets are weak. Bind their lifetime to the menu.
        objc_setAssociatedObject(menu.0, (&raw const TARGET).cast(), target.0, 1);
        send!(menu.0, c"setDelegate:", Id => target.0; ());
        send!(menu.0, c"setAutoenablesItems:", bool => false; ());
        // AppKit needs the shortcuts before the first menu open.
        update(target.0, NIL, menu.0);
        let item = add(bar, label, NIL, None, c"");
        send!(item, c"setSubmenu:", Id => menu.0; ());
        feo_front_catalog(bar);
        let start = getenv(c"DM_CHEATS_WINDOW".as_ptr());
        if !start.is_null() && atoi(start) != 0 {
            later(NIL, launch_panel);
        }
    }
}
