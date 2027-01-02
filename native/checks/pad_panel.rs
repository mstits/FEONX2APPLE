// SPDX-License-Identifier: MIT
//! Headless controller mapping sessions. Both variants dispatch real Objective-C
//! messages to Rust doubles built on Foundation, with no AppKit dependency.
#[cfg(not(reference))]
#[path = "../mapping.rs"]
mod mapping;
#[path = "../metal_library.rs"]
mod metal_library;
#[cfg(not(reference))]
#[path = "../pad_panel.rs"]
mod panel;
#[path = "../profile.rs"]
mod profile;

use metal_library::{Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string};
use std::{
    cell::Cell,
    ffi::{CStr, CString, c_char, c_void},
    io::Write,
    ptr::null_mut,
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
    },
};

type Cf = *const c_void;
type Text = *const c_char;
const NIL: Id = null_mut();
const PHYSICAL: usize = 24;
const SHARED: usize = 27;

unsafe extern "C" {
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    fn objc_retain(obj: Id) -> Id;
    fn objc_allocateClassPair(base: Id, name: Text, extra: usize) -> Id;
    fn objc_registerClassPair(class: Id);
    fn object_getClass(object: Id) -> Id;
    fn class_addMethod(class: Id, selector: Id, imp: Cf, types: Text) -> bool;
    fn class_addIvar(class: Id, name: Text, size: usize, align: u8, types: Text) -> bool;
    fn class_getInstanceVariable(class: Id, name: Text) -> Id;
    fn ivar_getOffset(ivar: Id) -> isize;
    fn objc_setAssociatedObject(object: Id, key: Cf, value: Id, policy: usize);
    fn objc_getAssociatedObject(object: Id, key: Cf) -> Id;
    fn sel_getName(sel: Id) -> Text;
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

fn class(name: &CStr) -> Id {
    let cls = unsafe { objc_getClass(name.as_ptr()) };
    assert!(!cls.is_null(), "missing class {name:?}");
    cls
}
fn sel(name: &CStr) -> Id {
    unsafe { sel_registerName(name.as_ptr()) }
}
fn offset(cls: Id, name: &CStr) -> usize {
    let ivar = unsafe { class_getInstanceVariable(cls, name.as_ptr()) };
    assert!(!ivar.is_null(), "missing ivar {name:?}");
    usize::try_from(unsafe { ivar_getOffset(ivar) }).unwrap()
}
fn ns(text: &CStr) -> Id {
    unsafe { string(text) }
}
fn text(obj: Id) -> String {
    if obj.is_null() {
        return String::new();
    }
    unsafe {
        CStr::from_ptr(send!(obj, c"UTF8String"; Text))
            .to_str()
            .unwrap()
            .to_owned()
    }
}
fn instance(cls: Id) -> Id {
    unsafe {
        let object = send!(cls, c"new"; Id);
        send!(object, c"autorelease"; Id)
    }
}
fn number(n: i32) -> Id {
    unsafe { send!(class(c"NSNumber"), c"numberWithInt:", i32 => n; Id) }
}
fn boolean(n: bool) -> Id {
    unsafe { send!(class(c"NSNumber"), c"numberWithBool:", bool => n; Id) }
}
fn real(n: f64) -> Id {
    unsafe { send!(class(c"NSNumber"), c"numberWithDouble:", f64 => n; Id) }
}
fn array(items: &[Id]) -> Id {
    unsafe {
        send!(class(c"NSArray"), c"arrayWithObjects:count:", *const Id => items.as_ptr(), usize => items.len(); Id)
    }
}
fn dict(entries: &[(&CStr, Id)]) -> Id {
    let out = unsafe { send!(class(c"NSMutableDictionary"), c"dictionary"; Id) };
    for &(key, value) in entries {
        put(out, ns(key), value);
    }
    out
}
fn put(dict: Id, key: Id, value: Id) {
    unsafe { send!(dict, c"setObject:forKeyedSubscript:", Id => value, Id => key; ()) }
}
fn count(list: Id) -> usize {
    unsafe { send!(list, c"count"; usize) }
}
fn at(list: Id, n: usize) -> Id {
    unsafe { send!(list, c"objectAtIndex:", usize => n; Id) }
}
fn objects(list: Id) -> impl Iterator<Item = Id> {
    (0..count(list)).map(move |i| at(list, i))
}
fn add(list: Id, item: Id) {
    unsafe { send!(list, c"addObject:", Id => item; ()) }
}
fn clear(list: Id) {
    unsafe { send!(list, c"removeAllObjects"; ()) }
}

// The profile is immutable throughout the test. All its fields are integers
// or raw pointers, and the preferences code consults only the synthetic id.
#[unsafe(no_mangle)]
extern "C" fn dm_game_cur() -> *const profile::Game {
    thread_local! {
        static GAME: profile::Game = const { profile::Game {
            id: c"SYNTHETIC".as_ptr(),
            ..unsafe { std::mem::zeroed() }
        } };
    }
    GAME.with(std::ptr::from_ref)
}

thread_local! {
    static PREFS: Cell<Id> = const { Cell::new(NIL) };
    static WINDOW: Owned = Owned(unsafe { objc_retain(send!(class(c"NSHashTable"), c"weakObjectsHashTable"; Id)) });
}
static FAIL_SYNC: AtomicBool = AtomicBool::new(false);
static SYNCS: AtomicUsize = AtomicUsize::new(0);
static ALERTS: AtomicUsize = AtomicUsize::new(0);
static PUBLISHED: AtomicUsize = AtomicUsize::new(0);
static RESETS: AtomicUsize = AtomicUsize::new(0);
static ATTACHED: AtomicUsize = AtomicUsize::new(0);
static KEEPALIVE: AtomicUsize = AtomicUsize::new(0);
static VIEWS: AtomicUsize = AtomicUsize::new(0);
static MENUS: AtomicUsize = AtomicUsize::new(0);
static WINDOWS: AtomicUsize = AtomicUsize::new(0);
static MESSAGES: AtomicUsize = AtomicUsize::new(0);

fn use_preferences(value: Id) {
    // Keep preferences across per-session autorelease pool drains.
    drop(Owned(PREFS.replace(unsafe { objc_retain(value) })));
}
fn check_domain(domain: Cf) {
    assert_eq!(text(domain.cast_mut()), "org.nxnative.synthetic");
}
#[unsafe(no_mangle)]
extern "C" fn CFPreferencesCopyAppValue(key: Cf, domain: Cf) -> Cf {
    check_domain(domain);
    unsafe { objc_retain(send!(PREFS.get(), c"objectForKey:", Cf => key; Id)) }
}
#[unsafe(no_mangle)]
extern "C" fn CFPreferencesSetAppValue(key: Cf, value: Cf, domain: Cf) {
    check_domain(domain);
    put(PREFS.get(), key.cast_mut(), value.cast_mut());
}
#[unsafe(no_mangle)]
extern "C" fn CFPreferencesAppSynchronize(domain: Cf) -> u8 {
    check_domain(domain);
    SYNCS.fetch_add(1, Relaxed);
    u8::from(!FAIL_SYNC.load(Relaxed))
}

#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(C)]
struct Rect(f64, f64, f64, f64);
#[repr(C)]
#[derive(Clone, Copy)]
struct Pair(f64, f64);

// Only scalar state goes in the runtime-allocated NSView ivar. Retained
// properties live in the object's associated storage, targets stay weak.
#[repr(C)]
#[derive(Clone, Copy)]
struct View {
    frame: Rect,
    action: Id,
    tag: isize,
    state: isize,
    selected: isize,
    disabled: bool,
    hidden: bool,
}
static VIEW_OFFSET: OnceLock<usize> = OnceLock::new();
fn view(obj: Id) -> *mut View {
    assert!(!obj.is_null());
    // All views inherit the same zero-initialized ivar. In particular,
    // disabled=false gives the default enabled state of every control.
    unsafe { obj.byte_add(*VIEW_OFFSET.get().unwrap()).cast() }
}
fn fields(obj: Id) -> View {
    unsafe { view(obj).read() }
}
fn property(obj: Id, key: &CStr) -> Id {
    unsafe { objc_getAssociatedObject(obj, sel(key)) }
}
fn store(obj: Id, key: &CStr, value: Id) {
    unsafe { objc_setAssociatedObject(obj, sel(key), value, 1) }
}
fn list(obj: Id, key: &CStr) -> Id {
    let existing = property(obj, key);
    if !existing.is_null() {
        return existing;
    }
    let array = unsafe { send!(class(c"NSMutableArray"), c"array"; Id) };
    store(obj, key, array);
    array
}
fn children(obj: Id) -> Id {
    property(obj, c"subviews")
}
fn items(obj: Id) -> Id {
    list(obj, c"items")
}
fn content() -> Id {
    property(window(), c"contentView")
}
fn window() -> Id {
    WINDOW.with(|table| unsafe { send!(table.0, c"anyObject"; Id) })
}
fn target(obj: Id) -> Id {
    unsafe { send!(property(obj, c"target"), c"anyObject"; Id) }
}
extern "C" fn set_target(obj: Id, _: Id, value: Id) {
    let table = unsafe { send!(class(c"NSHashTable"), c"weakObjectsHashTable"; Id) };
    if !value.is_null() {
        add(table, value);
    }
    store(obj, c"target", table);
}
extern "C" fn set_object(obj: Id, selector: Id, value: Id) {
    unsafe { objc_setAssociatedObject(obj, selector, value, 1) }
}
extern "C" fn init_frame(obj: Id, _: Id, rect: Rect) -> Id {
    let object = unsafe { send!(obj, c"init"; Id) };
    set_frame(object, NIL, rect);
    object
}
extern "C" fn set_frame(obj: Id, _: Id, rect: Rect) {
    unsafe {
        (*view(obj)).frame = rect;
    }
}
extern "C" fn frame(obj: Id, _: Id) -> Rect {
    fields(obj).frame
}
extern "C" fn set_action(obj: Id, _: Id, action: Id) {
    unsafe {
        (*view(obj)).action = action;
    }
}
extern "C" fn set_tag(obj: Id, _: Id, n: isize) {
    unsafe {
        (*view(obj)).tag = n;
    }
}
extern "C" fn tag(obj: Id, _: Id) -> isize {
    fields(obj).tag
}
extern "C" fn set_state(obj: Id, _: Id, n: isize) {
    unsafe {
        (*view(obj)).state = n;
    }
}
extern "C" fn state(obj: Id, _: Id) -> isize {
    fields(obj).state
}
extern "C" fn set_enabled(obj: Id, _: Id, enabled: bool) {
    unsafe {
        (*view(obj)).disabled = !enabled;
    }
}
extern "C" fn set_hidden(obj: Id, _: Id, hidden: bool) {
    unsafe {
        (*view(obj)).hidden = hidden;
    }
}
extern "C" fn add_subview(obj: Id, _: Id, v: Id) {
    add(list(obj, c"subviews"), v);
}
extern "C" fn scroll(_: Id, _: Id, p: Pair) {
    assert_eq!((p.0, p.1), (0., 343.));
}
extern "C" fn clip(obj: Id, _: Id) -> Id {
    obj
}
extern "C" fn content_size(obj: Id, _: Id) -> Pair {
    let f = fields(obj).frame;
    Pair(f.2, f.3)
}
extern "C" fn set_vertical(obj: Id, _: Id, on: bool) {
    store(obj, c"vertical", boolean(on));
}
extern "C" fn button(cls: Id, _: Id, title: Id, t: Id, action: Id) -> Id {
    let b = instance(cls);
    store(b, c"setTitle:", title);
    set_target(b, NIL, t);
    set_action(b, NIL, action);
    b
}
extern "C" fn label(cls: Id, _: Id, title: Id) -> Id {
    let v = instance(cls);
    store(v, c"setStringValue:", title);
    v
}
extern "C" fn add_item(obj: Id, _: Id, title: Id) {
    add(items(obj), title);
}
extern "C" fn add_items(obj: Id, _: Id, titles: Id) {
    unsafe { send!(items(obj), c"addObjectsFromArray:", Id => titles; ()) }
}
extern "C" fn clear_items(obj: Id, _: Id) {
    clear(items(obj));
    unsafe {
        (*view(obj)).selected = 0;
    }
}
extern "C" fn select_item(obj: Id, _: Id, index: isize) {
    assert!(index >= 0 && (index as usize) < count(items(obj)));
    unsafe {
        (*view(obj)).selected = index;
    }
}
extern "C" fn selected(obj: Id, _: Id) -> isize {
    fields(obj).selected
}
extern "C" fn init_panel(
    obj: Id,
    _: Id,
    rect: Rect,
    style: usize,
    backing: usize,
    defer: bool,
) -> Id {
    assert!(window().is_null());
    assert_eq!(rect, Rect(0., 0., 520., 770.));
    assert_eq!((style, backing, defer), (3, 2, false));
    let panel = unsafe { send!(obj, c"init"; Id) };
    let v = instance(class(c"NSView"));
    set_frame(v, NIL, rect);
    store(panel, c"contentView", v);
    WINDOW.with(|table| add(table.0, panel));
    panel
}
extern "C" fn panel_content(obj: Id, _: Id) -> Id {
    property(obj, c"contentView")
}
extern "C" fn set_released(obj: Id, _: Id, value: bool) {
    store(obj, c"released", boolean(value));
}
extern "C" fn center(obj: Id, _: Id) {
    assert_eq!(text(property(obj, c"setTitle:")), "Controller Mapping");
}
extern "C" fn show(obj: Id, _: Id, sender: Id) {
    assert!(sender.is_null());
    assert!(!unsafe { send!(property(obj, c"released"), c"boolValue"; bool) });
}
extern "C" fn init_menu(obj: Id, _: Id, title: Id) -> Id {
    assert_eq!(text(title), "Controllers");
    unsafe { send!(obj, c"init"; Id) }
}
extern "C" fn menu_item(menu: Id, _: Id, title: Id, action: Id, key: Id) -> Id {
    assert_eq!(text(title), "Button Mapping…");
    assert!(text(key).is_empty());
    let item = instance(class(c"NSMenuItem"));
    set_action(item, NIL, action);
    store(menu, c"item", item);
    item
}
extern "C" fn alert(obj: Id, _: Id) -> isize {
    println!(
        "alert {} {}",
        text(property(obj, c"setMessageText:")),
        text(property(obj, c"setInformativeText:"))
    );
    ALERTS.fetch_add(1, Relaxed);
    1
}
#[unsafe(no_mangle)]
extern "C" fn dm_mac_l10n_apply_view(v: Id) {
    assert_eq!(v, content());
    VIEWS.fetch_add(1, Relaxed);
}
#[unsafe(no_mangle)]
extern "C" fn dm_mac_l10n_apply(menu: Id) {
    assert!(!target(property(menu, c"item")).is_null());
    MENUS.fetch_add(1, Relaxed);
}
#[unsafe(no_mangle)]
extern "C" fn dm_mac_l10n_apply_window(panel: Id) {
    assert_eq!(panel, window());
    WINDOWS.fetch_add(1, Relaxed);
}
#[unsafe(no_mangle)]
extern "C" fn dm_mac_l10n_apply_alert(a: Id) {
    assert!(!text(property(a, c"setMessageText:")).is_empty());
    MESSAGES.fetch_add(1, Relaxed);
}

fn register_classes() {
    fn subclass(parent: &CStr, name: &CStr) -> Id {
        let cls = unsafe { objc_allocateClassPair(class(parent), name.as_ptr(), 0) };
        assert!(!cls.is_null(), "mock class unavailable {name:?}");
        cls
    }
    macro_rules! methods {
        ($cls:expr, $($sel:literal => $imp:ident, $types:literal);+ $(;)?) => {{
            let cls = $cls;
            $(assert!(
                unsafe { class_addMethod(cls, sel($sel), $imp as Cf, $types.as_ptr()) },
                "duplicate selector {:?}", $sel
            );)+
        }};
    }
    let v = subclass(c"NSObject", c"NSView");
    let encoding = CString::new(format!("[{}C]", size_of::<View>())).unwrap();
    unsafe {
        assert!(class_addIvar(
            v,
            c"fixture".as_ptr(),
            size_of::<View>(),
            align_of::<View>().trailing_zeros() as u8,
            encoding.as_ptr()
        ));
    }
    methods!(v,
        c"initWithFrame:" => init_frame, c"@@:{CGRect={CGPoint=dd}{CGSize=dd}}";
        c"frame" => frame, c"{CGRect={CGPoint=dd}{CGSize=dd}}@:";
        c"setFrame:" => set_frame, c"v@:{CGRect={CGPoint=dd}{CGSize=dd}}";
        c"setStringValue:" => set_object, c"v@:@";
        c"setTitle:" => set_object, c"v@:@";
        c"setTarget:" => set_target, c"v@:@";
        c"setAction:" => set_action, c"v@::";
        c"setTag:" => set_tag, c"v@:q";
        c"tag" => tag, c"q@:";
        c"setState:" => set_state, c"v@:q";
        c"state" => state, c"q@:";
        c"setEnabled:" => set_enabled, c"v@:B";
        c"setHidden:" => set_hidden, c"v@:B";
        c"addSubview:" => add_subview, c"v@:@";
        c"scrollToPoint:" => scroll, c"v@:{CGPoint=dd}");
    unsafe { objc_registerClassPair(v) };
    VIEW_OFFSET.set(offset(v, c"fixture")).unwrap();
    let scroll = subclass(c"NSView", c"NSScrollView");
    methods!(scroll,
        c"contentView" => clip, c"@@:";
        c"contentSize" => content_size, c"{CGSize=dd}@:";
        c"setDocumentView:" => add_subview, c"v@:@";
        c"setHasVerticalScroller:" => set_vertical, c"v@:B");
    unsafe { objc_registerClassPair(scroll) };
    let button_class = subclass(c"NSView", c"NSButton");
    methods!(unsafe { object_getClass(button_class) },
        c"buttonWithTitle:target:action:" => button, c"@@:@@:";
        c"checkboxWithTitle:target:action:" => button, c"@@:@@:");
    unsafe { objc_registerClassPair(button_class) };
    let field = subclass(c"NSView", c"NSTextField");
    methods!(unsafe { object_getClass(field) },
        c"labelWithString:" => label, c"@@:@";
        c"wrappingLabelWithString:" => label, c"@@:@");
    unsafe { objc_registerClassPair(field) };
    let popup = subclass(c"NSButton", c"NSPopUpButton");
    methods!(popup,
        c"addItemWithTitle:" => add_item, c"v@:@";
        c"addItemsWithTitles:" => add_items, c"v@:@";
        c"removeAllItems" => clear_items, c"v@:";
        c"selectItemAtIndex:" => select_item, c"v@:q";
        c"indexOfSelectedItem" => selected, c"q@:");
    unsafe { objc_registerClassPair(popup) };
    let panel = subclass(c"NSObject", c"NSPanel");
    methods!(panel,
        c"initWithContentRect:styleMask:backing:defer:" => init_panel, c"@@:{CGRect={CGPoint=dd}{CGSize=dd}}QQB";
        c"setTitle:" => set_object, c"v@:@";
        c"setReleasedWhenClosed:" => set_released, c"v@:B";
        c"contentView" => panel_content, c"@@:";
        c"center" => center, c"v@:";
        c"makeKeyAndOrderFront:" => show, c"v@:@");
    unsafe { objc_registerClassPair(panel) };
    unsafe { objc_registerClassPair(subclass(c"NSView", c"NSMenuItem")) };
    let menu = subclass(c"NSObject", c"NSMenu");
    methods!(menu,
        c"initWithTitle:" => init_menu, c"@@:@";
        c"addItemWithTitle:action:keyEquivalent:" => menu_item, c"@@:@:@");
    unsafe { objc_registerClassPair(menu) };
    let alert_class = subclass(c"NSObject", c"NSAlert");
    methods!(alert_class,
        c"setMessageText:" => set_object, c"v@:@";
        c"setInformativeText:" => set_object, c"v@:@";
        c"runModal" => alert, c"q@:");
    unsafe { objc_registerClassPair(alert_class) };
}

#[unsafe(no_mangle)]
extern "C" fn controller_reset_motion(device: Id) {
    assert!(!device.is_null());
    RESETS.fetch_add(1, Relaxed);
}
#[unsafe(no_mangle)]
extern "C" fn controller_attach_motion(device: Id) {
    assert!(!device.is_null());
    ATTACHED.fetch_add(1, Relaxed);
}
#[unsafe(no_mangle)]
extern "C" fn steam_keepalive(device: Id) {
    assert!(!device.is_null());
    KEEPALIVE.fetch_add(1, Relaxed);
}
#[unsafe(no_mangle)]
extern "C" fn controller_publish(device: Id) {
    assert!(!device.is_null());
    PUBLISHED.fetch_add(1, Relaxed);
}
fn print_pad(slot: i32, buttons: [i32; PHYSICAL], pads: [i32; 2], gyro: bool) {
    print!("pad {slot} {} {} {}", pads[0], pads[1], u8::from(gyro));
    for button in buttons {
        print!(" {button}");
    }
    println!();
}

// The pin owns its DMController class and registry. Read the mapped fields by
// name, letting the Objective-C runtime supply their actual offsets.
#[cfg(reference)]
mod registry {
    use super::*;
    unsafe extern "C" {
        static mut g_devices: Id;
        static mut g_merge: i32;
        static mut g_button_map: [i8; SHARED];
        fn front_controllers_start();
        fn controller_load_map(device: Id);
        fn controller_panel_refresh();
        fn front_controllers_menu() -> Id;
    }
    pub(super) fn start() {
        unsafe { front_controllers_start() }
    }
    pub(super) fn refresh() {
        unsafe { controller_panel_refresh() }
    }
    pub(super) fn menu() -> Id {
        unsafe { front_controllers_menu() }
    }
    pub(super) fn buttons() -> *const [i8; SHARED] {
        &raw const g_button_map
    }
    pub(super) fn merge(value: bool) {
        unsafe {
            g_merge = i32::from(value);
        }
    }
    pub(super) fn reset() {
        clear(unsafe { g_devices });
    }
    fn field<T>(device: Id, name: &CStr) -> *mut T {
        let byte = offset(class(c"DMController"), name);
        unsafe { device.byte_add(byte).cast() }
    }
    pub(super) fn set_slot(device: Id, n: i32) {
        unsafe {
            field::<i32>(device, c"slot").write(n);
        }
    }
    pub(super) fn device(name: &'static CStr, model: &'static CStr, slot: i32) -> Id {
        let device = instance(class(c"DMController"));
        set_slot(device, slot);
        unsafe {
            send!(device, c"setName:", Id => ns(name); ());
            send!(device, c"setModel:", Id => ns(model); ());
            controller_load_map(device);
            add(g_devices, device);
        }
        device
    }
    pub(super) fn remove(device: Id) {
        unsafe { send!(g_devices, c"removeObject:", Id => device; ()) }
    }
    pub(super) fn show() {
        for d in objects(unsafe { g_devices }) {
            unsafe {
                print_pad(
                    field::<i32>(d, c"slot").read(),
                    field::<[i32; PHYSICAL]>(d, c"map").read(),
                    field::<[i32; 2]>(d, c"pad_mode").read(),
                    field::<bool>(d, c"gyro_enabled").read(),
                );
            }
        }
    }
}

// A retained NSObject supplies stable identity even when Vec reallocates.
// Device names and models are literals that outlive every panel callback.
#[cfg(not(reference))]
mod registry {
    use super::*;
    use std::cell::RefCell;
    struct Device {
        handle: Owned,
        slot: i32,
        name: &'static CStr,
        model: &'static CStr,
        map: [i32; PHYSICAL],
        pads: [i32; 2],
        gyro: i32,
    }
    impl Device {
        fn load(&mut self) {
            unsafe {
                panel::controller_map_for(
                    self.model.as_ptr(),
                    self.map.as_mut_ptr(),
                    self.pads.as_mut_ptr(),
                    &mut self.gyro,
                );
            }
        }
        fn restart_motion(&self) {
            controller_panel_recenter(self.handle.0);
            steam_keepalive(self.handle.0);
        }
    }
    thread_local! {
        static DEVICES: RefCell<Vec<Device>> = const {RefCell::new(Vec::new())};
        static MERGE: Cell<bool> = const {Cell::new(false)};
    }
    pub(super) fn start() {
        unsafe { panel::controller_panel_start() }
    }
    pub(super) fn refresh() {
        unsafe { panel::controller_panel_refresh() }
    }
    pub(super) fn menu() -> Id {
        unsafe { panel::front_controllers_menu() }
    }
    pub(super) fn buttons() -> *const [i8; SHARED] {
        unsafe { panel::controller_button_map().cast() }
    }
    pub(super) fn merge(value: bool) {
        MERGE.set(value);
    }
    pub(super) fn reset() {
        DEVICES.with_borrow_mut(Vec::clear);
    }
    pub(super) fn set_slot(device: Id, n: i32) {
        DEVICES.with_borrow_mut(|v| v.iter_mut().find(|d| d.handle.0 == device).unwrap().slot = n);
    }
    pub(super) fn device(name: &'static CStr, model: &'static CStr, slot: i32) -> Id {
        let handle = unsafe { send!(class(c"NSObject"), c"new"; Id) };
        let mut device = Device {
            handle: Owned(handle),
            slot,
            name,
            model,
            map: [0; PHYSICAL],
            pads: [0; 2],
            gyro: 0,
        };
        device.load();
        DEVICES.with_borrow_mut(|v| v.push(device));
        handle
    }
    pub(super) fn remove(device: Id) {
        DEVICES.with_borrow_mut(|v| v.retain(|d| d.handle.0 != device));
    }
    pub(super) fn show() {
        DEVICES.with_borrow(|v| {
            for d in v {
                print_pad(d.slot, d.map, d.pads, d.gyro != 0);
            }
        });
    }
    #[unsafe(no_mangle)]
    extern "C" fn controller_panel_reload() {
        DEVICES.with_borrow_mut(|v| {
            for d in v {
                let old = d.gyro;
                d.load();
                if d.gyro != old {
                    d.restart_motion();
                }
            }
        });
    }
    #[unsafe(no_mangle)]
    extern "C" fn controller_panel_count() -> usize {
        DEVICES.with_borrow(Vec::len)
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
        DEVICES.with_borrow(|v| {
            let Some(d) = v.get(index) else {
                return NIL;
            };
            unsafe {
                *name = d.name.as_ptr();
                *model = d.model.as_ptr();
                *player = if MERGE.get() && d.slot >= 0 {
                    0
                } else {
                    d.slot
                };
                map.cast::<[i32; PHYSICAL]>().write(d.map);
                pads.cast::<[i32; 2]>().write(d.pads);
                *gyro = d.gyro;
            }
            d.handle.0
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
        DEVICES.with_borrow_mut(|v| {
            for d in v {
                if model.is_null() {
                    d.map[..16].copy_from_slice(unsafe { std::slice::from_raw_parts(map, 16) });
                    continue;
                }
                if unsafe { CStr::from_ptr(model) } != d.model {
                    continue;
                }
                let prev = d.gyro;
                unsafe {
                    d.map[16..]
                        .copy_from_slice(std::slice::from_raw_parts(map.add(16), PHYSICAL - 16));
                    d.pads = pads.cast::<[i32; 2]>().read();
                }
                d.gyro = gyro;
                if reset == 1 || (reset == 2 && prev != gyro) {
                    d.restart_motion();
                }
            }
        });
    }
    #[unsafe(no_mangle)]
    extern "C" fn controller_panel_recenter(handle: Id) {
        controller_reset_motion(handle);
        controller_attach_motion(handle);
    }
    #[unsafe(no_mangle)]
    extern "C" fn controller_panel_publish() {
        DEVICES.with_borrow(|v| {
            for d in v {
                controller_publish(d.handle.0);
            }
        });
    }
    // The pin lists joined players only. Check every additional waiting row
    // independently, then compare all player titles and indexes with the pin.
    pub(super) fn check_waiting(titles: Id) -> Id {
        DEVICES.with_borrow(|v| {
            assert_eq!(count(titles), v.len());
            let assigned = v.iter().filter(|d| d.slot >= 0).count();
            for (i, d) in v.iter().filter(|d| d.slot < 0).enumerate() {
                assert_eq!(
                    text(at(titles, assigned + i)),
                    format!("Waiting · {}", d.name.to_string_lossy())
                );
            }
            array(&objects(titles).take(assigned).collect::<Vec<_>>())
        })
    }
}

fn control(action: &CStr, tag: isize) -> Id {
    fn find(v: Id, selector: Id, tag: isize) -> Option<Id> {
        let view = fields(v);
        if view.action == selector && view.tag == tag {
            return Some(v);
        }
        objects(children(v)).find_map(|child| find(child, selector, tag))
    }
    find(content(), sel(action), tag).unwrap_or_else(|| panic!("missing {action:?} ({tag})"))
}
fn fire(sender: Id) {
    let action = fields(sender).action;
    let target = target(sender);
    assert!(!action.is_null() && !target.is_null());
    unsafe {
        let invoke: unsafe extern "C" fn(Id, Id, Id) =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        invoke(target, action, sender);
    }
}
fn choose(action: &CStr, tag: isize, n: isize) {
    let b = control(action, tag);
    if !fields(b).disabled {
        select_item(b, NIL, n);
        fire(b);
    }
}
fn describe(v: Id, verbose: bool) {
    let f = fields(v);
    if verbose {
        let Rect(x, y, w, h) = f.frame;
        println!(
            "frame {x:.0} {y:.0} {w:.0} {h:.0} {} {}",
            text(property(v, c"setTitle:")),
            text(property(v, c"setStringValue:"))
        );
    }
    if !f.action.is_null() {
        if verbose {
            let action = unsafe { CStr::from_ptr(sel_getName(f.action)) };
            print!("action {} {} ", action.to_str().unwrap(), f.tag);
        }
        print!("{}{}{}", u8::from(!f.disabled), u8::from(f.hidden), f.state);
        if unsafe { send!(v, c"isKindOfClass:", Id => class(c"NSPopUpButton"); bool) } {
            print!(".{}", f.selected);
            if verbose || f.action == sel(c"selectDevice:") {
                let entries = items(v);
                #[cfg(not(reference))]
                let entries = if f.action == sel(c"selectDevice:") && !verbose {
                    registry::check_waiting(entries)
                } else {
                    entries
                };
                let titles =
                    unsafe { send!(entries, c"componentsJoinedByString:", Id => ns(c"|"); Id) };
                print!("({})", text(titles));
            }
        }
        print!(" ");
    }
    for child in objects(children(v)) {
        describe(child, verbose);
    }
}
fn snapshot(step: i32, verbose: bool) {
    println!(
        "step {step} sync {} publish {} reset {} keepalive {} alerts {} l10n {} {} {}",
        SYNCS.load(Relaxed),
        PUBLISHED.load(Relaxed),
        RESETS.load(Relaxed),
        KEEPALIVE.load(Relaxed),
        ALERTS.load(Relaxed),
        VIEWS.load(Relaxed),
        MENUS.load(Relaxed),
        WINDOWS.load(Relaxed)
    );
    assert_eq!(RESETS.load(Relaxed), ATTACHED.load(Relaxed));
    assert_eq!(ALERTS.load(Relaxed), MESSAGES.load(Relaxed));
    assert_eq!(WINDOWS.load(Relaxed), 1);
    describe(content(), verbose);
    println!(
        " {}",
        text(property(at(children(content()), 1), c"setStringValue:"))
    );
    for n in unsafe { &*registry::buttons() } {
        print!("{n} ");
    }
    println!();
    registry::show();
    unsafe {
        let data = send!(class(c"NSJSONSerialization"), c"dataWithJSONObject:options:error:", Id => PREFS.get(), usize => 2, *mut Id => null_mut(); Id);
        assert!(!data.is_null());
        let bytes = std::slice::from_raw_parts(
            send!(data, c"bytes"; *const u8),
            send!(data, c"length"; usize),
        );
        std::io::stdout().write_all(bytes).unwrap();
    }
    println!();
}

fn set_env(name: &str, value: Option<&str>) {
    // These tests run as a dedicated single-threaded process with env -i.
    unsafe {
        match value {
            Some(value) => std::env::set_var(name, value),
            None => std::env::remove_var(name),
        }
    }
}
fn fixture(n: usize) {
    let launch = [
        None,
        Some("DM_PAD_MAP"),
        Some(" DM_PAD_MAP_EXTRA  DM_OTHER "),
        Some("DM_KEYMAP"),
        Some(""),
        Some("DM_KEYMAP  DM_PAD_MAP "),
    ];
    set_env("DM_ENV_LAUNCH_KEYS", launch[n % 6]);
    set_env(
        "DM_ENV_FILE_KEYS",
        Some(if n.is_multiple_of(7) {
            "DM_OTHER DM_PAD_MAP"
        } else {
            "DM_PAD_MAP_OTHER"
        }),
    );
    set_env(
        "DM_PAD_MAP",
        (!n.is_multiple_of(4)).then_some("A=Y,Y=none,LS=Shake,GL=A,broken,GR=Y"),
    );
    set_env("DM_SAVED_CHOICES", (n % 5 <= 1).then_some("0"));

    let maps = [
        ns(c"A=B,B=A,X=Shake,Y=none,GL=R,GR=Plus"),
        ns(c"A=A,unknown"),
        number(42),
        ns(c""),
        ns(c"Paddle1=L,BackL=R,GL=Y,Touchpad=Minus"),
        ns(c"GL=Shake,GR=none"),
        ns(c"LS=X,Down=R"),
        ns(&CString::new("A=A,".repeat(256)).unwrap()),
    ];
    let values = [
        number(-1),
        number(-2),
        number(0),
        number(2),
        number(15),
        number(16),
        number(63),
        number(64),
        ns(c"7"),
        real(1.5),
        boolean(false),
        boolean(true),
        number(4),
    ];
    let value = |i: usize| values[(n + i) % values.len()];
    let buttons = dict(&[(c"0", number(63))]);
    for i in 16..PHYSICAL {
        let key = unsafe { send!(number(i as i32), c"stringValue"; Id) };
        put(buttons, key, value(i));
    }
    let options = dict(&[
        (c"pads", array(&[value(0), value(3)])),
        (c"buttons", buttons),
        (c"gyro", value(5)),
    ]);
    let x = if n.is_multiple_of(3) {
        number(55)
    } else {
        dict(&[
            (c"buttons", array(&[])),
            (c"gyro", boolean(false)),
            (c"pads", array(&[number(1)])),
        ])
    };
    let y = dict(&[
        (c"pads", array(&[number(2), number(4)])),
        (c"buttons", dict(&[(c"19", number(63))])),
        (c"gyro", boolean(true)),
    ]);
    use_preferences(dict(&[
        (c"launcher.DM_PAD_MAP", maps[(n / 3) % maps.len()]),
        (c"controller.Valve Triton", options),
        (c"controller.Model X", x),
        (c"controller.Model Y", y),
    ]));
    registry::merge(n & 1 != 0);
    FAIL_SYNC.store(n % 11 == 3, Relaxed);
}

fn legacy_models() -> Id {
    let targets = [
        number(3),
        number(-1),
        number(63),
        number(4),
        number(-2),
        number(16),
        real(1.25),
        ns(c"0"),
    ];
    let legacy = array(&std::array::from_fn::<_, PHYSICAL, _>(|i| {
        targets[i % targets.len()]
    }));
    let triton = dict(&[
        (c"buttons", legacy),
        (c"pads", array(&[number(3), number(9)])),
        (c"gyro", boolean(false)),
    ]);
    dict(&[
        (c"Valve Triton", triton),
        (c"Model X", legacy),
        (c"Model Y", dict(&[(c"buttons", array(&[number(0)]))])),
    ])
}

#[cfg(not(reference))]
fn waiting_sessions() {
    use registry::{device, refresh, remove, reset, set_slot};
    let popup = control(c"selectDevice:", 0);
    let note = at(children(content()), 1);
    let title = |i| text(at(items(popup), i));
    let effects = || {
        (
            SYNCS.load(Relaxed),
            PUBLISHED.load(Relaxed),
            RESETS.load(Relaxed),
        )
    };
    for i in 0..256 {
        let _pool = Pool::new();
        reset();
        refresh();
        let merged = i & 128 != 0;
        registry::merge(merged);
        assert_eq!(count(items(popup)), 1);
        assert!(title(0).starts_with("Connect a controller"));
        let name = [c"Steam Controller", c"Éast", c"Xbox", c"Joy-Con"][i % 4];
        let model = [c"Valve Triton", c"Model X", c"Model Y", c"USB / Xbox"][i / 4 % 4];
        let first = device(name, model, -1);
        let second = device(name, model, -1);
        refresh();
        assert_eq!(count(items(popup)), 2);
        assert_eq!(title(0), format!("Waiting · {}", name.to_string_lossy()));
        assert_eq!(title(1), format!("{} (2)", title(0)));
        assert!(text(property(note, c"setStringValue:")).starts_with("Press a button"));
        let before = effects();
        let button = control(c"mapButton:", 16 + (i % 8) as isize);
        for action in [
            button,
            control(c"mapButton:", (i % 16) as isize),
            control(c"mapPad:", (i % 2) as isize),
            control(c"preset:", (i % 2) as isize),
            control(c"importPrevious:", 0),
            control(c"mapGyro:", 0),
            control(c"recenterGyro:", 0),
        ] {
            assert!(fields(action).disabled);
            fire(action);
        }
        assert_eq!(before, effects());

        let slot = (i / 16 % 8) as i32;
        set_slot(second, slot);
        refresh();
        let player = if merged { 1 } else { slot + 1 };
        assert_eq!(
            title(0),
            format!("Player {player}: {}", name.to_string_lossy())
        );
        assert_eq!(fields(popup).selected, 0);
        assert!(!fields(button).disabled);
        choose(c"selectDevice:", 0, 1);
        assert!(fields(button).disabled);
        refresh();
        assert_eq!(fields(popup).selected, 1);
        set_slot(first, (slot + 1) % 8);
        refresh();
        assert_eq!(fields(popup).selected, 0);
        assert!(!fields(button).disabled);
        assert_ne!(title(0), title(1));
        set_slot(first, -1);
        refresh();
        assert_eq!(fields(popup).selected, 0);
        assert!(!fields(button).disabled);
        remove(second);
        refresh();
        assert!(fields(button).disabled);
        assert!(title(0).starts_with("Waiting · "));
        remove(first);
        refresh();
        assert!(title(0).starts_with("Connect a controller"));
    }
}

fn main() {
    use registry::{device, refresh};
    let _pool = Pool::new();
    assert_eq!(
        std::env::var_os("DM_ROOT").unwrap(),
        std::env::var_os("TMPDIR").unwrap()
    );
    register_classes();
    let models = legacy_models();
    let file = ns(c"controllers.plist");
    assert!(unsafe { send!(models, c"writeToFile:atomically:", Id => file, bool => true; bool) });
    use_preferences(dict(&[]));
    registry::start();
    let shared = registry::buttons();
    let mut menu = Owned(unsafe { objc_retain(registry::menu()) });
    refresh();
    assert!(window().is_null());
    for round in 0..256usize {
        let _session = Pool::new();
        println!("round {round}");
        registry::reset();
        refresh();
        fixture(round);
        if round.is_multiple_of(16) {
            menu = Owned(unsafe { objc_retain(registry::menu()) });
        }
        fire(property(menu.0, c"item"));
        if round == 0 {
            snapshot(0, true);
        }
        let slot = |i: usize| ((round + i) % 8) as i32;
        let first = device(c"Éast", c"Valve Triton", slot(0));
        let other = device(c"West", c"Model X", slot(1));
        device(c"Twin", c"Valve Triton", slot(2));
        device(c"Wait", c"Model X", -1);
        device(c"Gyro", c"Model Y", slot(4));
        refresh();
        snapshot(1, false);

        let n = round as isize;
        choose(c"mapButton:", n % 16, (n * 7) % 18);
        choose(c"mapButton:", 16 + n % 8, (n * 13) % 18);
        choose(c"mapPad:", n % 2, n % 5);
        let gyro = control(c"mapGyro:", 0);
        assert!(!fields(gyro).disabled);
        set_state(gyro, NIL, (n / 2) % 2);
        fire(gyro);
        let recenter = control(c"recenterGyro:", 0);
        if !fields(recenter).disabled {
            fire(recenter);
        }
        snapshot(2, false);

        choose(c"selectDevice:", 0, n % 4);
        let import = control(c"importPrevious:", 0);
        if !fields(import).disabled && !fields(import).hidden {
            fire(import);
        }
        let preset = control(c"preset:", (n / 4) % 2);
        if !fields(preset).disabled {
            fire(preset);
        }
        choose(c"mapButton:", 16 + (n + 3) % 8, n % 18);
        registry::set_slot(first, -1);
        registry::remove(other);
        refresh();
        snapshot(3, false);

        match n % 3 {
            0 => set_env("DM_SAVED_CHOICES", Some("0")),
            1 => set_env("DM_SAVED_CHOICES", None),
            _ => (),
        }
        fire(property(menu.0, c"item"));
        device(c"Added", c"Valve Triton", 6);
        device(c"Unseen", c"No legacy", 7);
        refresh();
        choose(c"selectDevice:", 0, 3);
        assert!(fields(control(c"importPrevious:", 0)).hidden);
        snapshot(4, false);
        assert_eq!(shared, registry::buttons());
    }
    let original =
        unsafe { send!(class(c"NSDictionary"), c"dictionaryWithContentsOfFile:", Id => file; Id) };
    assert!(unsafe { send!(models, c"isEqual:", Id => original; bool) });
    assert!(ALERTS.load(Relaxed) > 0 && PUBLISHED.load(Relaxed) > 0);
    assert!(KEEPALIVE.load(Relaxed) > 0 && VIEWS.load(Relaxed) > 200);
    #[cfg(not(reference))]
    waiting_sessions();
    use_preferences(NIL);
}
