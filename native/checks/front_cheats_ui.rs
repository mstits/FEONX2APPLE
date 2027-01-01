// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! AppKit test doubles. Model weak targets, retained children and editable
//! fields using Foundation objects. No real UI, clipboard, volume listing,
//! timers, launch services or user preferences are involved.
use super::*;
type Ptr = *const c_void;

unsafe extern "C" {
    fn objc_getAssociatedObject(object: Id, key: Ptr) -> Id;
    fn objc_setAssociatedObject(object: Id, key: Ptr, value: Id, policy: usize);
    fn objc_allocateClassPair(parent: Id, name: Text, bytes: usize) -> Id;
    fn objc_registerClassPair(cls: Id);
    fn object_getClass(object: Id) -> Id;
    fn class_addMethod(cls: Id, selector: Id, method: Ptr, types: Text) -> bool;
}

#[unsafe(no_mangle)]
pub(super) static mut NSApp: Id = NIL;
#[unsafe(no_mangle)]
pub(super) static mut g_win: Id = NIL;
#[unsafe(no_mangle)]
static mut NSPasteboardTypeString: Id = NIL;
#[unsafe(no_mangle)]
static mut NSPasteboardTypeFileURL: Id = NIL;
#[unsafe(no_mangle)]
static mut NSPasteboardURLReadingFileURLsOnlyKey: Id = NIL;
#[unsafe(no_mangle)]
static mut NSApplicationDidResignActiveNotification: Id = NIL;
#[unsafe(no_mangle)]
static mut NSApplicationDidBecomeActiveNotification: Id = NIL;
#[unsafe(no_mangle)]
static NSFontWeightRegular: f64 = 0.;

pub(super) fn prop(o: Id, key: &CStr) -> Id {
    unsafe { objc_getAssociatedObject(o, sel(key)) }
}
pub(super) fn put(o: Id, key: &CStr, v: Id) {
    unsafe { objc_setAssociatedObject(o, sel(key), v, 1) }
}
pub(super) fn num(i: isize) -> Id {
    unsafe { send!(class(c"NSNumber"), c"numberWithInteger:", isize => i; Id) }
}
pub(super) fn read(o: Id, key: &CStr) -> isize {
    unsafe { send!(prop(o,key), c"integerValue"; isize) }
}
pub(super) fn instance(cls: Id) -> Id {
    unsafe { send!(send!(cls, c"new"; Id), c"autorelease"; Id) }
}
pub(super) fn children(o: Id) -> Id {
    let list = prop(o, c"children");
    if !list.is_null() {
        return list;
    }
    let list = unsafe { send!(class(c"NSMutableArray"), c"array"; Id) };
    put(o, c"children", list);
    list
}
pub(super) fn weak(o: Id, key: &CStr) -> Id {
    unsafe { send!(prop(o, key), c"anyObject"; Id) }
}
pub(super) fn action(o: Id) -> String {
    text(prop(o, c"action"))
}
pub(super) fn is_enabled(o: Id) -> bool {
    prop(o, c"setEnabled:").is_null() || read(o, c"setEnabled:") != 0
}
pub(super) fn invoke(o: Id, cmd: &CStr, sender: Id) {
    assert!(!o.is_null(), "no target for {cmd:?}");
    unsafe {
        let call: unsafe extern "C" fn(Id, Id, Id) =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        call(o, sel(cmd), sender);
    }
}
pub(super) fn click(button: Id) {
    invoke(
        weak(button, c"setTarget:"),
        &CString::new(action(button)).unwrap(),
        button,
    );
}

