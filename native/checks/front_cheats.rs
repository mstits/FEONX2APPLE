// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! The two executables share the Rust UI doubles, inputs and event driver.
//! The pin and port see distinct temporary trees with identical contents.
#[cfg(not(reference))]
#[path = "../front_cheats.rs"]
mod front_cheats;
#[path = "../metal_library.rs"]
mod metal_library;
#[path = "front_cheats_ui.rs"]
mod ui;

use front::{Point, Rect, Size, class, ns};
use metal_library::{Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string};
use std::{
    cell::Cell,
    ffi::{CStr, CString, c_char, c_void},
    fs,
    os::unix::fs::symlink,
    ptr::null_mut,
    time::{Duration, Instant},
};
use ui::*;

type Text = *const c_char;
const NIL: Id = null_mut();
const OUTPUT: &str = "output's";
const TID: &str = "1234567890ABCDEF";
const BUILD: &str = "0BD0CAFE0F001234";

unsafe extern "C" {
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    fn objc_retain(object: Id) -> Id;
    fn sel_getName(selector: Id) -> Text;
    fn feo_front_extra_menus(menu: Id);
    fn feo_sync_panel_level();
    fn CFRunLoopRunInMode(mode: Id, seconds: f64, once: bool) -> i32;
    static kCFRunLoopDefaultMode: Id;
    static _dispatch_main_q: u8;
    fn dispatch_async_f(queue: Id, context: Id, callback: unsafe extern "C" fn(Id));
}

struct Pool(Id);
impl Pool {
    fn new() -> Self {
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        unsafe { objc_autoreleasePoolPop(self.0) }
    }
}

