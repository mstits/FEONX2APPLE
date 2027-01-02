// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Controller mapping and preferences from controllers_mac.m and
//! input_preferences_mac.h. AppKit and registry callbacks run on the main
//! thread. The Switch 2 front keeps a pointer to the shared map across edits.

use crate::{
    mapping::{feo_parse_pad, input_map_valid, pad_map_default},
    metal_library::{Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string},
    profile::Game,
};
use std::{
    cell::{Cell, OnceCell},
    collections::HashSet,
    ffi::{CStr, CString, c_char, c_void},
    io::Write,
    ptr::{null, null_mut},
};

type Text = *const c_char;
type Cf = *const c_void;
type SharedMap = [i8; 27];
const NIL: Id = null_mut();
const SHARED: usize = 16;
const PHYSICAL: usize = 24;
const MAP_KEY: &CStr = c"launcher.DM_PAD_MAP";
const TRITON: &CStr = c"Valve Triton";
const NAMES: [&str; SHARED] = [
    "A", "B", "X", "Y", "LS", "RS", "L", "R", "ZL", "ZR", "Plus", "Minus", "Left", "Up", "Right",
    "Down",
];

unsafe extern "C" {
    fn dm_game_cur() -> *const Game;
    fn controller_panel_reload();
    fn controller_panel_count() -> usize;
    fn controller_panel_pad(
        index: usize,
        name: *mut Text,
        model: *mut Text,
        player: *mut i32,
        map: *mut i32,
        pads: *mut i32,
        gyro: *mut i32,
    ) -> Id;
    fn controller_panel_update(
        model: Text,
        map: *const i32,
        pads: *const i32,
        gyro: i32,
        reset: i32,
    );
    fn controller_panel_publish();
    fn controller_panel_recenter(handle: Id);

    fn objc_retain(obj: Id) -> Id;
    fn objc_allocateClassPair(base: Id, name: Text, extra: usize) -> Id;
    fn class_addMethod(class: Id, selector: Id, imp: *const c_void, types: Text) -> bool;
    fn objc_registerClassPair(class: Id);
    fn NSSearchPathForDirectoriesInDomains(directory: usize, mask: usize, expand: bool) -> Id;
    fn CFPreferencesCopyAppValue(key: Cf, domain: Cf) -> Cf;
    fn CFPreferencesSetAppValue(key: Cf, value: Cf, domain: Cf);
    fn CFPreferencesAppSynchronize(domain: Cf) -> u8;

    fn dm_mac_l10n_apply(menu: Id);
    fn dm_mac_l10n_apply_window(window: Id);
    fn dm_mac_l10n_apply_view(view: Id);
    fn dm_mac_l10n_apply_alert(alert: Id);
}

fn class(name: &CStr) -> Id {
    unsafe { objc_getClass(name.as_ptr()) }
}
fn ns(text: &CStr) -> Id {
    unsafe { string(text) }
}
fn text(value: &str) -> Id {
    unsafe {
        let obj = send!(class(c"NSString"), c"alloc"; Id);
        let s = send!(obj, c"initWithBytes:length:encoding:", *const u8 => value.as_ptr(), usize => value.len(), usize => 4; Id);
        send!(s, c"autorelease"; Id)
    }
}
fn kind(obj: Id, name: &CStr) -> bool {
    unsafe { send!(obj, c"isKindOfClass:", Id => class(name); bool) }
}
fn get(dict: Id, key: Id) -> Id {
    unsafe { send!(dict, c"objectForKey:", Id => key; Id) }
}
fn put(dict: Id, key: Id, value: Id) {
    unsafe { send!(dict, c"setObject:forKey:", Id => value, Id => key; ()) }
}
fn dictionary() -> Id {
    unsafe { send!(class(c"NSMutableDictionary"), c"dictionary"; Id) }
}
fn array_len(obj: Id, n: usize) -> bool {
    kind(obj, c"NSArray") && unsafe { send!(obj, c"count"; usize) == n }
}
fn at(array: Id, index: usize) -> Id {
    unsafe { send!(array, c"objectAtIndex:", usize => index; Id) }
}
fn number(n: i32) -> Id {
    unsafe { send!(class(c"NSNumber"), c"numberWithInt:", i32 => n; Id) }
}
fn integer(obj: Id) -> Option<i32> {
    if !kind(obj, c"NSNumber") {
        return None;
    }
    unsafe {
        let n = send!(obj, c"intValue"; i32);
        (send!(obj, c"doubleValue"; f64) == f64::from(n)).then_some(n)
    }
}
fn target(obj: Id) -> Option<i32> {
    integer(obj).filter(|v| matches!(*v, -1..=15 | 63))
}

