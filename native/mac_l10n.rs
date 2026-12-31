// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Mac menu and panel localization. Foundation resolves resources and decodes
//! JSON. Only owned Rust strings cross the cache lock or an autorelease pool.
//! The UI entry points borrow live AppKit objects on the main thread. NSString
//! results are returned at +0, like the original inline functions.
use crate::metal_library::{
    Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string,
};
use std::{
    collections::HashMap,
    ffi::{CStr, CString, c_char, c_void},
    ptr::{copy_nonoverlapping, null_mut},
    sync::{Arc, Mutex},
};

type Text = *const c_char;
const NIL: Id = null_mut();
const UTF8: usize = 4;
unsafe extern "C" {
    fn objc_autorelease(object: Id) -> Id;
    fn objc_getAssociatedObject(object: Id, key: *const c_void) -> Id;
    fn objc_setAssociatedObject(object: Id, key: *const c_void, value: Id, policy: usize);
    fn sscanf(s: Text, fmt: Text, ...) -> i32;
}

fn class(name: &CStr) -> Id {
    unsafe { objc_getClass(name.as_ptr()) }
}
fn sel(name: &CStr) -> Id {
    unsafe { sel_registerName(name.as_ptr()) }
}
fn kind(object: Id, name: &CStr) -> bool {
    unsafe { send!(object, c"isKindOfClass:", Id => class(name); bool) }
}
fn elements(array: Id) -> impl Iterator<Item = Id> {
    let n = unsafe { send!(array, c"count"; usize) };
    (0..n).map(move |i| unsafe { send!(array, c"objectAtIndex:", usize => i; Id) })
}

fn ns(s: &str) -> Id {
    unsafe {
        let raw = send!(class(c"NSString"), c"alloc"; Id);
        objc_autorelease(
            send!(raw, c"initWithBytes:length:encoding:", *const u8 => s.as_ptr(),
            usize => s.len(), usize => UTF8; Id),
        )
    }
}
fn read(s: Id) -> String {
    unsafe {
        let p = send!(s, c"UTF8String"; *const u8);
        if p.is_null() {
            return String::new();
        }
        let len = send!(s, c"lengthOfBytesUsingEncoding:", usize => UTF8; usize);
        String::from_utf8_lossy(std::slice::from_raw_parts(p, len)).into_owned()
    }
}
fn nonempty(s: Id) -> bool {
    unsafe { send!(s, c"length"; usize) != 0 }
}
fn c_text(p: Text) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(p) }
        .to_str()
        .unwrap_or_default()
        .to_owned()
}

fn language(tag: &str) -> Option<&'static str> {
    let tag = tag.trim().to_lowercase();
    Some(match tag.as_str() {
        "chinese" => "zh",
        "portuguese" => "pt-br",
        "japanese" => "ja",
        "korean" => "ko",
        "german" | "deutsch" => "de",
        "spanish" => "es",
        "french" => "fr",
        "italian" => "it",
        "swedish" => "sv",
        "english" => "en",
        _ => match tag.split(['-', '_']).next()? {
            "yue" | "zh" => "zh",
            "pt" => "pt-br",
            "ja" => "ja",
            "ko" => "ko",
            "de" => "de",
            "es" => "es",
            "fr" => "fr",
            "it" => "it",
            "sv" => "sv",
            "en" => "en",
            _ => return None,
        },
    })
}
fn match_lang(preferred: Id, override_lang: &str) -> &'static str {
    if let Some(lang) = language(override_lang) {
        return lang;
    }
    let list = if preferred.is_null() {
        unsafe { send!(class(c"NSLocale"), c"preferredLanguages"; Id) }
    } else {
        preferred
    };
    elements(list)
        .filter(|&s| kind(s, c"NSString"))
        .find_map(|s| language(&read(s)))
        .unwrap_or("en")
}

fn json_path() -> Id {
    if let Some(path) = std::env::var_os("DM_MAC_MENU_L10N").filter(|p| !p.is_empty()) {
        return path.to_str().map_or(NIL, ns);
    }
    unsafe {
        let bundle = send!(class(c"NSBundle"), c"mainBundle"; Id);
        let path = send!(bundle, c"pathForResource:ofType:", Id => string(c"mac_menu_l10n"), Id => string(c"json"); Id);
        let files = send!(class(c"NSFileManager"), c"defaultManager"; Id);
        if nonempty(path) && send!(files, c"isReadableFileAtPath:", Id => path; bool) {
            return path;
        }
        if let Ok(exe) = std::env::current_exe().and_then(std::fs::canonicalize)
            && let Some(dir) = exe.parent().and_then(|p| p.to_str())
        {
            let dir = ns(dir);
            for rel in [
                "../Resources/mac_menu_l10n.json",
                "../mac/mac_menu_l10n.json",
                "../../../mac/mac_menu_l10n.json",
            ] {
                let path = send!(dir, c"stringByAppendingPathComponent:", Id => ns(rel); Id);
                let path = send!(path, c"stringByStandardizingPath"; Id);
                if send!(files, c"isReadableFileAtPath:", Id => path; bool) {
                    return path;
                }
            }
        }
    }
    NIL
}