mod front {
    use super::*;
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub(crate) struct Point {
        pub x: f64,
        pub y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub(crate) struct Size {
        pub width: f64,
        pub height: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub(crate) struct Rect {
        pub origin: Point,
        pub size: Size,
    }

    pub(crate) fn class(name: &CStr) -> Id {
        let name = match name.to_bytes() {
            b"NSFileManager" => c"FixtureManager",
            b"NSTimer" => c"FixtureTimer",
            b"NSLayoutConstraint" => c"FixtureConstraint",
            _ => name,
        };
        let cls = unsafe { objc_getClass(name.as_ptr()) };
        assert!(!cls.is_null(), "Missing class {name:?}");
        cls
    }
    pub(crate) fn ns(s: &CStr) -> Id {
        unsafe { string(s) }
    }
    #[cfg(not(reference))]
    pub(crate) fn app() -> Id {
        unsafe { NSApp }
    }
    #[cfg(not(reference))]
    pub(crate) fn win() -> Id {
        unsafe { g_win }
    }
}

#[cfg(not(reference))]
mod game_profile {
    pub(crate) struct Game {
        pub program_id: u64,
    }
    pub(crate) fn dm_game_cur() -> *const Game {
        &Game {
            program_id: 0x1234567890ABCDEF,
        }
    }
}

fn sel(s: &CStr) -> Id {
    unsafe { sel_registerName(s.as_ptr()) }
}
fn text(s: Id) -> String {
    if s.is_null() {
        return String::new();
    }
    unsafe {
        CStr::from_ptr(send!(s, c"UTF8String"; Text))
            .to_str()
            .unwrap()
            .into()
    }
}
fn object(s: &str) -> Id {
    ns(&CString::new(s).unwrap())
}
fn array(objects: &[Id]) -> Id {
    unsafe {
        send!(class(c"NSArray"), c"arrayWithObjects:count:", *const Id => objects.as_ptr(), usize => objects.len(); Id)
    }
}
fn objects(array: Id) -> impl Iterator<Item = Id> {
    let n = unsafe { send!(array, c"count"; usize) };
    (0..n).map(move |i| unsafe { send!(array, c"objectAtIndex:", usize => i; Id) })
}
fn url(path: &str) -> Id {
    unsafe { send!(class(c"NSURL"), c"fileURLWithPath:", Id => object(path); Id) }
}

thread_local! {
    static SAMPLE: Cell<usize> = const { Cell::new(0) };
    static MASTER: Cell<bool> = const { Cell::new(false) };
    static SAFE: Cell<bool> = const { Cell::new(false) };
    static ON: Cell<u32> = const { Cell::new(0) };
    static RELOADS: Cell<usize> = const { Cell::new(0) };
    static PANEL: Cell<Id> = const { Cell::new(NIL) };
    static TIMER: Cell<bool> = const { Cell::new(false) };
    static ASK: Cell<usize> = const { Cell::new(0) };
}

fn sample() -> usize {
    SAMPLE.get()
}

mod front_catalog {
    use super::*;
    #[unsafe(no_mangle)]
    pub(crate) extern "C" fn feo_front_catalog(bar: Id) {
        assert_eq!(objects(children(bar)).count(), 1);
        println!("catalog");
    }
}

mod front_dialog {
    use super::*;
    #[unsafe(no_mangle)]
    pub(crate) extern "C" fn modal_alert_run(alert: Id, panel: Id) -> isize {
        assert_eq!(panel, PANEL.get());
        ASK.set(ASK.get() + 1);
        let yes = !(sample() + ASK.get()).is_multiple_of(5);
        println!(
            "ask {:?} {:?} {yes}",
            text(prop(alert, c"setMessageText:")),
            text(prop(alert, c"setInformativeText:"))
        );
        if yes { 1000 } else { 1001 }
    }
}

mod mac_l10n {
    use super::*;
    macro_rules! observe {
        ($($name:ident),*) => {$(
            #[unsafe(no_mangle)]
            pub(crate) extern "C" fn $name(object: Id) {
                assert!(!object.is_null());
                println!("{}", stringify!($name));
            }
        )*}
    }
    observe!(
        dm_mac_l10n_apply,
        dm_mac_l10n_apply_view,
        dm_mac_l10n_apply_window,
        dm_mac_l10n_apply_cheats_rows,
        dm_mac_l10n_apply_alert
    );

    #[unsafe(no_mangle)]
    pub(crate) extern "C" fn dm_mac_l10n_translate_cheat_title(value: Id) -> Id {
        if sample().is_multiple_of(3) {
            object(&format!("L {}", text(value)))
        } else {
            value
        }
    }
    #[unsafe(no_mangle)]
    pub(crate) extern "C" fn dm_mac_l10n_translate_cheat_tooltip(value: Id) -> Id {
        object(&format!("T {}", text(value)))
    }
}

#[unsafe(no_mangle)]
extern "C" fn NSBeep() {
    println!("beep");
}
#[unsafe(no_mangle)]
extern "C" fn dm_log(message: Text) {
    println!("log {:?}", unsafe { CStr::from_ptr(message) });
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheats_build() -> Text {
    match sample() % 19 {
        0 => c"",
        1 => c"short",
        _ => c"0BD0CAFE0F001234",
    }
    .as_ptr()
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheats_dir_path() -> Text {
    if sample().is_multiple_of(17) {
        c""
    } else {
        c"output's"
    }
    .as_ptr()
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheats_version() -> Text {
    if sample().is_multiple_of(4) {
        c""
    } else {
        c"v1.2"
    }
    .as_ptr()
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheats_report() -> Text {
    c"Report 100%".as_ptr()
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheats_master() -> i32 {
    i32::from(MASTER.get())
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheats_master_set(on: i32) {
    MASTER.set(on != 0);
    println!("master {on}");
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheats_safe() -> i32 {
    SAFE.get().into()
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheats_safe_restore() {
    SAFE.set(false);
    println!("restore");
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheats_reload() {
    RELOADS.set(RELOADS.get() + 1);
    println!("reload");
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheats_found() -> i32 {
    (!sample().is_multiple_of(3)).into()
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheats_ncheats() -> i32 {
    (sample() % 23) as i32
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheats_nsources() -> i32 {
    (sample() % 4) as i32
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheats_source(i: i32) -> Text {
    [c"one.cheats.toml", c"don't.cheats.toml", c"魚.cheats.toml"][i as usize].as_ptr()
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheats_nskipped() -> i32 {
    (sample() % 2) as i32
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheats_skipped_name(_: i32) -> Text {
    c"Skipped".as_ptr()
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheats_skipped_why(_: i32) -> Text {
    c"Reason".as_ptr()
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheats_nothers() -> i32 {
    (sample() % 3) as i32
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheats_other(i: i32) -> Text {
    [c"A", c"B"][i as usize].as_ptr()
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheats_other_version(i: i32) -> Text {
    [c"", c"1"][i as usize].as_ptr()
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheat_name_at(i: i32) -> Text {
    let names = [
        c"First - ON",
        c"First - off",
        c"Beta (on)",
        c"日本語 [ON]",
        c" - on",
        c"on",
        c"Colon: On ",
        c"Third) on",
        c"cut\xF0\x9F\x93",
        c"Emoji 😄",
        c"100%@_ON ",
        c"\xef\xbb\xbfmark On",
        c"Repeated\n🙂\n- on",
        c"hello\x80\x80",
        c"日本語 （On）",
        c"Shift \x93\xFA\x96\x7B text",
        c"\xe9clair words",
        c"café",
        c"ON!",
        c"",
    ];
    names[(sample() + i as usize) % names.len()].as_ptr()
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheat_why_at(i: i32) -> Text {
    if i % 4 == 3 { c" (reason)" } else { c"" }.as_ptr()
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheat_section_at(i: i32) -> Text {
    [c"", c"First", c"日本", c"Second"][(i as usize / 3 + sample()) % 4].as_ptr()
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheat_note_at(i: i32) -> Text {
    if i % 2 == 0 { c"Note \xC3" } else { c"" }.as_ptr()
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheat_type_at(_: i32) -> Text {
    c"type".as_ptr()
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheat_value_bounds(_: i32) -> Text {
    c"0..10".as_ptr()
}
fn output(out: *mut c_char, cap: usize, value: &CStr) {
    let raw = value.to_bytes_with_nul();
    assert!(cap >= raw.len());
    unsafe {
        out.cast::<u8>()
            .copy_from_nonoverlapping(raw.as_ptr(), raw.len())
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheat_value_get(i: i32, out: *mut c_char, cap: usize) -> i32 {
    assert_eq!(cap, 64);
    output(out, cap, if i % 2 == 0 { c"3" } else { c"4" });
    1
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheat_value_set(i: i32, value: Text) -> i32 {
    let input = unsafe { CStr::from_ptr(value) };
    println!("set {i} {input:?}");
    if input == c"bad" { -1 } else { 0 }
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheat_preview(i: i32, out: *mut c_char, cap: usize) -> i32 {
    assert_eq!(cap, 1024);
    println!("preview {i}");
    output(out, cap, c"synthetic\n");
    1
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheat_flags_at(i: i32) -> i32 {
    let flags = [
        0,
        64,
        32,
        32 | 64,
        8,
        16,
        128,
        256,
        256 | 128 | 8,
        2,
        4,
        1,
        8,
    ];
    flags[(i as usize + sample() * 7) % flags.len()]
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheat_kind_at(i: i32) -> i32 {
    match (i as usize + sample()) % 10 {
        7 => 1,
        8 => 2,
        9 => 3,
        _ => 0,
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheat_on_at(i: i32) -> i32 {
    ((ON.get() >> i) & 1) as i32
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheat_toggle(i: i32) {
    ON.set(ON.get() ^ (1 << i));
    println!("toggle {i} {}", dm_cheat_on_at(i));
}

fn pump() {
    // Drain through a queued marker. A zero-duration run-loop turn can
    // return before processing a previously enqueued import or focus change.
    thread_local! { static DONE: Cell<bool> = const { Cell::new(false) }; }
    unsafe extern "C" fn finish(_: Id) {
        DONE.set(true);
    }
    DONE.set(false);
    unsafe {
        dispatch_async_f((&raw const _dispatch_main_q).cast_mut().cast(), NIL, finish);
    }
    wait_until(|| DONE.get());
}

fn wait_until(f: impl Fn() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < Duration::from_secs(8), "dispatch timeout");
        unsafe {
            CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.001, true);
        }
    }
}

fn dump(o: Id) {
    println!(
        "node {:?} {:?} {:?} {:?} {} {} {} {} {} {} {} {}",
        text(prop(o, c"setTitle:")),
        text(prop(o, c"setStringValue:")),
        text(prop(o, c"setToolTip:")),
        text(prop(o, c"key")),
        action(o),
        read(o, c"setTag:"),
        read(o, c"setState:"),
        read(o, c"setKeyEquivalentModifierMask:"),
        is_enabled(o),
        read(o, c"setHidden:"),
        read(o, c"setSpacing:"),
        !weak(o, c"setTarget:").is_null()
    );
}

fn panel_controls(window: Id) -> (Id, Id, Id, Id, Id) {
    let content = prop(window, c"setContentView:");
    let items: Vec<_> = objects(children(content)).collect();
    let [top, scroll, details, bottom] = items[..] else {
        panic!("missing controls")
    };
    let doc = prop(scroll, c"setDocumentView:");
    let stack = objects(children(doc)).next().unwrap();
    assert!(unsafe { send!(doc, c"isFlipped"; bool) });
    (top, stack, details, bottom, content)
}

fn snapshot(window: Id) {
    let (top, stack, details, bottom, _) = panel_controls(window);
    println!("panel {}", read(window, c"setLevel:"));
    for parent in [top, stack, bottom] {
        dump(parent);
        for child in objects(children(parent)) {
            dump(child);
            for obj in objects(children(child)) {
                dump(obj);
            }
        }
    }
    dump(details);
}

fn notice(field: Id, movement: isize) -> Id {
    unsafe {
        let dict = send!(class(c"NSDictionary"), c"dictionaryWithObject:forKey:",
            Id => num(movement), Id => ns(c"NSTextMovement"); Id);
        send!(class(c"NSNotification"), c"notificationWithName:object:userInfo:",
            Id => ns(c"test"), Id => field, Id => dict; Id)
    }
}

fn edit(p: Id, delegate: Id) {
    let (top, stack, details, _, _) = panel_controls(p);
    let tools = objects(children(top)).last().unwrap();
    let search = objects(children(tools)).last().unwrap();
    let query = [c"", c"oN", c"日", c"e", c"second", c"😄", c"zzz", c"É"];
    put(
        search,
        c"setStringValue:",
        ns(query[sample() % query.len()]),
    );
    invoke(delegate, c"controlTextDidChange:", notice(search, 0));
    pump();
    snapshot(p);
    put(search, c"setStringValue:", ns(c""));
    invoke(delegate, c"controlTextDidChange:", notice(search, 0));
    pump();
    let controls: Vec<Id> = objects(children(stack))
        .flat_map(|row| objects(children(row)))
        .collect();
    for cmd in ["infoClicked:", "cheatClicked:", "copyCompile:"] {
        if let Some(&button) = controls
            .iter()
            .find(|&&b| action(b) == cmd && is_enabled(b))
        {
            click(button);
            dump(details);
        }
    }
    let field = controls
        .iter()
        .copied()
        .find(|&v| !prop(v, c"setPlaceholderString:").is_null())
        .unwrap_or(search);
    put(p, c"key", num(1));
    put(field, c"editor", num(1));
    put(
        field,
        c"setStringValue:",
        ns(if sample().is_multiple_of(2) {
            c"bad"
        } else {
            c"6"
        }),
    );
    invoke(delegate, c"windowDidBecomeKey:", NIL);
    pump();
    assert_eq!(read(p, c"key"), 1);
    unsafe { send!(delegate, c"tick"; ()) }
    dump(field);
    put(field, c"editor", NIL);
    let cancel = sel(if sample().is_multiple_of(3) {
        c"cancelOperation:"
    } else {
        c"other:"
    });
    let handled = unsafe {
        send!(delegate, c"control:textView:doCommandBySelector:",
        Id => field, Id => NIL, Id => cancel; bool)
    };
    println!("handled {handled}");
    if !handled {
        let movement = [0, 16, 17, 23][sample() % 4];
        invoke(
            delegate,
            c"controlTextDidEndEditing:",
            notice(field, movement),
        );
    }
    pump();
    dump(field);
    // A stale field's end-edit notification must not update a replacement row.
    let old = Owned(unsafe { objc_retain(field) });
    put(search, c"setStringValue:", ns(c"missing"));
    invoke(delegate, c"controlTextDidChange:", notice(search, 0));
    invoke(delegate, c"controlTextDidEndEditing:", notice(old.0, 0));
    put(search, c"setStringValue:", ns(c""));
    invoke(delegate, c"controlTextDidChange:", notice(search, 0));
    pump();
}

fn files(panel: Id, delegate: Id) {
    let (_, _, _, bottom, content) = panel_controls(panel);
    let find = objects(children(bottom))
        .find(|&v| action(v) == "findCheats:")
        .unwrap();
    let tid = if sample().is_multiple_of(2) {
        TID.to_ascii_lowercase()
    } else {
        TID.to_owned()
    };
    let library = "Library/Application Support";
    let dir = match sample() % 3 {
        0 => format!("{library}/Ryujinx/mods/contents/{tid}/cheats"),
        1 => format!("{library}/Ryujinx/mods/contents/{tid}/pack/cheats"),
        _ => format!("{library}/yuzu/load/{TID}/pack/cheats"),
    };
    fs::create_dir_all(&dir).unwrap();
    for file in [
        "enabled.txt",
        "0000000000000001.txt",
        "invalid",
        "G000000000000000.txt",
        "0bd0cafe0f001234.TXT",
        "0000000000000000.old.txt",
    ] {
        fs::write(format!("{dir}/{file}"), "fixture").unwrap();
    }
    click(find);
    assert!(!is_enabled(find));
    click(find);
    if sample().is_multiple_of(8) {
        put(panel, c"visible", NIL);
    }
    wait_until(|| is_enabled(find));
    put(panel, c"visible", num(1));
    fs::remove_dir_all("Library/Application Support").unwrap();

    // The same destination can arrive by a symlink or hard link. Neither
    // should ask a replacement question or change that file.
    fs::create_dir_all(OUTPUT).unwrap();
    fs::create_dir("inputs").unwrap();
    let known = format!("{BUILD}.txt");
    let name = [
        "example.txt",
        "1234567890abcdef.txt",
        "0bd0cafe0f001234.TXT",
        "0bd0cafe0f001234 suffix.txt",
        "café.cheats.TOML",
        "other.md",
        "00000000000000fF.txt",
        "😄 list.txt",
        "one.cheats.toml",
    ][sample() % 9];
    let path = format!("inputs/{name}");
    let dest = format!("{OUTPUT}/{known}");
    if !sample().is_multiple_of(3) {
        fs::write(&dest, "old").unwrap();
        fs::write(format!("{dest}.bak"), "older").unwrap();
    }
    match sample() % 7 {
        1 if fs::exists(&dest).unwrap() => fs::hard_link(&dest, &path).unwrap(),
        2 if fs::exists(&dest).unwrap() => symlink(format!("../{dest}"), &path).unwrap(),
        3 => {}
        _ => fs::write(&path, "synthetic").unwrap(),
    }
    let info = instance(class(c"NSView"));
    let urls = children(info);
    if !sample().is_multiple_of(37) {
        unsafe { send!(urls, c"addObject:", Id => url(&path); ()) }
    }
    if sample().is_multiple_of(4) {
        fs::write("inputs/other.cheats.toml", "second").unwrap();
        unsafe { send!(urls, c"addObject:", Id => url("inputs/other.cheats.toml"); ()) }
    }
    let can = unsafe { send!(content, c"draggingEntered:", Id => info; usize) };
    let accepted = if sample().is_multiple_of(5) {
        put(info, c"setRepresentedObject:", url(&path));
        invoke(delegate, c"importFound:", info);
        false
    } else {
        unsafe { send!(content, c"performDragOperation:", Id => info; bool) }
    };
    pump();
    let mut output = Vec::new();
    for entry in fs::read_dir(OUTPUT).unwrap() {
        let entry = entry.unwrap();
        output.push((entry.file_name(), fs::read_to_string(entry.path()).unwrap()));
    }
    output.sort_unstable();
    println!(
        "files {can} {accepted} {} {} {output:?}",
        RELOADS.get(),
        ASK.get()
    );
    assert!(!fs::exists("stage").unwrap());
    fs::remove_dir_all("inputs").unwrap();
    fs::remove_dir_all(OUTPUT).unwrap();
}

fn run(i: usize) {
    println!("round {i}");
    SAMPLE.set(i);
    MASTER.set(i.is_multiple_of(2));
    SAFE.set(i.is_multiple_of(5));
    ON.set((i as u32).wrapping_mul(0x64cd_f24f));
    RELOADS.set(0);
    ASK.set(0);
    let game = unsafe { g_win };
    put(game, c"setLevel:", num([0, 3, 7, -1][i % 4]));
    let menu = {
        let _pool = Pool::new();
        let bar = instance(class(c"NSMenu"));
        unsafe {
            feo_front_extra_menus(bar);
        }
        let item = objects(children(bar)).next().unwrap();
        assert_eq!(text(prop(item, c"setTitle:")), "Cheats");
        Owned(unsafe { objc_retain(prop(item, c"setSubmenu:")) })
    };
    pump();
    assert_eq!(
        TIMER.get(),
        std::env::var("DM_CHEATS_WINDOW").as_deref() == Ok("1")
    );
    let target = weak(menu.0, c"setDelegate:");
    assert!(!target.is_null());
    for row in objects(children(menu.0)) {
        dump(row);
        if action(row) == "showPanel:" {
            click(row);
        }
    }
    let panel = PANEL.get();
    assert!(!panel.is_null() && TIMER.get());
    assert!(unsafe { send!(panel, c"canBecomeKeyWindow"; bool) });
    let delegate = weak(panel, c"setDelegate:");
    assert!(!delegate.is_null());
    unsafe { feo_sync_panel_level() };
    snapshot(panel);
    for cmd in [
        "toggleCheat:",
        "toggleMaster:",
        "restoreSafe:",
        "copyBuildID:",
        "openCheatsFolder:",
        "reloadCheats:",
    ] {
        if let Some(row) = objects(children(menu.0)).find(|&v| action(v) == cmd) {
            click(row);
        }
    }
    invoke(target, c"menuNeedsUpdate:", menu.0);
    for row in objects(children(menu.0)) {
        dump(row);
    }
    invoke(delegate, c"selectAllCheats:", NIL);
    invoke(delegate, c"deselectAllCheats:", NIL);
    invoke(delegate, c"copyBuildID:", NIL);
    invoke(delegate, c"showReport:", NIL);
    pump();
    edit(panel, delegate);
    files(panel, delegate);
    invoke(delegate, c"appResignedActive:", NIL);
    assert!(!TIMER.get());
    invoke(delegate, c"appBecameActive:", NIL);
    wait_until(|| TIMER.get());
    assert!(unsafe { send!(delegate, c"windowShouldClose:", Id => game; bool) });
    assert!(!unsafe { send!(delegate, c"windowShouldClose:", Id => panel; bool) });
    assert!(!TIMER.get());
    pump();
}

fn main() {
    let _pool = Pool::new();
    let home = std::env::current_dir().unwrap();
    assert_eq!(std::env::var_os("HOME").unwrap(), home);
    assert!(
        home.parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("front-cheats.")
    );
    for (root, file) in [
        ("external", "AAFF001122334455"),
        ("network", "FFFFFFFFFFFFFFFF"),
    ] {
        let path = format!("{root}/atmosphere/contents/{TID}/cheats");
        fs::create_dir_all(&path).unwrap();
        fs::write(format!("{path}/{file}.txt"), "fixture").unwrap();
    }
    install();
    for i in 0..256 {
        let _pool = Pool::new();
        run(i);
    }
}