struct Preferences {
    domain: Owned,
    legacy: Owned,
    session: Owned,
    saved: Cell<Option<bool>>,
    fixed: Cell<bool>,
}

thread_local! {
    static BUTTONS: Cell<SharedMap> = const { Cell::new([-1; 27]) };
    static PREFS: Preferences = Preferences::new();
    static OWNER: Owned = action_target();
    static PANEL: OnceCell<Panel> = const { OnceCell::new() };
}

fn enabled() -> bool {
    std::env::var_os("DM_SAVED_CHOICES").is_none_or(|v| v != "0")
}

fn fixed() -> bool {
    let Some(launch) = std::env::var_os("DM_ENV_LAUNCH_KEYS") else {
        return true;
    };
    [Some(launch), std::env::var_os("DM_ENV_FILE_KEYS")]
        .into_iter()
        .flatten()
        .any(|v| {
            v.as_encoded_bytes()
                .split(|&b| b == b' ')
                .any(|key| key == b"DM_PAD_MAP")
        })
}

unsafe extern "C" fn invalid_token(p: Text, len: usize) {
    let bytes = unsafe { std::slice::from_raw_parts(p.cast::<u8>(), len) };
    let _ = writeln!(
        std::io::stderr(),
        "[dm] [RED] input map: '{}' is not <name>=<value>, left out",
        String::from_utf8_lossy(bytes)
    );
}