fn json_dict(data: Id) -> Id {
    if data.is_null() {
        return NIL;
    }
    let obj = unsafe {
        send!(class(c"NSJSONSerialization"), c"JSONObjectWithData:options:error:",
            Id => data, usize => 0, *mut Id => null_mut(); Id)
    };
    if kind(obj, c"NSDictionary") { obj } else { NIL }
}
fn entry(map: Id, key: Id) -> Id {
    unsafe { send!(map, c"objectForKey:", Id => key; Id) }
}
fn merge(values: &mut HashMap<String, String>, map: Id) {
    if !kind(map, c"NSDictionary") {
        return;
    }
    let keys = unsafe { send!(map, c"allKeys"; Id) };
    for key in elements(keys) {
        let value = entry(map, key);
        if kind(key, c"NSString") && kind(value, c"NSString") {
            let translation = read(value);
            if !translation.trim().is_empty() {
                values.insert(read(key), translation);
            }
        }
    }
}

struct Catalog {
    generation: u64,
    lang: &'static str,
    values: HashMap<String, String>,
}

impl Catalog {
    fn load(generation: u64) -> Self {
        let lang = match_lang(NIL, &std::env::var("DM_MAC_MENU_LANG").unwrap_or_default());
        let mut values = HashMap::new();
        // Collapse just the two relevant language maps, then overlay the
        // launcher's overrides. A blank value never hides a usable fallback.
        let path = json_path();
        if nonempty(path) {
            let data =
                unsafe { send!(class(c"NSData"), c"dataWithContentsOfFile:", Id => path; Id) };
            let root = json_dict(data);
            merge(&mut values, entry(root, ns("en")));
            if lang != "en" {
                merge(&mut values, entry(root, ns(lang)));
            }
        }
        if let Some(raw) = std::env::var_os("DM_MAC_MENU_TEXT").filter(|v| !v.is_empty()) {
            let bytes = raw.as_encoded_bytes();
            let data = unsafe {
                send!(class(c"NSData"), c"dataWithBytes:length:", *const u8 => bytes.as_ptr(), usize => bytes.len(); Id)
            };
            merge(&mut values, json_dict(data));
        }
        Self {
            generation,
            lang,
            values,
        }
    }
    fn get<'a>(&'a self, key: &str, fallback: &'a str) -> &'a str {
        if key.is_empty() {
            return fallback;
        }
        self.values.get(key).map_or(fallback, String::as_str)
    }
}