extern "C" fn set(o: Id, cmd: Id, value: Id) {
    unsafe { objc_setAssociatedObject(o, cmd, value, 1) }
}
extern "C" fn set_weak(o: Id, cmd: Id, v: Id) {
    let table = unsafe { send!(class(c"NSHashTable"), c"weakObjectsHashTable"; Id) };
    if !v.is_null() {
        unsafe { send!(table, c"addObject:", Id => v; ()) }
    }
    set(o, cmd, table);
}
extern "C" fn set_int(o: Id, cmd: Id, v: isize) {
    set(o, cmd, num(v));
}
extern "C" fn set_flag(o: Id, cmd: Id, v: bool) {
    set(o, cmd, num(v.into()));
}
extern "C" fn set_action(o: Id, _: Id, value: Id) {
    if !value.is_null() {
        put(
            o,
            c"action",
            ns(unsafe { CStr::from_ptr(sel_getName(value)) }),
        );
    }
}
extern "C" fn title(o: Id, _: Id) -> Id {
    prop(o, c"setTitle:")
}
extern "C" fn string_value(o: Id, _: Id) -> Id {
    let value = prop(o, c"setStringValue:");
    if value.is_null() { ns(c"") } else { value }
}
extern "C" fn tag(o: Id, _: Id) -> isize {
    read(o, c"setTag:")
}
extern "C" fn level(o: Id, _: Id) -> isize {
    read(o, c"setLevel:")
}
extern "C" fn editor(o: Id, _: Id) -> Id {
    prop(o, c"editor")
}
extern "C" fn abort(o: Id, _: Id) -> bool {
    put(o, c"editor", NIL);
    println!("abort {}", tag(o, NIL));
    true
}
extern "C" fn identity(o: Id, _: Id) -> Id {
    o
}
extern "C" fn shared(cls: Id, _: Id) -> Id {
    instance(cls)
}
extern "C" fn add(o: Id, _: Id, child: Id) {
    set_weak(child, sel(c"parent"), o);
    unsafe { send!(children(o), c"addObject:", Id => child; ()) }
}
extern "C" fn remove(o: Id, _: Id) {
    let p = weak(o, c"parent");
    assert!(!p.is_null());
    unsafe { send!(children(p), c"removeObjectIdenticalTo:", Id => o; ()) }
}
extern "C" fn clear(o: Id, _: Id) {
    unsafe { send!(children(o), c"removeAllObjects"; ()) }
}
extern "C" fn items(o: Id, _: Id) -> Id {
    children(o)
}
extern "C" fn init_menu(o: Id, _: Id, label: Id) -> Id {
    assert_eq!(text(label), "Cheats");
    put(o, c"setTitle:", label);
    o
}
extern "C" fn menu_item(o: Id, _: Id, label: Id, action: Id, key: Id) -> Id {
    assert!(!label.is_null() && !key.is_null());
    let item = instance(class(c"NSMenuItem"));
    put(item, c"setTitle:", label);
    put(item, c"key", key);
    set_action(item, NIL, action);
    add(o, NIL, item);
    item
}
extern "C" fn get_object(o: Id, _: Id) -> Id {
    prop(o, c"setRepresentedObject:")
}
extern "C" fn popup(o: Id, _: Id, item: Id, at: Point, button: Id) -> bool {
    assert!(item.is_null() && !button.is_null());
    assert_eq!((at.x, at.y), (0., 200.));
    for i in objects(children(o)) {
        let name = text(title(i, NIL));
        assert!(!name.starts_with("FFFFFFFFFFFFFFFF"));
        println!("found {} {}", name.split(" — ").next().unwrap(), action(i));
    }
    true
}
extern "C" fn init_panel(o: Id, _: Id, r: Rect, style: usize, backing: usize, defer: bool) -> Id {
    assert_eq!((r.size.width, r.size.height), (480., 560.));
    assert_eq!((style, backing, defer), (27, 2, false));
    assert!(PANEL.get().is_null());
    PANEL.set(o);
    o
}
extern "C" fn init_frame(o: Id, _: Id, _: Rect) -> Id {
    if unsafe { send!(o, c"isKindOfClass:", Id => class(c"NSScrollView"); bool) } {
        put(o, c"setContentView:", instance(class(c"NSView")));
    }
    o
}
extern "C" fn frame(o: Id, _: Id) -> Rect {
    let game = o == unsafe { g_win };
    Rect {
        origin: Point { x: 12., y: 22. },
        size: Size {
            width: 800.,
            height: if game { 620. } else { 560. },
        },
    }
}
extern "C" fn bounds(_: Id, _: Id) -> Rect {
    Rect {
        origin: Point {
            x: 0.,
            y: (sample() % 4) as f64 * 150.,
        },
        size: Size {
            width: 400.,
            height: 200.,
        },
    }
}
extern "C" fn origin(_: Id, cmd: Id, p: Point) {
    if cmd == sel(c"setFrameOrigin:") {
        assert_eq!((p.x, p.y), (820., 82.));
    } else {
        println!("scroll {} {}", p.x, p.y);
    }
}
extern "C" fn min_size(_: Id, _: Id, s: Size) {
    assert_eq!((s.width, s.height), (360., 260.));
}
extern "C" fn save(_: Id, _: Id, value: Id) -> bool {
    assert_eq!(text(value), "DmCheatsPanel");
    false
}
extern "C" fn window(_: Id, _: Id) -> Id {
    PANEL.get()
}
extern "C" fn visible(o: Id, _: Id) -> bool {
    read(o, c"visible") != 0
}
extern "C" fn order(o: Id, cmd: Id, _: Id) {
    let shown = cmd == sel(c"orderFront:");
    put(o, c"visible", num(shown.into()));
    println!("order {shown}");
}
extern "C" fn key(o: Id, _: Id) -> bool {
    read(o, c"key") != 0
}
extern "C" fn make_key(o: Id, _: Id) {
    assert_eq!(o, unsafe { g_win });
    put(PANEL.get(), c"key", NIL);
    println!("key");
}
extern "C" fn content(o: Id, _: Id) -> Id {
    prop(o, c"setContentView:")
}
extern "C" fn stack(cls: Id, _: Id, views: Id) -> Id {
    let s = instance(cls);
    for v in objects(views) {
        add(s, NIL, v);
    }
    s
}
extern "C" fn label(cls: Id, _: Id, title: Id) -> Id {
    let l = instance(cls);
    put(l, c"setStringValue:", title);
    l
}
extern "C" fn button(cls: Id, cmd: Id, title: Id, target: Id, action: Id) -> Id {
    let b = instance(cls);
    let title = if cmd == sel(c"buttonWithImage:target:action:") {
        ns(c"icon")
    } else {
        title
    };
    put(b, c"setTitle:", title);
    set_weak(b, sel(c"setTarget:"), target);
    set_action(b, NIL, action);
    b
}
extern "C" fn icon(cls: Id, _: Id, name: Id, desc: Id) -> Id {
    assert_eq!(text(name), "info.circle");
    assert_eq!(text(desc), "Details");
    if sample().is_multiple_of(5) {
        NIL
    } else {
        instance(cls)
    }
}
extern "C" fn color(_: Id, cmd: Id) -> Id {
    ns(unsafe { CStr::from_ptr(sel_getName(cmd)) })
}
extern "C" fn size(_: Id, _: Id) -> f64 {
    12.
}
extern "C" fn font(cls: Id, _: Id, size: f64) -> Id {
    assert_eq!(size, 12.);
    instance(cls)
}
extern "C" fn mono(cls: Id, cmd: Id, size: f64, weight: f64) -> Id {
    assert_eq!(weight, 0.);
    font(cls, cmd, size)
}
extern "C" fn spacing(o: Id, cmd: Id, n: f64) {
    set_int(o, cmd, n as isize);
}
extern "C" fn priority(_: Id, _: Id, n: f32, dir: isize) {
    assert!(n == 250. || n == 1000.);
    assert_eq!(dir, 0);
}
extern "C" fn insets(_: Id, _: Id, edges: Rect) {
    assert_eq!(
        (
            edges.origin.x,
            edges.origin.y,
            edges.size.width,
            edges.size.height
        ),
        (8., 8., 8., 8.)
    );
}
extern "C" fn equal(o: Id, _: Id, b: Id) -> Id {
    assert!(!b.is_null());
    o
}
extern "C" fn constraint(o: Id, cmd: Id, b: Id, n: f64) -> Id {
    if n != 0. {
        println!("constraint {n}");
    }
    equal(o, cmd, b)
}
extern "C" fn width(o: Id, _: Id, n: f64) -> Id {
    assert_eq!(n, 90.);
    o
}
extern "C" fn activate(_: Id, _: Id, constraints: Id) {
    let count = objects(constraints).count();
    assert!(matches!(count, 7 | 15));
}
extern "C" fn timer(cls: Id, _: Id, t: f64, target: Id, cmd: Id, info: Id, repeat: bool) -> Id {
    assert_eq!(t, 1.);
    assert!(repeat && info.is_null() && !TIMER.replace(true));
    assert_eq!(target, weak(PANEL.get(), c"setDelegate:"));
    assert_eq!(cmd, sel(c"tick"));
    println!("start");
    instance(cls)
}
extern "C" fn valid(_: Id, _: Id) -> bool {
    TIMER.get()
}
extern "C" fn invalidate(_: Id, _: Id) {
    assert!(TIMER.replace(false));
    println!("stop");
}
extern "C" fn alert_button(o: Id, _: Id, name: Id) -> Id {
    println!("alert-button {}", text(name));
    o
}
extern "C" fn clear_board(_: Id, _: Id) -> isize {
    1
}
extern "C" fn paste(_: Id, _: Id, value: Id, kind: Id) -> bool {
    assert_eq!(kind, unsafe { NSPasteboardTypeString });
    println!("copy {:?}", text(value));
    true
}
extern "C" fn read_urls(o: Id, _: Id, classes: Id, options: Id) -> Id {
    assert_eq!(objects(classes).next(), Some(class(c"NSURL")));
    let key = unsafe { NSPasteboardURLReadingFileURLsOnlyKey };
    let flag = unsafe { send!(options, c"objectForKey:", Id => key; Id) };
    assert!(unsafe { send!(flag, c"boolValue"; bool) });
    children(o)
}
extern "C" fn open(_: Id, _: Id, url: Id) -> bool {
    assert_eq!(
        text(unsafe { send!(url, c"lastPathComponent"; Id) }),
        OUTPUT
    );
    println!("folder");
    true
}