impl Preferences {
    fn new() -> Self {
        unsafe {
            let bundle = send!(class(c"NSBundle"), c"mainBundle"; Id);
            let mut domain = send!(bundle, c"bundleIdentifier"; Id);
            if domain.is_null() {
                let game = ns(CStr::from_ptr((*dm_game_cur()).id));
                let id = send!(ns(c"org.nxnative."), c"stringByAppendingString:", Id => game; Id);
                domain = send!(id, c"lowercaseString"; Id);
            }
            let root = match std::env::var("DM_ROOT") {
                Ok(path) => text(&path),
                Err(std::env::VarError::NotUnicode(_)) => NIL,
                Err(std::env::VarError::NotPresent) => {
                    // NSApplicationSupportDirectory in NSUserDomainMask.
                    let paths = NSSearchPathForDirectoriesInDomains(14, 1, true);
                    let base = send!(paths, c"firstObject"; Id);
                    send!(base, c"stringByAppendingPathComponent:", Id => ns(c"org.nxnative.controllers"); Id)
                }
            };
            let path =
                send!(root, c"stringByAppendingPathComponent:", Id => ns(c"controllers.plist"); Id);
            let legacy =
                send!(class(c"NSDictionary"), c"dictionaryWithContentsOfFile:", Id => path; Id);
            Self {
                domain: Owned(objc_retain(domain)),
                legacy: Owned(objc_retain(legacy)),
                session: Owned(objc_retain(dictionary())),
                saved: Cell::new(None),
                fixed: Cell::new(false),
            }
        }
    }
    fn read(&self, key: Id) -> Owned {
        if self.domain.0.is_null() || !enabled() {
            return Owned(NIL);
        }
        Owned(unsafe { CFPreferencesCopyAppValue(key, self.domain.0).cast_mut() })
    }
    fn write(&self, key: Id, value: Id) -> bool {
        if !enabled() {
            return true;
        }
        if self.domain.0.is_null() {
            return false;
        }
        unsafe {
            CFPreferencesSetAppValue(key, value, self.domain.0);
            CFPreferencesAppSynchronize(self.domain.0) != 0
        }
    }
    fn reload(&self) {
        let save = enabled();
        match self.saved.replace(Some(save)) {
            Some(false) if !save => return, // Keep unsaved session edits.
            Some(prev) if prev != save => unsafe { send!(self.session.0, c"removeAllObjects"; ()) },
            _ => {}
        }
        unsafe {
            if !self.domain.0.is_null() {
                CFPreferencesAppSynchronize(self.domain.0);
            }
            let mut shared = [-1; 27];
            pad_map_default(&mut shared);
            let spec = std::env::var_os("DM_PAD_MAP").filter(|_| fixed());
            self.fixed.set(spec.is_some());
            if let Some(spec) = spec {
                if let Ok(value) = spec.into_string() {
                    let _ = feo_parse_pad(
                        &mut shared,
                        send!(text(&value), c"UTF8String"; Text),
                        Some(invalid_token),
                    );
                }
            } else {
                let value = self.read(ns(MAP_KEY));
                if !value.0.is_null() {
                    let raw = if kind(value.0, c"NSString")
                        && send!(value.0, c"lengthOfBytesUsingEncoding:", usize => 4; usize) <= 1023
                    {
                        send!(value.0, c"UTF8String"; Text)
                    } else {
                        null()
                    };
                    if input_map_valid(raw, 1) == 0 {
                        let _ = writeln!(
                            std::io::stderr(),
                            "[RED] saved DM_PAD_MAP ignored: invalid input map"
                        );
                    } else {
                        feo_parse_pad(&mut shared, raw, Some(invalid_token));
                    }
                }
            }
            BUTTONS.set(shared);
            controller_panel_reload();
        }
    }
    fn save_buttons(&self, shared: SharedMap) -> bool {
        BUTTONS.set(shared);
        let mut entries = Vec::new();
        for (i, &to) in shared.iter().enumerate() {
            if i < SHARED && to != i as i8 {
                let label = match to {
                    63 => "Shake",
                    -1 => "none",
                    _ => NAMES[to as usize],
                };
                entries.push(format!("{}={}", NAMES[i], label));
            } else if i >= SHARED && (0..SHARED as i8).contains(&to) {
                // Preserve the pinned host's spelling for back inputs.
                let source = if i == SHARED { "GL" } else { "GR" };
                entries.push(format!("{source}={}", NAMES[to as usize]));
            }
        }
        let value = if entries.is_empty() {
            NIL
        } else {
            text(&entries.join(","))
        };
        let ok = self.write(ns(MAP_KEY), value);
        let map = shared.map(i32::from);
        unsafe { controller_panel_update(null(), map.as_ptr(), null(), 0, 0) };
        ok
    }
}