// One immutable snapshot per walk, including its generation. Never hold the
// lock across control property setters, which may re-enter the localizer.
static CACHE: Mutex<(u64, Option<Arc<Catalog>>)> = Mutex::new((0, None));
fn catalog() -> Arc<Catalog> {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let generation = cache.0;
    Arc::clone(
        cache
            .1
            .get_or_insert_with(|| Arc::new(Catalog::load(generation))),
    )
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn dm_mac_menu_reset_cache() {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.0 = cache.0.wrapping_add(1);
    cache.1 = None;
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn dm_mac_menu_generation() -> u64 {
    catalog().generation
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn dm_mac_menu_active_lang() -> Id {
    ns(catalog().lang)
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_mac_menu_match_lang(preferred: Id, env_lang: Text) -> Id {
    ns(match_lang(preferred, &c_text(env_lang)))
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_mac_menu_str(key: Text, fallback: Id) -> Id {
    let key = c_text(key);
    if !key.is_empty()
        && let Some(value) = catalog().values.get(&key)
    {
        return ns(value);
    }
    if fallback.is_null() { ns("") } else { fallback }
}

// Only %@, %d, %% and single-digit positional variants are allowed. Never
// forward a launcher-supplied format string to a variadic method.
enum Arg<'a> {
    Str(&'a str),
    Num(i32),
}
use Arg::{Num, Str};

fn render(tmpl: &str, specs: &[u8], args: &[Arg<'_>]) -> Option<String> {
    if specs.len() > 9 {
        return None;
    }
    let mut result = String::with_capacity(tmpl.len());
    let mut seen = [false; 9];
    let mut next = 0;
    let mut positional = false;
    let mut rest = tmpl;
    while let Some((prefix, tail)) = rest.split_once('%') {
        result.push_str(prefix);
        if let Some(tail) = tail.strip_prefix('%') {
            result.push('%');
            rest = tail;
            continue;
        }
        let (idx, tail) = match tail.as_bytes() {
            [n @ b'1'..=b'9', b'$', ..] if next == 0 => {
                positional = true;
                (usize::from(n - b'1'), &tail[2..])
            }
            _ if !positional => {
                next += 1;
                (next - 1, tail)
            }
            _ => return None,
        };
        let spec = *specs.get(idx)?;
        if !matches!(spec, b'@' | b'd') || tail.as_bytes().first() != Some(&spec) {
            return None;
        }
        seen[idx] = true;
        rest = &tail[1..];
        match args.get(idx) {
            Some(Str(s)) => result.push_str(s),
            Some(Num(n)) => result.push_str(&n.to_string()),
            None => {} // validation only
        }
    }
    result.push_str(rest);
    seen[..specs.len()].iter().all(|v| *v).then_some(result)
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_mac_menu_valid_fmt(tmpl: Id, expected: Text) -> i32 {
    if tmpl.is_null() || expected.is_null() {
        return 0;
    }
    let s = unsafe { send!(tmpl, c"UTF8String"; Text) };
    if s.is_null() {
        return 0;
    }
    let specs = unsafe { CStr::from_ptr(expected) }.to_bytes();
    render(&c_text(s), specs, &[]).is_some().into()
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_mac_menu_fmt1(key: Text, fallback: Id, a: Id) -> Id {
    ns(&catalog().fmt(&c_text(key), &read(fallback), &[Str(&read(a))]))
}
impl Catalog {
    fn fmt<const N: usize>(&self, key: &str, fallback: &str, args: &[Arg<'_>; N]) -> String {
        let specs = args.each_ref().map(|a| match a {
            Str(_) => b'@',
            Num(_) => b'd',
        });
        let candidate = self.get(key, fallback);
        render(candidate, &specs, args)
            .or_else(|| render(fallback, &specs, args))
            .unwrap_or_else(|| fallback.to_owned())
    }

    fn build(&self, raw: &str) -> String {
        if let Some(id) = between(raw, "build ", "") {
            return self.fmt("cheats.buildOnly", "build %@", &[Str(id)]);
        }
        if let Some((version, id)) = raw.split_once(" (build ")
            && let Some(id) = between(id, "", ")")
        {
            return self.fmt(
                "cheats.buildWithVersion",
                "%@ (build %@)",
                &[Str(version), Str(id)],
            );
        }
        raw.to_owned()
    }
    fn title(&self, raw: &str) -> String {
        let once = raw.strip_suffix(" (apply once)");
        let base = once.unwrap_or(raw);
        let mut result = if let Some(prefix) = base.strip_suffix(" — master code (always on)") {
            format!(
                "{prefix} {}",
                self.get("cheats.masterSuffix", "(master code, always on)")
            )
        } else if let Some(prefix) = base.strip_suffix(" (nxnative only)") {
            format!(
                "{prefix} {}",
                self.get("cheats.hostSuffix", "(nxnative only)")
            )
        } else {
            base.to_owned()
        };
        if once.is_some() {
            result.push(' ');
            result.push_str(self.get("cheats.onceSuffix", "(apply once)"));
        }
        result
    }
}

const MENU: i32 = 0;
const HDR_MENU: i32 = 1;
const VIEW: i32 = 2;
const POPUP: i32 = 3;
const WINDOW: i32 = 4;
const ALERT: i32 = 5;
const FOUND_ITEM: i32 = 6;
const QUIT_ITEM: i32 = 7;
const REMOVE_AMIIBO: i32 = 8;
const CHEAT_ROW: i32 = 9;
const CHEAT_SYS_ROW: i32 = 10;

fn exact_key(text: &str, ctx: i32) -> Option<&'static str> {
    Some(match text {
        "Off" if ctx == HDR_MENU => "window.hdrOff",
        "Off" => "controllers.padOff",
        "Cheats" if ctx == WINDOW => "cheats.panelTitle",
        "Cheats" => "cheats.menu",
        "Left stick press" if ctx == POPUP => "controllers.dst.ls",
        "Right stick press" if ctx == POPUP => "controllers.dst.rs",
        "D-pad left" if ctx == POPUP => "controllers.dst.dleft",
        "D-pad up" if ctx == POPUP => "controllers.dst.dup",
        "D-pad right" if ctx == POPUP => "controllers.dst.dright",
        "D-pad down" if ctx == POPUP => "controllers.dst.ddown",
        "Window" => "window.menu",
        "Enter Full Screen" => "window.enterFullScreen",
        "Keep on Top" => "window.keepOnTop",
        "HDR" => "window.hdr",
        "BT.2446" => "window.hdrBt2446",
        "Game's HDR" => "window.hdrGame",
        "Next HDR Mode" => "window.nextHdrMode",
        "Take Screenshot" => "window.takeScreenshot",
        "Show Screenshots" => "window.showScreenshots",
        "Pause When Unfocused" => "window.pauseWhenUnfocused",
        "Mute Sound" => "settings.muteAudio",
        "Controls" => "controls.menu",
        "Right Stick Motion" => "controls.rightStickMotion",
        "Reassign Players" => "controls.reassignPlayers",
        "Amiibo" => "amiibo.menu",
        "Scan Amiibo…" => "amiibo.scan",
        "Load Amiibo (.bin)…" => "amiibo.scan",
        "No amiibo on the reader" => "amiibo.noneOnReader",
        "OK" => "amiibo.ok",
        "Show Cheats Window" => "cheats.showWindow",
        "Cheats On" => "cheats.masterOn",
        "Restore Saved Cheats (safe mode)" => "cheats.restoreSafeMenu",
        "Reload cheats" => "cheats.reloadMenu",
        "Reload Cheats" => "cheats.reloadMenu",
        "Open cheats folder" => "cheats.openFolderMenu",
        "Open Cheats Folder" => "cheats.openFolderMenu",
        "Last run ended unexpectedly with cheats on: all are off." => "cheats.safeBanner",
        "Last run ended unexpectedly with cheats on, so all are off." => "cheats.safeBanner",
        "Restore" => "cheats.restoreButton",
        "Select All" => "cheats.selectAll",
        "Deselect All" => "cheats.deselectAll",
        "Search" => "cheats.search",
        "Open Folder" => "cheats.openFolderButton",
        "Reload" => "cheats.reloadButton",
        "Find Cheats…" => "cheats.findCheats",
        "Report" => "cheats.reportButton",
        "Looking…" => "cheats.looking",
        "No cheat files of this game in Ryujinx, the yuzu family or an SD card" => {
            "cheats.noneFound"
        }
        "Cancel" => "cheats.cancel",
        "Use for This Build" => "cheats.useForBuild",
        "Replace" => "cheats.replaceButton",
        "Apply" => "cheats.applyButton",
        "Details" => "cheats.detailsLabel",
        "Show what it writes now, and its note" => "cheats.detailsTip",
        "Show what it writes now and its note" => "cheats.detailsTip",
        "Copy Command" => "cheats.copyCommand",
        "Cheats are off: no cheats folder (DM_CHEATS or DM_ROOT is not set)" => {
            "cheats.noFolderHeader"
        }
        "Controllers" => "controllers.menu",
        "Button Mapping…" => "controllers.buttonMapping",
        "Controller Mapping" => "controllers.panelTitle",
        "Import previous mapping for this model" => "controllers.importLegacy",
        "D-pad" => "controllers.padDpad",
        "Left stick" => "controllers.padLeftStick",
        "Right stick" => "controllers.padRightStick",
        "Switch touchscreen" => "controllers.padTouch",
        "Left trackpad" => "controllers.leftTrackpad",
        "Right trackpad" => "controllers.rightTrackpad",
        "Motion controls" => "controllers.motionControls",
        "Recenter gyro" => "controllers.recenterGyro",
        "Unassigned" => "controllers.dst.unassigned",
        "Shake" => "controllers.dst.shake",
        "Nintendo Positions" => "controllers.presetNintendo",
        "Xbox Labels" => "controllers.presetXbox",
        "Connect a controller and press a button to configure it" => "controllers.connectPrompt",
        "Standard buttons are fixed by the launch environment or env.txt for this run. Extra inputs remain configurable for this model." => {
            "controllers.noteFixed"
        }
        "Standard button choices apply to every controller for this game and are shared with launchers. Extra inputs, trackpads and motion are saved per model." => {
            "controllers.noteSaved"
        }
        "Saved choices are disabled. Changes apply only to this session. Standard buttons apply to every controller; extra inputs apply to this model." => {
            "controllers.noteSession"
        }
        "Saved choices are disabled. Changes apply only to this session. Standard buttons apply to every controller, and extra inputs apply to this model." => {
            "controllers.noteSession"
        }
        "Controller mapping could not be saved" => "controllers.saveFailedTitle",
        "The mapping works for this session. Check the app log and available disk space." => {
            "controllers.saveFailedInfo"
        }
        "East (right face)" => "controllers.src.east",
        "South (bottom face)" => "controllers.src.south",
        "North (top face)" => "controllers.src.north",
        "West (left face)" => "controllers.src.west",
        "Left stick press" => "controllers.src.ls",
        "Right stick press" => "controllers.src.rs",
        "Left shoulder" => "controllers.src.l",
        "Right shoulder" => "controllers.src.r",
        "Left trigger" => "controllers.src.zl",
        "Right trigger" => "controllers.src.zr",
        "Menu / Start" => "controllers.src.start",
        "View / Select" => "controllers.src.select",
        "D-pad left" => "controllers.src.dleft",
        "D-pad up" => "controllers.src.dup",
        "D-pad right" => "controllers.src.dright",
        "D-pad down" => "controllers.src.ddown",
        "L4 / Paddle 1" => "controllers.src.l4",
        "R4 / Paddle 2" => "controllers.src.r4",
        "L5 / Paddle 3" => "controllers.src.l5",
        "R5 / Paddle 4" => "controllers.src.r5",
        "Left pad click" => "controllers.src.lpad",
        "Right pad click" => "controllers.src.rpad",
        "Guide / Home" => "controllers.src.home",
        "Quick Access / Share" => "controllers.src.share",
        _ => return None,
    })
}

fn between<'a>(s: &'a str, prefix: &str, suffix: &str) -> Option<&'a str> {
    s.strip_prefix(prefix)?
        .strip_suffix(suffix)
        .filter(|v| !v.is_empty())
}

impl Catalog {
    fn system_row(&self, text: &str) -> Option<String> {
        if let Some((name, why)) = text
            .strip_prefix("Left out of this build: ")
            .and_then(|row| row.split_once(" — "))
        {
            return Some(self.fmt(
                "cheats.skippedRow",
                "Left out of this build: %@ (%@)",
                &[Str(name), Str(why)],
            ));
        }
        if let Some(build) = between(
            text,
            "Cheats for ",
            ": another version of the game, its addresses do not fit this one",
        ) {
            return Some(self.fmt(
                "cheats.otherBuildRow",
                "Cheats for %@: another version of the game, its addresses do not fit this one",
                &[Str(&self.build(build))],
            ));
        }
        between(
            text,
            "",
            ": anchored cheats, not compiled for this build yet",
        )
        .map(|src| {
            self.fmt(
                "cheats.anchoredRow",
                "%@: anchored cheats, not compiled for this build yet",
                &[Str(src)],
            )
        })
    }

    fn value_tip(&self, text: &str) -> Option<String> {
        let (kind, range) = between(text, "Value (", ")")?.split_once(", ")?;
        Some(self.fmt(
            "cheats.valueTip",
            "Value (%@, %@)",
            &[Str(kind), Str(range)],
        ))
    }
    fn control_tip(&self, text: &str) -> String {
        const DETAILS: &str = "Show what it writes now and its note";
        match text {
            DETAILS | "Show what it writes now, and its note" => {
                self.get("cheats.detailsTip", DETAILS).to_owned()
            }
            _ => self.value_tip(text).unwrap_or_else(|| text.to_owned()),
        }
    }
    fn cheat_tip(&self, text: &str) -> String {
        const HOST: &str =
            "Run by nxnative itself: keeps the highest value seen since it was turned on.";
        let mut lines = text.split('\n');
        let mut out = self.title(lines.next().unwrap_or_default());
        for line in lines {
            out.push('\n');
            out.push_str(match line {
                HOST | "Run by nxnative itself: it keeps the highest value seen since it was turned on; other engines see an empty entry." => self.get("cheats.tipHost", HOST),
                "Applied once: it writes one pass, then turns itself off." => self.get("cheats.tipOnce", line),
                "Switching it off puts the game's original code back." => self.get("cheats.tipPair", line),
                "Resolved weakly for this build: check its effect." => self.get("cheats.tipWeak", line),
                _ => line,
            });
        }
        out
    }
    fn header(&self, text: &str) -> Option<String> {
        let end = text.find(" cheats, ")?;
        let start = text[..end].rfind(": ")?;
        let tail = CString::new(&text[start + 2..]).ok()?;
        let (mut n, mut on, mut masters, mut used) = (0i32, 0i32, 0i32, 0i32);
        // Keep the original decimal and whitespace grammar, including the
        // requirement that the entire suffix was consumed.
        let matched = unsafe {
            sscanf(
                tail.as_ptr(),
                c"%d cheats, %d on, %d master%n".as_ptr(),
                &mut n,
                &mut on,
                &mut masters,
                &mut used,
            )
        };
        if matched == 3 && used as usize == tail.as_bytes().len() {
            return Some(self.fmt(
                "cheats.headerCountsMaster",
                "%@: %d cheats, %d on, %d master",
                &[
                    Str(&self.build(&text[..start])),
                    Num(n),
                    Num(on),
                    Num(masters),
                ],
            ));
        }
        let matched = unsafe {
            sscanf(
                tail.as_ptr(),
                c"%d cheats, %d on%n".as_ptr(),
                &mut n,
                &mut on,
                &mut used,
            )
        };
        (matched == 2 && used as usize == tail.as_bytes().len()).then(|| {
            self.fmt(
                "cheats.headerCounts",
                "%@: %d cheats, %d on",
                &[Str(&self.build(&text[..start])), Num(n), Num(on)],
            )
        })
    }

    fn text(&self, text: &str, ctx: i32) -> String {
        if ctx == CHEAT_ROW {
            return self.title(text);
        }
        if ctx == CHEAT_SYS_ROW {
            return self.system_row(text).unwrap_or_else(|| text.to_owned());
        }
        if ctx == QUIT_ITEM
            && let Some(game) = between(text, "Quit ", "")
        {
            return self.fmt("app.quit", "Quit %@", &[Str(game)]);
        }
        if ctx == REMOVE_AMIIBO
            && let Some(name) = between(text, "Remove ", "")
        {
            return self.fmt("amiibo.remove", "Remove %@", &[Str(name)]);
        }
        if ctx == FOUND_ITEM
            && let Some((file, parent)) = text.split_once(" — ")
        {
            return self.fmt("cheats.foundItem", "%@ (%@)", &[Str(file), Str(parent)]);
        }
        if let Some(key) = exact_key(text, ctx) {
            return self.get(key, text).to_owned();
        }
        if ctx == POPUP
            && text.starts_with("Player ")
            && text.encode_utf16().count() > 9
            && let Ok(raw) = CString::new(text)
        {
            let (mut number, mut used) = (0i32, 0i32);
            let matched = unsafe {
                sscanf(
                    raw.as_ptr(),
                    c"Player %d: %n".as_ptr(),
                    &mut number,
                    &mut used,
                )
            };
            if matched == 1
                && used > 0
                && let Some(name) = text.get(used as usize..)
            {
                return self.fmt(
                    "controllers.playerDevice",
                    "Player %d: %@",
                    &[Num(number), Str(name)],
                );
            }
        }
        if let Some(section) = between(text, "— ", " —") {
            return self.fmt("cheats.sectionFormat", "[%@]", &[Str(section)]);
        }
        if let Some(raw) = between(text, "Cheats for ", " (another version of the game)") {
            return self.fmt(
                "cheats.otherBuildMenu",
                "Cheats for %@ (another version of the game)",
                &[Str(&self.build(raw))],
            );
        }
        if let Some(row) = self.system_row(text)
            && row != text
        {
            return row;
        }
        if let Some(raw) = between(text, "No cheats for ", "") {
            return self.fmt(
                "cheats.noneForBuild",
                "No cheats for %@",
                &[Str(&self.build(raw))],
            );
        }
        if let Some(cmd) = text.strip_prefix("Copied (run it in the nxnative folder): ") {
            return self.fmt(
                "cheats.copiedCommand",
                "Copied (run it in the nxnative folder): %@",
                &[Str(cmd)],
            );
        }
        if let Some(name) = between(text, "Is “", "” for this version of the game?") {
            return self.fmt(
                "cheats.askBuildTitle",
                "Is “%@” for this version of the game?",
                &[Str(name)],
            );
        }
        if let Some(raw) = between(
            text,
            "Its name does not say which build it is for. It will be used as the cheats of ",
            ".",
        ) {
            return self.fmt(
                "cheats.askBuildInfo",
                "Its name does not say which build it is for. It will be used as the cheats of %@.",
                &[Str(&self.build(raw))],
            );
        }
        if let Some(dest) = between(text, "Replace ", "?") {
            return self.fmt("cheats.replaceTitle", "Replace %@?", &[Str(dest)]);
        }
        if let Some(rest) = between(text, "The current one is kept as ", ".bak is replaced).")
            && let Some((old, new)) = rest.split_once(".bak (an older ")
            && !old.is_empty()
        {
            return self.fmt(
                "cheats.replaceInfo",
                "The current one is kept as %@.bak (an older %@.bak is replaced).",
                &[Str(old), Str(new)],
            );
        }
        self.value_tip(text)
            .or_else(|| self.header(text))
            .unwrap_or_else(|| text.to_owned())
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_mac_l10n_translate_text(text: Id, ctx: i32) -> Id {
    if !nonempty(text) {
        return text;
    }
    ns(&catalog().text(&read(text), ctx))
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_mac_l10n_translate_cheat_title(text: Id) -> Id {
    if !nonempty(text) {
        return text;
    }
    ns(&catalog().title(&read(text)))
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_mac_l10n_translate_cheat_tooltip(text: Id) -> Id {
    if !nonempty(text) {
        return text;
    }
    ns(&catalog().cheat_tip(&read(text)))
}

/// The caller filled the explicitly provided rows. Preserve those rows and
/// the reserved eighth buffer byte-for-byte, including any trailing bytes.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_mac_l10n_apply_hq_texts(
    env: Text,
    out: *mut [c_char; 256],
    game: Text,
) {
    if out.is_null() {
        return;
    }
    let cat = catalog();
    let title = cat.fmt("homeQuit.title", "Quit %@?", &[Str(&c_text(game))]);
    let defaults = [
        cat.get("homeQuit.hold", "Keep holding to quit"),
        &title,
        cat.get("homeQuit.note", "Unsaved progress will be lost."),
        cat.get("homeQuit.quit", "Quit"),
        cat.get("homeQuit.cancel", "Cancel"),
        cat.get("homeQuit.resume", "Resume"),
        cat.get("homeQuit.backToConsole", "Back to console mode"),
    ];
    let raw = if env.is_null() {
        &[][..]
    } else {
        unsafe { CStr::from_ptr(env) }.to_bytes()
    };
    let mut lines = raw.split(|&byte| byte == b'\n');
    for (i, default) in defaults.into_iter().enumerate() {
        let line = lines.next().unwrap_or_default();
        if line.is_empty() || line == b"\r" {
            let bytes = default
                .as_bytes()
                .split(|&b| b == 0)
                .next()
                .unwrap_or_default();
            let len = bytes.len().min(255);
            unsafe {
                let row = out.add(i).cast::<u8>();
                copy_nonoverlapping(bytes.as_ptr(), row, len);
                row.add(len).write(0);
            }
        }
    }
}

// AppKit stamps use the same process-wide selector slots and [generation,
// localized title] pairs as other menu producers in the host.
const RETAIN_NONATOMIC: usize = 1;
impl Catalog {
    fn stamped(&self, owner: Id, slot: Id, value: Id) -> bool {
        unsafe {
            let stamp = objc_getAssociatedObject(owner, slot);
            if !kind(stamp, c"NSArray") || send!(stamp, c"count"; usize) != 2 {
                return false;
            }
            let generation = send!(stamp, c"objectAtIndex:", usize => 0; Id);
            let previous = send!(stamp, c"objectAtIndex:", usize => 1; Id);
            send!(generation, c"unsignedLongLongValue"; u64) == self.generation
                && send!(previous, c"isEqualToString:", Id => value; bool)
        }
    }
    fn mark(&self, owner: Id, slot: Id, value: Id) {
        if value.is_null() {
            return;
        }
        unsafe {
            let copy = Owned(send!(value, c"copy"; Id));
            let generation = send!(class(c"NSNumber"), c"numberWithUnsignedLongLong:", u64 => self.generation; Id);
            let pair = [generation, copy.0];
            let stamp = send!(class(c"NSArray"), c"arrayWithObjects:count:", *const Id => pair.as_ptr(), usize => 2; Id);
            objc_setAssociatedObject(owner, slot, stamp, RETAIN_NONATOMIC);
        }
    }

    fn localize(
        &self,
        owner: Id,
        slot: &CStr,
        get: impl Fn() -> Id,
        set: impl Fn(Id),
        translate: impl FnOnce(&str) -> String,
    ) -> bool {
        let current = get();
        if !nonempty(current) {
            return false;
        }
        let slot = sel(slot);
        if self.stamped(owner, slot, current) {
            return false;
        }
        let raw = read(current);
        let result = translate(&raw);
        if result != raw {
            set(ns(&result));
        }
        self.mark(owner, slot, get());
        true
    }
    fn menu(&self, menu: Id, ctx: i32) {
        if menu.is_null() {
            return;
        }
        unsafe {
            let hdr_slot = sel(c"_dmMacL10nHdrTag");
            let title = send!(menu, c"title"; Id);
            let hdr = ctx == HDR_MENU
                || send!(title, c"isEqualToString:", Id => string(c"HDR"); bool)
                || !objc_getAssociatedObject(menu, hdr_slot).is_null();
            if hdr {
                let yes = send!(class(c"NSNumber"), c"numberWithBool:", bool => true; Id);
                objc_setAssociatedObject(menu, hdr_slot, yes, RETAIN_NONATOMIC);
            }
            self.localize(
                menu,
                c"_dmMacL10nMenuTitle",
                || send!(menu, c"title"; Id),
                |s| send!(menu, c"setTitle:", Id => s; ()),
                |v| self.text(v, MENU),
            );
            for item in elements(send!(menu, c"itemArray"; Id)) {
                if send!(item, c"isSeparatorItem"; bool) {
                    continue;
                }
                let action = send!(item, c"action"; Id);
                let row = if action == sel(c"terminate:") {
                    QUIT_ITEM
                } else if action == sel(c"removeAmiibo:") {
                    REMOVE_AMIIBO
                } else if action == sel(c"importFound:") {
                    FOUND_ITEM
                } else if action == sel(c"toggleCheat:") || nonempty(send!(item, c"toolTip"; Id)) {
                    CHEAT_ROW
                } else if hdr {
                    HDR_MENU
                } else {
                    ctx
                };
                self.localize(
                    item,
                    c"_dmMacL10nItemTitle",
                    || send!(item, c"title"; Id),
                    |s| send!(item, c"setTitle:", Id => s; ()),
                    |v| self.text(v, row),
                );
                self.localize(
                    item,
                    c"_dmMacL10nItemTip",
                    || send!(item, c"toolTip"; Id),
                    |s| send!(item, c"setToolTip:", Id => s; ()),
                    |v| self.cheat_tip(v),
                );
                if send!(item, c"hasSubmenu"; bool) {
                    self.menu(
                        send!(item, c"submenu"; Id),
                        if hdr { HDR_MENU } else { MENU },
                    );
                }
            }
        }
    }
    fn button(&self, view: Id, rows: bool) -> bool {
        unsafe {
            let action = send!(view, c"action"; Id);
            let clicked = action == sel(c"cheatClicked:");
            let cheat = clicked && nonempty(send!(view, c"toolTip"; Id));
            let bordered = send!(view, c"isBordered"; bool);
            self.localize(
                view,
                c"_dmMacL10nViewVal",
                || send!(view, c"title"; Id),
                |s| send!(view, c"setTitle:", Id => s; ()),
                |v| {
                    if cheat && !bordered {
                        self.title(v)
                    } else if !rows
                        || (clicked && bordered && v == "Apply")
                        || (action == sel(c"copyCompile:") && v == "Copy Command")
                    {
                        self.text(v, VIEW)
                    } else {
                        v.to_owned()
                    }
                },
            );
            let image = send!(view, c"image"; Id);
            if !image.is_null() && (!rows || action == sel(c"infoClicked:")) {
                self.localize(
                    view,
                    c"_dmMacL10nViewAcc",
                    || send!(image, c"accessibilityDescription"; Id),
                    |s| send!(image, c"setAccessibilityDescription:", Id => s; ()),
                    |v| self.text(v, VIEW),
                );
            }
            cheat
        }
    }
    fn field(&self, view: Id, rows: bool) -> bool {
        unsafe {
            let editable = send!(view, c"isEditable"; bool);
            let once = !editable && rows && nonempty(send!(view, c"toolTip"; Id));
            if !editable
                && self.localize(
                    view,
                    c"_dmMacL10nViewVal",
                    || send!(view, c"stringValue"; Id),
                    |s| send!(view, c"setStringValue:", Id => s; ()),
                    |v| {
                        if once {
                            self.title(v)
                        } else {
                            self.text(v, if rows { CHEAT_SYS_ROW } else { VIEW })
                        }
                    },
                )
                && send!(view, c"maximumNumberOfLines"; isize) == 1
            {
                const TRUNCATE_TAIL: usize = 4;
                send!(view, c"setLineBreakMode:", usize => TRUNCATE_TAIL; ());
            }
            if !rows {
                self.localize(
                    view,
                    c"_dmMacL10nViewPh",
                    || send!(view, c"placeholderString"; Id),
                    |s| send!(view, c"setPlaceholderString:", Id => s; ()),
                    |v| self.text(v, VIEW),
                );
            }
            once
        }
    }
    fn view(&self, view: Id, rows: bool) {
        if view.is_null() {
            return;
        }
        unsafe {
            let cheat = if kind(view, c"NSPopUpButton") {
                self.menu(send!(view, c"menu"; Id), POPUP);
                send!(view, c"synchronizeTitleAndSelectedItem"; ());
                false
            } else if kind(view, c"NSButton") {
                self.button(view, rows)
            } else if kind(view, c"NSTextField") {
                self.field(view, rows)
            } else {
                false
            };
            self.localize(
                view,
                c"_dmMacL10nViewTip",
                || send!(view, c"toolTip"; Id),
                |s| send!(view, c"setToolTip:", Id => s; ()),
                |v| {
                    if cheat {
                        self.cheat_tip(v)
                    } else {
                        self.control_tip(v)
                    }
                },
            );
            let children = send!(view, c"subviews"; Id);
            for sub in elements(children) {
                self.view(sub, rows);
            }
            // Detached stack views and scroll documents may not be direct
            // children. Visit each once, including duplicate stack entries.
            if kind(view, c"NSStackView") {
                let seen = send!(class(c"NSMutableSet"), c"setWithArray:", Id => children; Id);
                for sub in elements(send!(view, c"views"; Id)) {
                    if !send!(seen, c"containsObject:", Id => sub; bool) {
                        send!(seen, c"addObject:", Id => sub; ());
                        self.view(sub, rows);
                    }
                }
            }
            if kind(view, c"NSScrollView") {
                let doc = send!(view, c"documentView"; Id);
                if !doc.is_null() && !send!(children, c"containsObject:", Id => doc; bool) {
                    self.view(doc, rows);
                }
            }
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_mac_l10n_apply(menu: Id) {
    if !menu.is_null() {
        catalog().menu(menu, MENU);
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_mac_l10n_apply_view(view: Id) {
    if !view.is_null() {
        catalog().view(view, false);
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_mac_l10n_apply_cheats_rows(view: Id) {
    if !view.is_null() {
        catalog().view(view, true);
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_mac_l10n_apply_window(window: Id) {
    if window.is_null() {
        return;
    }
    let cat = catalog();
    unsafe {
        cat.localize(
            window,
            c"_dmMacL10nWinTitle",
            || send!(window, c"title"; Id),
            |s| send!(window, c"setTitle:", Id => s; ()),
            |v| cat.text(v, WINDOW),
        );
        cat.view(send!(window, c"contentView"; Id), false);
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_mac_l10n_apply_alert(alert: Id) {
    if alert.is_null() {
        return;
    }
    let cat = catalog();
    unsafe {
        let title = send!(alert, c"messageText"; Id);
        if nonempty(title) {
            send!(alert, c"setMessageText:", Id => ns(&cat.text(&read(title), ALERT)); ());
        }
        let info = send!(alert, c"informativeText"; Id);
        if nonempty(info) {
            send!(alert, c"setInformativeText:", Id => ns(&cat.text(&read(info), ALERT)); ());
        }
        let buttons = send!(alert, c"buttons"; Id);
        if send!(buttons, c"count"; usize) == 0 {
            send!(alert, c"addButtonWithTitle:", Id => ns(cat.get("amiibo.ok", "OK")); Id);
        } else {
            for button in elements(buttons) {
                let title = send!(button, c"title"; Id);
                if nonempty(title) {
                    send!(button, c"setTitle:", Id => ns(&cat.text(&read(title), ALERT)); ());
                }
            }
        }
    }
}