// Use the real Foundation file APIs beneath the isolated working directory.
// Restrict discovery to synthetic folders and force staging into this tree.
#[unsafe(no_mangle)]
extern "C" fn fixture_home() -> Id {
    let home = std::env::var("HOME").unwrap();
    assert!(home.contains("front-cheats."));
    object(&home)
}
#[cfg(not(reference))]
#[unsafe(export_name = "NSHomeDirectory")]
extern "C" fn test_home() -> Id {
    fixture_home()
}

extern "C" fn volumes(_: Id, _: Id, keys: Id, options: usize) -> Id {
    assert_eq!(objects(keys).count(), 1);
    assert_eq!(options, 2);
    let volume = |name: &str, local: bool| {
        let v = instance(class(c"FixtureVolume"));
        put(
            v,
            c"path",
            object(&format!("{}/{name}", text(fixture_home()))),
        );
        put(v, c"local", num(isize::from(local)));
        v
    };
    array(&[volume("external", true), volume("network", false)])
}
extern "C" fn volume_path(o: Id, _: Id) -> Id {
    prop(o, c"path")
}
extern "C" fn resource(o: Id, _: Id, out: *mut Id, _: Id, err: *mut Id) -> bool {
    assert!(err.is_null());
    unsafe {
        *out = prop(o, c"local");
    }
    true
}
extern "C" fn stage(
    _: Id,
    _: Id,
    dir: usize,
    domain: usize,
    dest: Id,
    create: bool,
    _: *mut Id,
) -> Id {
    assert_eq!((dir, domain, create), (99, 1, true));
    assert_eq!(
        text(unsafe { send!(dest, c"lastPathComponent"; Id) }),
        OUTPUT
    );
    fs::create_dir("stage").unwrap();
    url("stage")
}