#[derive(Clone, Copy)]
struct Mapping {
    buttons: [i32; PHYSICAL],
    pads: [i32; 2],
    gyro: i32,
}
fn default_pads(model: &CStr) -> [i32; 2] {
    if model == TRITON { [1, 4] } else { [0, 0] }
}
fn model_key(model: &CStr) -> Id {
    unsafe { send!(ns(c"controller."), c"stringByAppendingString:", Id => ns(model); Id) }
}
fn index_key(i: usize) -> Id {
    unsafe { send!(number(i as i32), c"stringValue"; Id) }
}
impl Mapping {
    fn load(prefs: &Preferences, model: &CStr) -> Self {
        let mut mapping = Self {
            buttons: [-1; PHYSICAL],
            pads: default_pads(model),
            gyro: 1,
        };
        let shared = BUTTONS.get();
        for (out, &n) in mapping.buttons[..SHARED].iter_mut().zip(&shared) {
            *out = i32::from(n);
        }
        let stored;
        let value = if enabled() {
            stored = prefs.read(model_key(model));
            stored.0
        } else {
            get(prefs.session.0, ns(model))
        };
        if kind(value, c"NSDictionary") {
            mapping.read_options(value);
            let extra = get(value, ns(c"buttons"));
            if kind(extra, c"NSDictionary") {
                for (i, slot) in mapping.buttons.iter_mut().enumerate().skip(SHARED) {
                    if let Some(n) = target(get(extra, index_key(i))) {
                        *slot = n;
                    }
                }
            }
        }
        mapping
    }
    fn read_options(&mut self, value: Id) {
        let pads = get(value, ns(c"pads"));
        if array_len(pads, 2) {
            for (i, slot) in self.pads.iter_mut().enumerate() {
                if let Some(n @ 0..=4) = integer(at(pads, i)) {
                    *slot = n;
                }
            }
        }
        if let Some(n @ 0..=1) = integer(get(value, ns(c"gyro"))) {
            self.gyro = n;
        }
    }
    fn save(&self, prefs: &Preferences, model: &CStr, reset: bool) -> bool {
        let extra = dictionary();
        let value = dictionary();
        for (i, &n) in self.buttons.iter().enumerate().skip(SHARED) {
            if n != -1 {
                put(extra, index_key(i), number(n));
            }
        }
        unsafe {
            if send!(extra, c"count"; usize) != 0 {
                put(value, ns(c"buttons"), extra);
            }
            if self.pads != default_pads(model) {
                let modes = self.pads.map(number);
                let pads = send!(class(c"NSArray"), c"arrayWithObjects:count:", *const Id => modes.as_ptr(), usize => 2; Id);
                put(value, ns(c"pads"), pads);
            }
            if self.gyro == 0 {
                put(
                    value,
                    ns(c"gyro"),
                    send!(class(c"NSNumber"), c"numberWithBool:", bool => false; Id),
                );
            }
            put(prefs.session.0, ns(model), value);
            let stored = if send!(value, c"count"; usize) == 0 {
                NIL
            } else {
                value
            };
            let ok = prefs.write(model_key(model), stored);
            // Synchronization failure must not drop the current session's edits.
            self.apply(model, reset);
            ok
        }
    }
    fn apply(&self, model: &CStr, reset: bool) {
        unsafe {
            controller_panel_update(
                model.as_ptr(),
                self.buttons.as_ptr(),
                self.pads.as_ptr(),
                self.gyro,
                i32::from(reset),
            )
        };
    }
    fn import(&mut self, prefs: &Preferences, model: &CStr) -> bool {
        let legacy = get(prefs.legacy.0, ns(model));
        let dict = kind(legacy, c"NSDictionary");
        let buttons = if dict {
            get(legacy, ns(c"buttons"))
        } else {
            legacy
        };
        if !array_len(buttons, PHYSICAL) {
            self.apply(model, true);
            return false;
        }
        let mut shared = BUTTONS.get();
        for (i, slot) in shared[..PHYSICAL].iter_mut().enumerate() {
            if let Some(n) = target(at(buttons, i)) {
                if i < SHARED {
                    *slot = n as i8;
                } else {
                    self.buttons[i] = n;
                }
            }
        }
        if dict {
            self.read_options(legacy);
        }
        let ok = prefs.save_buttons(shared);
        self.save(prefs, model, true) && ok
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn controller_button_map() -> *const c_void {
    BUTTONS.with(|m| m.as_ptr().cast())
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn controller_map_for(
    model: Text,
    map: *mut i32,
    pads: *mut i32,
    gyro: *mut i32,
) {
    unsafe {
        let model = if model.is_null() {
            c""
        } else {
            CStr::from_ptr(model)
        };
        let result = PREFS.with(|p| Mapping::load(p, model));
        map.cast::<[i32; PHYSICAL]>().write(result.buttons);
        pads.cast::<[i32; 2]>().write(result.pads);
        gyro.write(result.gyro);
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn controller_panel_start() {
    PREFS.with(Preferences::reload);
}

struct Choice {
    handle: Id,
    joined: bool,
    label: String,
    model: CString,
    map: Mapping,
}
impl Choice {
    fn at(index: usize) -> Option<Self> {
        let (mut name, mut model, mut player) = (null(), null(), 0);
        let mut map = Mapping {
            buttons: [-1; PHYSICAL],
            pads: [0; 2],
            gyro: 0,
        };
        unsafe {
            let handle = controller_panel_pad(
                index,
                &mut name,
                &mut model,
                &mut player,
                map.buttons.as_mut_ptr(),
                map.pads.as_mut_ptr(),
                &mut map.gyro,
            );
            if handle.is_null() || name.is_null() || model.is_null() {
                return None;
            }
            // Text pointers expire on the next registry callback.
            let name = CStr::from_ptr(name).to_string_lossy();
            let joined = player >= 0;
            let label = if joined {
                format!("Player {}: {name}", player + 1)
            } else {
                format!("Waiting · {name}")
            };
            Some(Self {
                handle,
                joined,
                label,
                model: CStr::from_ptr(model).into(),
                map,
            })
        }
    }
    fn all() -> impl Iterator<Item = Self> {
        (0..unsafe { controller_panel_count() }).filter_map(Self::at)
    }
}

const SOURCES: [&CStr; PHYSICAL] = [
    c"East (right face)",
    c"South (bottom face)",
    c"North (top face)",
    c"West (left face)",
    c"Left stick press",
    c"Right stick press",
    c"Left shoulder",
    c"Right shoulder",
    c"Left trigger",
    c"Right trigger",
    c"Menu / Start",
    c"View / Select",
    c"D-pad left",
    c"D-pad up",
    c"D-pad right",
    c"D-pad down",
    c"L4 / Paddle 1",
    c"R4 / Paddle 2",
    c"L5 / Paddle 3",
    c"R5 / Paddle 4",
    c"Left pad click",
    c"Right pad click",
    c"Guide / Home",
    c"Quick Access / Share",
];
const TARGETS: [&CStr; 18] = [
    c"Unassigned",
    c"A",
    c"B",
    c"X",
    c"Y",
    c"Left stick press",
    c"Right stick press",
    c"L",
    c"R",
    c"ZL",
    c"ZR",
    c"+",
    c"-",
    c"D-pad left",
    c"D-pad up",
    c"D-pad right",
    c"D-pad down",
    c"Shake",
];
const MODES: [&CStr; 5] = [
    c"Off",
    c"D-pad",
    c"Left stick",
    c"Right stick",
    c"Switch touchscreen",
];
const FIXED_NOTE: &CStr = c"Standard buttons are fixed by the launch environment or env.txt for this run. Extra inputs remain configurable for this model.";
const SAVED_NOTE: &CStr = c"Standard button choices apply to every controller for this game and are shared with launchers. Extra inputs, trackpads and motion are saved per model.";
const SESSION_NOTE: &CStr = c"Saved choices are disabled. Changes apply only to this session. Standard buttons apply to every controller; extra inputs apply to this model.";

#[repr(C)]
#[derive(Clone, Copy)]
struct Pair(f64, f64);
#[repr(C)]
#[derive(Clone, Copy)]
struct Rect(f64, f64, f64, f64);

fn selector(name: &CStr) -> Id {
    unsafe { sel_registerName(name.as_ptr()) }
}
fn owner() -> Id {
    OWNER.with(|o| o.0)
}
fn view(name: &CStr, rect: Rect) -> Owned {
    unsafe {
        let obj = send!(class(name), c"alloc"; Id);
        Owned(send!(obj, c"initWithFrame:", Rect => rect; Id))
    }
}
// The window owns its contents and remains allocated when closed.
fn add(parent: Id, child: Id, frame: Rect) -> Id {
    unsafe {
        send!(child, c"setFrame:", Rect => frame; ());
        send!(parent, c"addSubview:", Id => child; ());
    }
    child
}
fn label(parent: Id, title: &CStr, frame: Rect) {
    unsafe {
        let field = send!(class(c"NSTextField"), c"labelWithString:", Id => ns(title); Id);
        add(parent, field, frame);
    }
}
fn button(parent: Id, title: &CStr, action: &CStr, frame: Rect) -> Id {
    unsafe {
        let b = send!(class(c"NSButton"), c"buttonWithTitle:target:action:", Id => ns(title), Id => owner(), Id => selector(action); Id);
        add(parent, b, frame)
    }
}
fn popup(parent: Id, action: &CStr, tag: usize, items: &[&CStr], frame: Rect) -> Id {
    unsafe {
        let obj = view(c"NSPopUpButton", frame);
        for item in items {
            send!(obj.0, c"addItemWithTitle:", Id => ns(item); ());
        }
        send!(obj.0, c"setTag:", isize => tag as isize; ());
        send!(obj.0, c"setTarget:", Id => owner(); ());
        send!(obj.0, c"setAction:", Id => selector(action); ());
        send!(parent, c"addSubview:", Id => obj.0; ());
        obj.0
    }
}
fn select(item: Id, index: i32, enabled: bool) {
    unsafe {
        send!(item, c"selectItemAtIndex:", isize => index as isize; ());
        send!(item, c"setEnabled:", bool => enabled; ());
    }
}

struct Panel {
    window: Owned,
    devices: Id,
    note: Id,
    import: Id,
    pads: [Id; 2],
    gyro: Id,
    recenter: Id,
    buttons: [Id; PHYSICAL],
    presets: [Id; 2],
    selected: Cell<Id>,
    waiting: Cell<Id>,
}
impl Panel {
    fn new() -> Self {
        unsafe {
            let obj = send!(class(c"NSPanel"), c"alloc"; Id);
            // Titled | closable, with buffered backing.
            let window = Owned(
                send!(obj, c"initWithContentRect:styleMask:backing:defer:", Rect => Rect(0.,0.,520.,770.), usize => 3, usize => 2, bool => false; Id),
            );
            send!(window.0, c"setTitle:", Id => ns(c"Controller Mapping"); ());
            send!(window.0, c"setReleasedWhenClosed:", bool => false; ());
            let v = send!(window.0, c"contentView"; Id);
            let devices = popup(v, c"selectDevice:", 0, &[], Rect(20., 720., 480., 30.));
            let note = send!(class(c"NSTextField"), c"wrappingLabelWithString:", Id => ns(c""); Id);
            add(v, note, Rect(20., 657., 480., 57.));
            let import = button(
                v,
                c"Import previous mapping for this model",
                c"importPrevious:",
                Rect(20., 620., 480., 30.),
            );
            let pads = std::array::from_fn(|i| {
                let y = 582. - i as f64 * 32.;
                label(
                    v,
                    if i == 0 {
                        c"Left trackpad"
                    } else {
                        c"Right trackpad"
                    },
                    Rect(20., y + 4., 180., 24.),
                );
                popup(v, c"mapPad:", i, &MODES, Rect(255., y, 235., 28.))
            });
            let gyro = send!(class(c"NSButton"), c"checkboxWithTitle:target:action:", Id => ns(c"Motion controls"), Id => owner(), Id => selector(c"mapGyro:"); Id);
            add(v, gyro, Rect(20., 510., 220., 28.));
            let recenter = button(
                v,
                c"Recenter gyro",
                c"recenterGyro:",
                Rect(255., 510., 235., 28.),
            );
            let scroll = view(c"NSScrollView", Rect(20., 65., 480., 425.));
            send!(scroll.0, c"setHasVerticalScroller:", bool => true; ());
            let height = PHYSICAL as f64 * 32.;
            let rows = view(c"NSView", Rect(0., 0., 455., height));
            let buttons = std::array::from_fn(|i| {
                let y = (PHYSICAL - 1 - i) as f64 * 32.;
                label(rows.0, SOURCES[i], Rect(0., y + 4., 230., 24.));
                popup(rows.0, c"mapButton:", i, &TARGETS, Rect(235., y, 210., 28.))
            });
            send!(scroll.0, c"setDocumentView:", Id => rows.0; ());
            send!(v, c"addSubview:", Id => scroll.0; ());
            let clip = send!(scroll.0, c"contentView"; Id);
            let size = send!(scroll.0, c"contentSize"; Pair);
            send!(clip, c"scrollToPoint:", Pair => Pair(0.,height-size.1); ());
            let presets = std::array::from_fn(|i| {
                let title = if i == 0 {
                    c"Nintendo Positions"
                } else {
                    c"Xbox Labels"
                };
                let preset = button(
                    v,
                    title,
                    c"preset:",
                    Rect(20. + i as f64 * 245., 18., 235., 32.),
                );
                send!(preset, c"setTag:", isize => i as isize; ());
                preset
            });
            send!(window.0, c"center"; ());
            dm_mac_l10n_apply_window(window.0);
            Self {
                window,
                devices,
                note,
                import,
                pads,
                gyro,
                recenter,
                buttons,
                presets,
                selected: Cell::new(NIL),
                waiting: Cell::new(NIL),
            }
        }
    }
    fn refresh(&self, requested: Option<usize>) {
        let mut choices: Vec<_> = Choice::all().collect();
        choices.sort_by_key(|c| !c.joined);
        // Follow an explicitly selected waiting pad as it joins. Otherwise
        // the first player to join takes precedence over an idle device.
        let index = requested
            .filter(|&i| i < choices.len())
            .or_else(|| {
                choices.iter().position(|c| {
                    c.handle == self.waiting.get() || (c.joined && c.handle == self.selected.get())
                })
            })
            .unwrap_or(0);
        let choice = choices.get(index);
        let selected = choice.filter(|c| c.joined);
        self.waiting.set(
            choice
                .filter(|c| !c.joined && (requested.is_some() || c.handle == self.waiting.get()))
                .map_or(NIL, |c| c.handle),
        );
        self.selected.set(selected.map_or(NIL, |c| c.handle));
        let model = selected.map_or(c"", |c| c.model.as_c_str());
        let triton = model == TRITON;
        let (fixed, legacy) = PREFS.with(|p| (p.fixed.get(), get(p.legacy.0, ns(model))));
        let note = if choice.is_some() && selected.is_none() {
            c"Press a button on this controller while the game window is active to join and edit its mapping."
        } else if fixed {
            FIXED_NOTE
        } else if enabled() {
            SAVED_NOTE
        } else {
            SESSION_NOTE
        };
        let editable = selected.is_some() && !fixed;
        let motion = selected.is_some_and(|c| c.map.gyro != 0);
        unsafe {
            send!(self.devices, c"removeAllItems"; ());
            // NSPopUpButton replaces items with duplicate titles. Keep
            // identical pads separately selectable, including in merge mode.
            let mut titles = HashSet::new();
            for c in &choices {
                let mut label = c.label.clone();
                let mut n = 2;
                while titles.contains(&label) {
                    label = format!("{} ({n})", c.label);
                    n += 1;
                }
                send!(self.devices, c"addItemWithTitle:", Id => text(&label); ());
                titles.insert(label);
            }
            if choice.is_none() {
                send!(self.devices, c"addItemWithTitle:", Id => ns(c"Connect a controller and press a button to configure it"); ());
            } else {
                send!(self.devices, c"selectItemAtIndex:", isize => index as isize; ());
            }
            send!(self.note, c"setStringValue:", Id => ns(note); ());
            send!(self.import, c"setHidden:", bool => legacy.is_null(); ());
            for b in [self.import, self.presets[0], self.presets[1]] {
                send!(b, c"setEnabled:", bool => editable; ());
            }
            for (i, pad) in self.pads.iter().enumerate() {
                select(*pad, selected.map_or(0, |c| c.map.pads[i]), triton);
            }
            send!(self.gyro, c"setEnabled:", bool => triton; ());
            send!(self.gyro, c"setState:", isize => isize::from(motion); ());
            send!(self.recenter, c"setEnabled:", bool => triton && motion; ());
            for (i, button) in self.buttons.iter().enumerate() {
                let n = selected.map_or(-1, |c| c.map.buttons[i]);
                select(
                    *button,
                    if n == 63 { 17 } else { n + 1 },
                    selected.is_some() && (i >= SHARED || !fixed),
                );
            }
            dm_mac_l10n_apply_view(send!(self.window.0, c"contentView"; Id));
        }
    }
    fn action(&self, sel: Id, sender: Id) {
        if sel == selector(c"selectDevice:") {
            let index = unsafe { send!(self.devices, c"indexOfSelectedItem"; isize) };
            self.refresh(usize::try_from(index).ok());
            return;
        }
        let Some(mut c) = Choice::all().find(|c| c.joined && c.handle == self.selected.get())
        else {
            return;
        };
        if sel == selector(c"recenterGyro:") {
            unsafe { controller_panel_recenter(c.handle) };
            return;
        }
        let tag = || unsafe { send!(sender, c"tag"; isize) as usize };
        let index = || unsafe { send!(sender, c"indexOfSelectedItem"; isize) };
        let result = PREFS.with(|prefs| {
            if sel == selector(c"mapButton:") {
                let i = tag();
                let target = match index() {
                    n @ 0..=16 => n as i32 - 1,
                    17 => 63,
                    _ => return None,
                };
                if i < SHARED {
                    if prefs.fixed.get() {
                        return Some(false);
                    }
                    let mut shared = BUTTONS.get();
                    shared[i] = target as i8;
                    return Some(prefs.save_buttons(shared));
                }
                *c.map.buttons.get_mut(i)? = target;
            } else if sel == selector(c"mapPad:") {
                let n @ 0..=4 = index() else { return None };
                *c.map.pads.get_mut(tag())? = n as i32;
            } else if sel == selector(c"mapGyro:") {
                c.map.gyro = i32::from(unsafe { send!(sender, c"state"; isize) } == 1);
                return Some(c.map.save(prefs, &c.model, true));
            } else if prefs.fixed.get() {
                return None;
            } else if sel == selector(c"preset:") {
                let mut shared = BUTTONS.get();
                for (i, v) in shared[..SHARED].iter_mut().enumerate() {
                    *v = i as i8;
                }
                if tag() != 0 {
                    shared.swap(0, 1);
                    shared.swap(2, 3);
                }
                return Some(prefs.save_buttons(shared));
            } else if sel == selector(c"importPrevious:") {
                return Some(c.map.import(prefs, &c.model));
            } else {
                return None;
            }
            Some(c.map.save(prefs, &c.model, false))
        });
        if let Some(ok) = result {
            unsafe {
                if !ok {
                    let alert = Owned(send!(class(c"NSAlert"), c"new"; Id));
                    send!(alert.0, c"setMessageText:", Id => ns(c"Controller mapping could not be saved"); ());
                    send!(alert.0, c"setInformativeText:", Id => ns(c"The mapping works for this session. Check the app log and available disk space."); ());
                    dm_mac_l10n_apply_alert(alert.0);
                    send!(alert.0, c"runModal"; isize);
                }
                controller_panel_publish();
            }
            self.refresh(None);
        }
    }
}

unsafe extern "C" fn perform_action(_: Id, sel: Id, sender: Id) {
    PANEL.with(|panel| {
        if sel == selector(c"show:") {
            PREFS.with(Preferences::reload);
            unsafe { controller_panel_publish() };
            let p = panel.get_or_init(Panel::new);
            p.refresh(None);
            unsafe { send!(p.window.0, c"makeKeyAndOrderFront:", Id => NIL; ()) };
        } else if let Some(p) = panel.get() {
            p.action(sel, sender);
        }
    });
}
fn action_target() -> Owned {
    unsafe {
        let cls = objc_allocateClassPair(class(c"NSObject"), c"FEOControllerPanel".as_ptr(), 0);
        for action in [
            c"show:",
            c"selectDevice:",
            c"mapButton:",
            c"mapPad:",
            c"mapGyro:",
            c"recenterGyro:",
            c"preset:",
            c"importPrevious:",
        ] {
            class_addMethod(
                cls,
                selector(action),
                perform_action as *const c_void,
                c"v@:@".as_ptr(),
            );
        }
        objc_registerClassPair(cls);
        Owned(send!(cls, c"new"; Id))
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn controller_panel_refresh() {
    PANEL.with(|panel| {
        if let Some(p) = panel.get() {
            p.refresh(None);
        }
    });
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn front_controllers_menu() -> Id {
    unsafe {
        let obj = send!(class(c"NSMenu"), c"alloc"; Id);
        let menu = send!(obj, c"initWithTitle:", Id => ns(c"Controllers"); Id);
        let item = send!(menu, c"addItemWithTitle:action:keyEquivalent:", Id => ns(c"Button Mapping…"), Id => selector(c"show:"), Id => ns(c""); Id);
        send!(item, c"setTarget:", Id => owner(); ());
        dm_mac_l10n_apply(menu);
        send!(menu, c"autorelease"; Id)
    }
}