fn subclass(base: Id, name: &CStr) -> Id {
    let c = unsafe { objc_allocateClassPair(base, name.as_ptr(), 0) };
    assert!(!c.is_null(), "class {name:?}");
    c
}

macro_rules! methods {
    ($cls:expr, $($sel:literal => $method:ident, $types:literal);+ $(;)?) => {{
        let cls = $cls;
        $(assert!(
            unsafe { class_addMethod(cls, sel($sel), $method as Ptr, $types.as_ptr()) },
            "selector {:?}", $sel
        );)+
    }};
}

fn view_methods(v: Id) {
    methods!(v,
        c"setTitle:" => set, c"v@:@";
        c"setStringValue:" => set, c"v@:@";
        c"setToolTip:" => set, c"v@:@";
        c"setPlaceholderString:" => set, c"v@:@";
        c"setContentView:" => set, c"v@:@";
        c"setDocumentView:" => set, c"v@:@";
        c"setSubmenu:" => set, c"v@:@";
        c"setRepresentedObject:" => set, c"v@:@";
        c"setMessageText:" => set, c"v@:@";
        c"setInformativeText:" => set, c"v@:@";
        c"setTextColor:" => set, c"v@:@";
        c"setFont:" => set, c"v@:@";
        c"registerForDraggedTypes:" => set, c"v@:@";
        c"setDelegate:" => set_weak, c"v@:@";
        c"setTarget:" => set_weak, c"v@:@";
        c"setAction:" => set_action, c"v@::";
        c"setKeyEquivalentModifierMask:" => set_int, c"v@:Q";
        c"setTag:" => set_int, c"v@:q";
        c"setState:" => set_int, c"v@:q";
        c"setLevel:" => set_int, c"v@:q";
        c"setCollectionBehavior:" => set_int, c"v@:Q";
        c"setLineBreakMode:" => set_int, c"v@:q";
        c"setControlSize:" => set_int, c"v@:Q";
        c"setOrientation:" => set_int, c"v@:q";
        c"setAlignment:" => set_int, c"v@:q";
        c"setMaximumNumberOfLines:" => set_int, c"v@:q";
        c"setEnabled:" => set_flag, c"v@:B";
        c"setHidden:" => set_flag, c"v@:B";
        c"setAutoenablesItems:" => set_flag, c"v@:B";
        c"setReleasedWhenClosed:" => set_flag, c"v@:B";
        c"setFloatingPanel:" => set_flag, c"v@:B";
        c"setBecomesKeyOnlyIfNeeded:" => set_flag, c"v@:B";
        c"setHasVerticalScroller:" => set_flag, c"v@:B";
        c"setAutohidesScrollers:" => set_flag, c"v@:B";
        c"setSendsSearchStringImmediately:" => set_flag, c"v@:B";
        c"setTranslatesAutoresizingMaskIntoConstraints:" => set_flag, c"v@:B";
        c"setSelectable:" => set_flag, c"v@:B";
        c"setActive:" => set_flag, c"v@:B";
        c"setBordered:" => set_flag, c"v@:B";
        c"title" => title, c"@@:";
        c"stringValue" => string_value, c"@@:";
        c"tag" => tag, c"q@:";
        c"level" => level, c"q@:";
        c"currentEditor" => editor, c"@@:";
        c"abortEditing" => abort, c"B@:";
        c"contentView" => content, c"@@:";
        c"cell" => identity, c"@@:";
        c"representedObject" => get_object, c"@@:";
        c"addSubview:" => add, c"v@:@";
        c"addArrangedSubview:" => add, c"v@:@";
        c"removeFromSuperview" => remove, c"v@:";
        c"arrangedSubviews" => items, c"@@:";
        c"addItem:" => add, c"v@:@";
        c"removeAllItems" => clear, c"v@:";
        c"initWithTitle:" => init_menu, c"@@:@";
        c"addItemWithTitle:action:keyEquivalent:" => menu_item, c"@@:@:@";
        c"popUpMenuPositioningItem:atLocation:inView:" => popup, c"B@:@{CGPoint=dd}@";
        c"initWithContentRect:styleMask:backing:defer:" => init_panel, c"@@:{CGRect={CGPoint=dd}{CGSize=dd}}QQB";
        c"initWithFrame:" => init_frame, c"@@:{CGRect={CGPoint=dd}{CGSize=dd}}";
        c"frame" => frame, c"{CGRect={CGPoint=dd}{CGSize=dd}}@:";
        c"bounds" => bounds, c"{CGRect={CGPoint=dd}{CGSize=dd}}@:";
        c"setFrameOrigin:" => origin, c"v@:{CGPoint=dd}";
        c"setBoundsOrigin:" => origin, c"v@:{CGPoint=dd}";
        c"setMinSize:" => min_size, c"v@:{CGSize=dd}";
        c"setFrameUsingName:" => save, c"B@:@";
        c"setFrameAutosaveName:" => save, c"B@:@";
        c"window" => window, c"@@:";
        c"isVisible" => visible, c"B@:";
        c"isKeyWindow" => key, c"B@:";
        c"makeKeyWindow" => make_key, c"v@:";
        c"orderFront:" => order, c"v@:@";
        c"orderOut:" => order, c"v@:@";
        c"setSpacing:" => spacing, c"v@:d";
        c"setContentHuggingPriority:forOrientation:" => priority, c"v@:fq";
        c"setContentCompressionResistancePriority:forOrientation:" => priority, c"v@:fq";
        c"setEdgeInsets:" => insets, c"v@:{NSEdgeInsets=dddd}";
        c"topAnchor" => identity, c"@@:";
        c"leadingAnchor" => identity, c"@@:";
        c"trailingAnchor" => identity, c"@@:";
        c"bottomAnchor" => identity, c"@@:";
        c"widthAnchor" => identity, c"@@:";
        c"constraintEqualToAnchor:" => equal, c"@@:@";
        c"constraintEqualToAnchor:constant:" => constraint, c"@@:@d";
        c"constraintLessThanOrEqualToAnchor:constant:" => constraint, c"@@:@d";
        c"constraintEqualToConstant:" => width, c"@@:d";
        c"addButtonWithTitle:" => alert_button, c"@@:@";
        c"isValid" => valid, c"B@:";
        c"invalidate" => invalidate, c"v@:";
        c"clearContents" => clear_board, c"q@:";
        c"setString:forType:" => paste, c"B@:@@";
        c"openURL:" => open, c"B@:@";
        c"draggingPasteboard" => identity, c"@@:";
        c"readObjectsForClasses:options:" => read_urls, c"@@:@@";
    );
}

pub(super) fn install() {
    let root = class(c"NSObject");
    let view = subclass(root, c"NSView");
    view_methods(view);
    let meta = unsafe { object_getClass(view) };
    methods!(meta,
        c"separatorItem" => shared, c"@@:";
        c"generalPasteboard" => shared, c"@@:";
        c"sharedWorkspace" => shared, c"@@:";
        c"stackViewWithViews:" => stack, c"@@:@";
        c"labelWithString:" => label, c"@@:@";
        c"wrappingLabelWithString:" => label, c"@@:@";
        c"textFieldWithString:" => label, c"@@:@";
        c"buttonWithTitle:target:action:" => button, c"@@:@@:";
        c"buttonWithImage:target:action:" => button, c"@@:@@:";
        c"checkboxWithTitle:target:action:" => button, c"@@:@@:";
        c"imageWithSystemSymbolName:accessibilityDescription:" => icon, c"@@:@@";
        c"secondaryLabelColor" => color, c"@@:";
        c"systemOrangeColor" => color, c"@@:";
        c"smallSystemFontSize" => size, c"d@:";
        c"systemFontSize" => size, c"d@:";
        c"boldSystemFontOfSize:" => font, c"@@:d";
        c"monospacedSystemFontOfSize:weight:" => mono, c"@@:dd";
        c"activateConstraints:" => activate, c"v@:@";
        c"scheduledTimerWithTimeInterval:target:selector:userInfo:repeats:" => timer, c"@@:d@:@B";
    );
    unsafe { objc_registerClassPair(view) };
    for name in [
        c"NSPanel",
        c"NSButton",
        c"NSStackView",
        c"NSTextField",
        c"NSSearchField",
        c"NSScrollView",
        c"NSMenu",
        c"NSMenuItem",
        c"NSImage",
        c"NSFont",
        c"NSColor",
        c"FixtureConstraint",
        c"NSWorkspace",
        c"NSPasteboard",
        c"NSAlert",
        c"FixtureTimer",
    ] {
        unsafe { objc_registerClassPair(subclass(view, name)) };
    }
    #[cfg(reference)]
    for name in [c"DmCheatsNSPanel", c"DmCheatsDropView", c"DmCheatsDocView"] {
        view_methods(class(name));
    }
    let volume = subclass(root, c"FixtureVolume");
    methods!(volume,
        c"path" => volume_path, c"@@:";
        c"getResourceValue:forKey:error:" => resource, c"B@:^@@^@";
    );
    unsafe { objc_registerClassPair(volume) };
    let fm = subclass(
        unsafe { objc_getClass(c"NSFileManager".as_ptr()) },
        c"FixtureManager",
    );
    methods!(fm,
        c"mountedVolumeURLsIncludingResourceValuesForKeys:options:" => volumes, c"@@:@Q";
        c"URLForDirectory:inDomain:appropriateForURL:create:error:" => stage, c"@@:QQ@B^@";
    );
    let meta = unsafe { object_getClass(fm) };
    methods!(meta, c"defaultManager" => shared, c"@@:");
    unsafe {
        objc_registerClassPair(fm);
        NSApp = instance(root);
        g_win = instance(view);
        NSPasteboardTypeString = ns(c"text");
        NSPasteboardTypeFileURL = ns(c"url");
        NSPasteboardURLReadingFileURLsOnlyKey = ns(c"file-urls");
        NSApplicationDidResignActiveNotification = ns(c"Resign");
        NSApplicationDidBecomeActiveNotification = ns(c"Activate");
    }
}
