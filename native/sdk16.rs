// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! SDK system services. The host owns shared font mappings and one virtual
//! NFC reader. Event bindings, unlike guest addresses, identify a lifetime.
use crate::{
    control_path::control_path,
    force::{Entry, service},
    profile::Game,
};
use std::{
    ffi::{CStr, CString, OsStr, c_char, c_void},
    fs::{self, DirBuilder, File},
    io::{Read, Write},
    mem::{MaybeUninit, offset_of},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, FileExt},
        io::IntoRawFd,
    },
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{
        Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
};

type Ptr = *mut c_void;
type Arg = *const c_void;
type Text = *const c_char;

#[repr(C)]
struct Module {
    name: [c_char; 16],
    _dir: MaybeUninit<usize>,
    base: usize,
    _image: MaybeUninit<[u8; 2288]>,
    build: [c_char; 33],
    _other: MaybeUninit<[u8; 263]>,
}
const _: () = {
    assert!(size_of::<Module>() == 2616);
    assert!(offset_of!(Module, base) == 24);
    assert!(offset_of!(Module, build) == 2320);
};

unsafe extern "C" {
    static mut g_mod: *const Module;
    static mut g_nmod: i32;
    // Set once by host preload, before guest callbacks run.
    static mut g_t0_ns: u64;
    fn dm_game_cur() -> *const Game;
    fn dm_log(fmt: Text, ...);
    fn dm_game_imports(prefix: Text) -> i32;
    fn dm_sdk_major() -> i32;
    fn dm_applet_enter(name: Text);
    fn dm_applet_leave();
    fn now_ns() -> u64;
    fn gmtime_r(time: *const i64, out: Ptr) -> Ptr;
    fn time(out: *mut i64) -> i64;
    fn localtime_r(time: *const i64, out: Ptr) -> Ptr;
    fn hle_signal_system_event(event: Ptr);
    fn hle_bind_system_event(event: Ptr, auto: i32);
    fn hle_system_event_binding(event: Ptr) -> u64;
    fn hle_signal_system_event_binding(id: u64) -> i32;
    fn guest_sym(symbol: Text) -> Ptr;
    fn mmap(base: Ptr, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> Ptr;
    fn munmap(base: Ptr, len: usize) -> i32;
    fn close(fd: i32) -> i32;
}
fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(|e| e.into_inner())
}

extern "C" fn ignore_int(_: i32) {}
extern "C" fn ignore_ptr(_: Ptr) {}
extern "C" fn ignore_buffer(_: Ptr, _: usize) {}
extern "C" fn noop() {}
extern "C" fn zero() -> u32 {
    0
}

fn version() -> [u8; 16] {
    let mut value = [0; 16];
    if let Ok(f) = File::open(control_path())
        && matches!(f.read_at(&mut value, 0x3060), Ok(16))
        && value[0] != 0
    {
        let end = value.iter().position(|&c| c == 0).unwrap_or(15);
        value[end..].fill(0);
        return value;
    }
    let mut version = c"1.0.0";
    // SAFETY: The loader publishes stable module names and build IDs. Only
    // access those fields, never borrow the mutable rest of the module.
    unsafe {
        let game = &*dm_game_cur();
        for i in 0..g_nmod {
            let m = g_mod.add(i as usize);
            if CStr::from_ptr((&raw const (*m).name).cast()) != c"main" {
                continue;
            }
            let id = CStr::from_ptr((&raw const (*m).build).cast());
            for pair in game.versions.iter().take(game.nversions as usize) {
                if !pair.key.is_null() && CStr::from_ptr(pair.key) == id && !pair.val.is_null() {
                    version = CStr::from_ptr(pair.val);
                }
            }
        }
    }
    let len = version.to_bytes().len().min(15);
    value.fill(0);
    value[..len].copy_from_slice(&version.to_bytes()[..len]);
    value
}
unsafe extern "C" fn display_version(out: *mut c_char) {
    unsafe { out.cast::<[u8; 16]>().write(version()) }
}
unsafe extern "C" fn get_volume(system: *mut f32, app: *mut f32) {
    unsafe {
        system.write_unaligned(1.);
        app.write_unaligned(1.)
    }
}
extern "C" fn set_volume(_: f32, _: f32) {}
extern "C" fn active_time() -> i64 {
    unsafe { now_ns().wrapping_sub(g_t0_ns) as i64 }
}

// Darwin arm64 tm. The calendar return value is packed into x0.
#[repr(C)]
#[derive(Default)]
struct Tm {
    second: i32,
    minute: i32,
    hour: i32,
    day: i32,
    month: i32,
    year: i32,
    weekday: i32,
    yearday: i32,
    dst: i32,
    offset: i64,
    zone: Text,
}
impl Tm {
    fn date(&self) -> [u8; 4] {
        let [lo, hi] = (self.year.wrapping_add(1900) as u16).to_le_bytes();
        [lo, hi, (self.month + 1) as u8, self.day as u8]
    }
}
unsafe extern "C" fn calendar(t: *const i64) -> u64 {
    let mut tm = Tm::default();
    let t = unsafe { t.read_unaligned() };
    unsafe { gmtime_r(&t, (&raw mut tm).cast()) };
    let [a, b, c, d] = tm.date();
    u64::from_le_bytes([
        a,
        b,
        c,
        d,
        tm.hour as u8,
        tm.minute as u8,
        tm.second as u8,
        0,
    ])
}
fn today() -> [u8; 4] {
    let mut tm = Tm::default();
    unsafe { localtime_r(&time(null_mut()), (&raw mut tm).cast()) };
    tm.date()
}

#[repr(C, align(16))]
struct Event([u8; 256]);
static mut NETWORK_EVENT: Event = Event([0; 256]);
extern "C" fn clock_init(_: Ptr, _: i32) -> u32 {
    0
}
extern "C" fn clock_event(_: Ptr) -> Ptr {
    let event = (&raw mut NETWORK_EVENT).cast();
    unsafe { hle_signal_system_event(event) };
    event
}
extern "C" fn clock_start(task: Ptr) -> u32 {
    clock_event(task);
    0
}
extern "C" fn clock_result(_: Ptr) -> u32 {
    0x2a2
}

// The guest may decode in place. Use a private mapping with an eight-byte
// decoded BFTTF header. Missing types alias the standard mapping.
const FILES: [&str; 6] = [
    "standard.ttf",
    "chinese_simplified.ttf",
    "chinese_simplified_ext.ttf",
    "chinese_traditional.ttf",
    "korean.ttf",
    "nintendo_ext.ttf",
];
#[derive(Clone, Copy, Default)]
struct Font {
    base: usize,
    len: usize,
}
static FONTS: Mutex<[Option<Font>; 6]> = Mutex::new([None; 6]);
fn font_map(path: &OsStr, label: &str) -> Option<Font> {
    let mut file = File::open(path).ok()?;
    let size = usize::try_from(file.metadata().ok()?.len()).ok()?;
    let len = size.checked_add(8).filter(|&n| n <= isize::MAX as usize)?;
    let p = unsafe { mmap(null_mut(), len, 3, 0x1002, -1, 0) };
    if p.addr() == usize::MAX {
        unsafe {
            dm_log(
                c"[dm] [RED] shared font memory allocation failed (%zu bytes)".as_ptr(),
                len,
            )
        };
        return None;
    }
    // SAFETY: No guest can see this mapping until initialization succeeds.
    let bytes = unsafe { std::slice::from_raw_parts_mut(p.cast::<u8>(), len) };
    let mut got = 0;
    while got < size {
        let n = file.read(&mut bytes[8 + got..]).unwrap_or(0);
        if n == 0 {
            unsafe {
                dm_log(
                    c"[dm] [RED] shared font read short: %.*s (%zu / %zu bytes)".as_ptr(),
                    path.len() as i32,
                    path.as_bytes().as_ptr(),
                    got,
                    size,
                );
                munmap(p, len);
            }
            return None;
        }
        got += n;
    }
    bytes[..4].copy_from_slice(&0x1802_9a7fu32.to_le_bytes());
    bytes[4..8].copy_from_slice(&((size as u32) ^ 0x4962_1806).to_be_bytes());
    unsafe {
        dm_log(
            c"[dm] shared font (%.*s): %.*s (%zu bytes, BFTTF 'decrypted' header + TTF as is)"
                .as_ptr(),
            label.len() as i32,
            label.as_ptr(),
            path.len() as i32,
            path.as_bytes().as_ptr(),
            size,
        )
    };
    Some(Font {
        base: p as usize,
        len,
    })
}
fn open_font(kind: usize) -> Option<Font> {
    let name = FILES[kind];
    let source = std::env::var_os(if kind == 5 {
        "DM_SHARED_FONT_EXT"
    } else {
        "DM_SHARED_FONT"
    })
    .filter(|p| !p.is_empty());
    let found = if let Some(path) = source {
        if kind != 0 && kind != 5 {
            return None;
        }
        font_map(&path, name)
    } else {
        std::env::var_os("DM_FONT_DIR")
            .filter(|d| !d.is_empty())
            .and_then(|mut d| {
                d.push("/");
                d.push(name);
                font_map(OsStr::from_bytes(&d.as_bytes()[..d.len().min(1023)]), name)
            })
    };
    if found.is_some() {
        return found;
    }
    if kind == 5 {
        unsafe {
            dm_log(c"[dm] [YELLOW] Nintendo extended shared font missing (dm/tools/make_shared_fonts.py makes nintendo_ext.ttf): button icons will be drawn as '?'".as_ptr())
        }
    }
    if kind != 0 {
        return None;
    }
    let fallback = font_map(
        OsStr::new("/System/Library/Fonts/Supplemental/Arial Unicode.ttf"),
        "fallback",
    );
    unsafe {
        dm_log(if fallback.is_some(){
            c"[dm] [YELLOW] no standard.ttf in DM_FONT_DIR: the shared fonts are macOS's Arial Unicode as it is, which some games' font engines cannot load (dm/tools/make_shared_fonts.py makes the set)"
        }else{c"[dm] [RED] cannot open the standard shared font (DM_FONT_DIR with dm/tools/make_shared_fonts.py's fonts, or DM_SHARED_FONT naming a TTF)"}.as_ptr())
    }
    fallback
}
fn font(kind: i32) -> Font {
    let mut fonts = lock(&FONTS);
    let default = *fonts[0].get_or_insert_with(|| open_font(0).unwrap_or_default());
    if !(1..6).contains(&kind) {
        return default;
    }
    *fonts[kind as usize].get_or_insert_with(|| open_font(kind as usize).unwrap_or(default))
}
fn skip() -> usize {
    static SKIP: OnceLock<usize> = OnceLock::new();
    *SKIP.get_or_init(|| unsafe {
        let raw = (*dm_game_cur()).shared_font_ttf;
        let label = |ttf| {
            if ttf {
                c"the TTF itself"
            } else {
                c"BFTTF header + TTF"
            }
        };
        let ttf = if raw >= 0 {
            dm_log(
                c"[dm] shared font: %s (game profile shared_font)".as_ptr(),
                label(raw != 0).as_ptr(),
            );
            raw != 0
        } else {
            let sdk = dm_sdk_major();
            let decode =
                dm_game_imports(c"_ZN2nn6fontll24ScalableFontEngineHelper6Decode".as_ptr()) != 0;
            let ttf = (0..=10).contains(&sdk) || !decode;
            dm_log(
                c"[dm] shared font: %s (SDK %d, main %s ScalableFontEngineHelper::Decode)".as_ptr(),
                label(ttf).as_ptr(),
                sdk,
                if decode {
                    c"imports"
                } else {
                    c"does not import"
                }
                .as_ptr(),
            );
            ttf
        };
        if ttf { 8 } else { 0 }
    })
}
type Load = unsafe extern "C" fn(Ptr, *mut c_char, Arg, u32, u32) -> u32;
unsafe extern "C" fn load_font(
    this: Ptr,
    name: *mut c_char,
    data: Arg,
    index: u32,
    capacity: u32,
) -> u32 {
    static LOAD: OnceLock<Load> = OnceLock::new();
    let load = LOAD.get_or_init(|| unsafe {
        let p = guest_sym(c"_ZN2nn6fontll18ScalableFontEngine8LoadFontEPcPKvjj".as_ptr());
        if p.is_null() {
            dm_log(c"[dm] FATAL ScalableFontEngine::LoadFont not found in the guest".as_ptr());
            std::process::abort();
        }
        std::mem::transmute::<Ptr, Load>(p)
    });
    // Only a known allocation base has a header, even if unrelated data
    // starts with the marker. Leave the lock before calling into the SDK.
    let owned = !data.is_null() && lock(&FONTS).iter().flatten().any(|f| f.base == data.addr());
    unsafe {
        load(
            this,
            name,
            if owned { data.byte_add(8) } else { data },
            index,
            capacity,
        )
    }
}
extern "C" fn loaded(t: i32) -> i32 {
    i32::from(font(t).base != 0)
}
extern "C" fn address(t: i32) -> Arg {
    let f = font(t);
    if f.base == 0 {
        null()
    } else {
        (f.base + skip()) as Arg
    }
}
extern "C" fn font_size(t: i32) -> usize {
    let f = font(t);
    if f.base == 0 { 0 } else { f.len - skip() }
}

// Both result records are 24 bytes with a zero-padded leading type.
// SharedFontData uses a u32, BuiltInFontData uses the low byte only.
#[repr(C)]
struct FontData {
    kind: u64,
    address: Arg,
    len: usize,
}
impl Font {
    fn record(self, t: u8, offset: usize) -> FontData {
        FontData {
            kind: t.into(),
            address: (self.base + offset) as Arg,
            len: self.len - offset,
        }
    }
}
unsafe extern "C" fn shared_fonts(count: *mut i32, out: *mut FontData, max: i32, _: u64) -> u32 {
    let mut n = 0;
    for t in 0..6 {
        let f = font(t);
        if f.base != 0 {
            if n < max {
                unsafe { out.add(n as usize).write_unaligned(f.record(t as u8, 8)) }
            }
            n += 1;
        }
    }
    unsafe { count.write_unaligned(n) };
    u32::from(n != 0)
}
unsafe extern "C" fn builtin(out: *mut FontData, t: i32, _: u32) -> u32 {
    let f = font(t);
    if f.base == 0 {
        return 0;
    }
    unsafe { out.write_unaligned(f.record(t as u8, skip())) };
    1
}
unsafe fn font_set(
    count: *mut i32,
    out: *mut FontData,
    types: *const u8,
    n: i32,
    ounce: bool,
) -> u32 {
    let mut k = 0;
    for i in 0..n.min(if ounce { 6 } else { 7 }) {
        unsafe { k += builtin(out.add(k as usize), types.add(i as usize).read().into(), 0) as i32 }
    }
    if k != 0 || ounce {
        unsafe { count.write_unaligned(k) }
    }
    u32::from(k != 0)
}
unsafe extern "C" fn set_ounce(
    count: *mut i32,
    out: *mut FontData,
    types: *const u8,
    n: i32,
    _: u64,
    _: u32,
) -> u32 {
    unsafe { font_set(count, out, types, n, true) }
}
unsafe extern "C" fn set_nx(
    count: *mut i32,
    out: *mut FontData,
    types: *const u8,
    n: i32,
    _: u64,
    _: u32,
) -> u32 {
    unsafe { font_set(count, out, types, n, false) }
}
extern "C" fn begin_vr() -> u32 {
    unsafe { dm_log(c"[dm] pl::BeginVrMode (the host does not enter VR)".as_ptr()) };
    0xd08e
}
fn shop(edition: i32, user: bool) {
    unsafe {
        dm_applet_enter(c"shop".as_ptr());
        dm_log(
            c"[dm] ec::ShowShopApplicationInformationForUpgrade(%d%s) (cut)".as_ptr(),
            edition,
            if user { c", user" } else { c"" }.as_ptr(),
        );
        dm_applet_leave();
    }
}
extern "C" fn upgrade(edition: i32) {
    shop(edition, false)
}
extern "C" fn upgrade_user(edition: i32, _: Arg) {
    shop(edition, true)
}

// One virtual reader. Only the public identifier, counter and model fields
// are read from a scan. Per-UID application data lives in the system folder.
unsafe extern "C" {
    fn dm_system_dir(buf: *mut c_char, cap: usize) -> Text;
    fn dm_mii_default_charinfo(out: *mut [u8; 0x58]);
    fn hle_hid_connected_npad() -> u32;
    fn dispatch_get_global_queue(qos: isize, flags: usize) -> Ptr;
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_after_f(when: u64, queue: Ptr, context: Ptr, handler: unsafe extern "C" fn(Ptr));
}

const AREA_SIZE: usize = 0xd8;
const TAP_NS: u64 = 500_000_000;
const WRONG_SIZE: u32 = 115 | (68 << 9);
const WRONG_STATE: u32 = 115 | (73 << 9);
const WRITE_FAILED: u32 = 115 | (88 << 9);
const TAG_NOT_FOUND: u32 = 115 | (97 << 9);
const NO_AREA: u32 = 115 | (128 << 9);
const WRONG_ID: u32 = 115 | (152 << 9);
const AREA_EXISTS: u32 = 115 | (168 << 9);
type Handle = *const u64;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
#[repr(i32)]
enum State {
    #[default]
    Init,
    Searching,
    Found,
    Removed,
    Mounted,
}
#[derive(Default)]
struct Reader {
    state: State,
    tag: Option<Tag>,
    activate: u64,
    deactivate: u64,
    generation: u64,
}
struct Tag {
    name: CString,
    dump: [u8; 0x60],
    area: Option<Area>,
    lift: u64,
}
struct Area {
    id: u32,
    data: [u8; AREA_SIZE],
    open: bool,
    dirty: bool,
}

static NFC: AtomicBool = AtomicBool::new(false);
static NFP: AtomicBool = AtomicBool::new(false);
static ENV_SCAN: AtomicBool = AtomicBool::new(false);
static LOGGED: AtomicBool = AtomicBool::new(false);
static READER: Mutex<Reader> = Mutex::new(Reader {
    state: State::Init,
    tag: None,
    activate: 0,
    deactivate: 0,
    generation: 0,
});

impl Tag {
    fn uid(&self) -> [u8; 7] {
        let d = &self.dump;
        [d[0], d[1], d[2], d[4], d[5], d[6], d[7]]
    }
    fn path(&self) -> Option<PathBuf> {
        let mut buf = [0; 1024];
        let sys = unsafe { CStr::from_ptr(dm_system_dir(buf.as_mut_ptr(), buf.len())) }.to_bytes();
        if sys.is_empty() {
            return None;
        }
        let [a, b, c, d, e, f, g] = self.uid();
        let suffix = format!("/host/amiibo/{a:02X}{b:02X}{c:02X}{d:02X}{e:02X}{f:02X}{g:02X}.area");
        if sys.len() + suffix.len() >= 1100 {
            return None;
        }
        let mut p = OsStr::from_bytes(sys).to_owned();
        p.push(suffix);
        Some(p.into())
    }
    fn load_area(&self) -> Option<Area> {
        let mut raw = [0; 4 + AREA_SIZE];
        File::open(self.path()?).ok()?.read_exact(&mut raw).ok()?;
        Some(Area {
            id: u32::from_le_bytes(raw[..4].try_into().unwrap()),
            data: raw[4..].try_into().unwrap(),
            open: false,
            dirty: false,
        })
    }
    fn dirty(&self) -> bool {
        self.area.as_ref().is_some_and(|a| a.dirty)
    }
    fn close(&mut self) {
        if let Some(area) = &mut self.area {
            area.open = false
        }
    }
    fn save(&self, area: &Area) -> u32 {
        let Some(path) = self.path() else {
            unsafe {
                dm_log(
                    c"[dm] [RED] nfp: amiibo area path too long: kept for this run only".as_ptr(),
                )
            }
            return WRITE_FAILED;
        };
        let tmp = path.with_extension("area.tmp");
        let write = || -> std::io::Result<()> {
            DirBuilder::new()
                .recursive(true)
                .mode(0o755)
                .create(path.parent().unwrap())?;
            let mut file = File::create(&tmp)?;
            file.write_all(&area.id.to_le_bytes())?;
            file.write_all(&area.data)?;
            // A delayed error on close must not replace a valid area.
            if unsafe { close(file.into_raw_fd()) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
            fs::rename(&tmp, &path)
        };
        if let Err(error) = write() {
            let _ = fs::remove_file(&tmp);
            let p = path.as_os_str().as_bytes();
            let msg = error.to_string();
            unsafe {
                dm_log(
                    c"[dm] [RED] nfp: cannot write %.*s: %.*s".as_ptr(),
                    p.len() as i32,
                    p.as_ptr(),
                    msg.len() as i32,
                    msg.as_ptr(),
                )
            }
            return WRITE_FAILED;
        }
        0
    }
}

impl Reader {
    fn active(&self) -> bool {
        matches!(self.state, State::Found | State::Mounted)
    }
    fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }
    fn lift(&mut self, timed: bool) -> u64 {
        if let Some(tag) = self.tag.take() {
            self.invalidate();
            unsafe {
                dm_log(
                    c"[dm] nfp: amiibo %s taken off the reader%s".as_ptr(),
                    tag.name.as_ptr(),
                    if timed { c": tap finished" } else { c"" }.as_ptr(),
                )
            }
            if self.active() {
                self.state = State::Removed;
                return self.deactivate;
            }
        }
        0
    }
    fn expire(&mut self) -> u64 {
        if self
            .tag
            .as_ref()
            .is_some_and(|t| !t.dirty() && t.lift != 0 && unsafe { now_ns() } >= t.lift)
        {
            self.lift(true)
        } else {
            0
        }
    }
    fn arm(&mut self) {
        self.invalidate();
        self.tag.as_mut().unwrap().lift = unsafe { now_ns() }.wrapping_add(TAP_NS);
        // The callback receives just a generation number, never a borrowed
        // tag. A scan, restart or removal invalidates older callbacks.
        unsafe {
            dispatch_after_f(
                dispatch_time(0, (TAP_NS + 1_000_000) as i64),
                dispatch_get_global_queue(0x11, 0),
                self.generation as Ptr,
                tap_timer,
            )
        }
    }
    fn detect(&mut self) -> u64 {
        if let Some(tag) = &self.tag {
            self.state = State::Found;
            unsafe {
                dm_log(
                    c"[dm] nfp: amiibo %s found by the game".as_ptr(),
                    tag.name.as_ptr(),
                )
            }
            self.activate
        } else {
            0
        }
    }
    fn stop(&mut self) {
        if self.active() {
            self.tag = None
        }
        self.state = State::Init;
        self.invalidate();
        if let Some(t) = &mut self.tag {
            t.lift = 0;
            t.close();
            if let Some(a) = &mut t.area {
                a.dirty = false
            }
        }
    }
}

// Signal after unlocking. The guest's event hooks may re-enter the reader.
fn signal(binding: u64) {
    if binding != 0 {
        unsafe { hle_signal_system_event_binding(binding) };
    }
}
extern "C" fn tap_timer(ctx: Ptr) {
    let mut reader = lock(&READER);
    if reader.generation == ctx.addr() as u64 {
        let ev = reader.expire();
        drop(reader);
        signal(ev);
    }
}
fn no_tag(op: &CStr) -> u32 {
    if !LOGGED.swap(true, SeqCst) {
        unsafe {
            dm_log(c"[dm] nfp: %s and other operations that need an amiibo tag → no tag found (none is on the reader)".as_ptr(),op.as_ptr())
        }
    }
    TAG_NOT_FOUND
}
fn with_reader(op: &CStr, mounted: bool, call: impl FnOnce(&mut Reader) -> u32) -> u32 {
    let mut reader = lock(&READER);
    let ev = reader.expire();
    if !reader.active() {
        drop(reader);
        signal(ev);
        return no_tag(op);
    }
    if mounted && reader.state != State::Mounted {
        return WRONG_STATE;
    }
    call(&mut reader)
}
fn with_tag(op: &CStr, mounted: bool, call: impl FnOnce(&mut Tag) -> u32) -> u32 {
    with_reader(op, mounted, |r| call(r.tag.as_mut().unwrap()))
}

fn scan_file(path: &CStr) -> Option<Tag> {
    let path = Path::new(OsStr::from_bytes(path.to_bytes()));
    let mut file = File::open(path).ok()?;
    let mut dump = [0; 0x60];
    file.read_exact(&mut dump).ok()?;
    if !(520..=4096).contains(&file.metadata().ok()?.len())
        || dump[12..16] != [0xf1, 0x10, 0xff, 0xee]
        || dump[0x5b] != 2
    {
        return None;
    }
    let base = path.file_name()?.as_bytes();
    let base = &base[..base.len().min(127)];
    let name = &base[..base.iter().rposition(|&b| b == b'.').unwrap_or(base.len())];
    Some(Tag {
        name: CString::new(name).ok()?,
        dump,
        area: None,
        lift: 0,
    })
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_amiibo_scan(path: Text) -> i32 {
    if path.is_null() || unsafe { *path } == 0 {
        return 0;
    }
    let Some(mut tag) = scan_file(unsafe { CStr::from_ptr(path) }) else {
        unsafe {
            dm_log(c"[dm] [RED] nfp: %s is not an amiibo dump (a raw NTAG215 image of 520 to 572 bytes)".as_ptr(),path)
        }
        return 0;
    };
    let mut reader = lock(&READER);
    let off = reader.expire();
    if reader.active() {
        unsafe {
            dm_log(c"[dm] nfp: %s ignored: %s is still active on the reader (remove it or wait for the game to finish)".as_ptr(),path,reader.tag.as_ref().unwrap().name.as_ptr())
        }
        return -1;
    }
    tag.area = tag.load_area();
    let model = &tag.dump[0x54..];
    unsafe {
        dm_log(
            c"[dm] nfp: amiibo %s on the reader (model %08x %08x%s)".as_ptr(),
            tag.name.as_ptr(),
            u32::from_be_bytes(model[..4].try_into().unwrap()),
            u32::from_be_bytes(model[4..8].try_into().unwrap()),
            if tag.area.is_some() {
                c", with a saved application area"
            } else {
                c""
            }
            .as_ptr(),
        )
    }
    reader.invalidate();
    reader.tag = Some(tag);
    let on = if matches!(reader.state, State::Searching | State::Removed) {
        reader.detect()
    } else {
        0
    };
    drop(reader);
    signal(off);
    signal(on);
    1
}
#[unsafe(no_mangle)]
extern "C" fn dm_amiibo_remove() {
    let off = lock(&READER).lift(false);
    signal(off);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_amiibo_name(out: *mut c_char, cap: usize) -> i32 {
    let mut reader = lock(&READER);
    let ev = reader.expire();
    let have = reader.tag.is_some();
    if !out.is_null() && cap != 0 {
        let name = reader.tag.as_ref().map_or(&[][..], |t| t.name.as_bytes());
        let n = (cap - 1).min(name.len());
        unsafe {
            out.cast::<u8>().copy_from_nonoverlapping(name.as_ptr(), n);
            out.add(n).write(0)
        }
    }
    drop(reader);
    signal(ev);
    have.into()
}
fn scan_env() {
    if let Some(path) = std::env::var_os("DM_AMIIBO").filter(|p| !p.is_empty())
        && !ENV_SCAN.swap(true, SeqCst)
        && let Ok(path) = CString::new(path.as_bytes())
    {
        unsafe { dm_amiibo_scan(path.as_ptr()) };
    }
}
extern "C" fn nfc_init() {
    NFC.store(true, SeqCst);
    unsafe {
        dm_log(c"[dm] nfc::Initialize: no physical NFC reader (virtual amiibo via menu, DM_AMIIBO, or DM_CTL)".as_ptr())
    }
}
extern "C" fn nfc_fini() {
    NFC.store(false, SeqCst)
}
extern "C" fn nfc_state() -> i32 {
    NFC.load(SeqCst).into()
}
extern "C" fn enabled() -> u32 {
    scan_env();
    unsafe { dm_amiibo_name(null_mut(), 0) as u32 }
}
extern "C" fn nfp_init() {
    NFP.store(true, SeqCst);
    unsafe {
        dm_log(c"[dm] nfp::Initialize: one NFC device, which finds a scanned amiibo file".as_ptr())
    }
    scan_env()
}
extern "C" fn nfp_fini() {
    NFP.store(false, SeqCst);
    let mut reader = lock(&READER);
    reader.stop();
    reader.activate = 0;
    reader.deactivate = 0;
}
extern "C" fn lib_state() -> i32 {
    NFP.load(SeqCst).into()
}
unsafe extern "C" fn attach_available(event: Ptr) {
    unsafe { hle_bind_system_event(event, 0) }
}
unsafe fn attach(event: Ptr, on: bool) -> u32 {
    unsafe { hle_bind_system_event(event, 0) }
    let id = unsafe { hle_system_event_binding(event) };
    let mut reader = lock(&READER);
    let fire = if on {
        reader.activate = id;
        reader.active()
    } else {
        reader.deactivate = id;
        reader.state == State::Removed
    };
    drop(reader);
    if fire {
        signal(id)
    }
    0
}
unsafe extern "C" fn activate(event: Ptr, _: Handle) -> u32 {
    unsafe { attach(event, true) }
}
unsafe extern "C" fn deactivate(event: Ptr, _: Handle) -> u32 {
    unsafe { attach(event, false) }
}
unsafe extern "C" fn list(out: *mut u64, n: *mut i32, max: i32) -> u32 {
    unsafe {
        n.write_unaligned(0);
        if max > 0 {
            out.write_unaligned(0x4e46_5030);
            n.write_unaligned(1)
        }
    }
    0
}
unsafe extern "C" fn npad(out: *mut u32, _: Handle) -> u32 {
    unsafe { out.write_unaligned(hle_hid_connected_npad()) }
    0
}
extern "C" fn start(_: Handle) -> u32 {
    let mut reader = lock(&READER);
    reader.invalidate();
    reader.state = State::Searching;
    if let Some(t) = &mut reader.tag {
        t.close();
        t.lift = 0;
    }
    let ev = reader.detect();
    drop(reader);
    signal(ev);
    0
}
extern "C" fn stop(_: Handle) -> u32 {
    lock(&READER).stop();
    0
}
extern "C" fn state(_: Handle) -> i32 {
    let mut reader = lock(&READER);
    let ev = reader.expire();
    let state = reader.state;
    drop(reader);
    signal(ev);
    state as i32
}
extern "C" fn mount(_: Handle, _: i32, _: i32) -> u32 {
    with_reader(c"Mount", false, |r| {
        if r.state != State::Found {
            return WRONG_STATE;
        }
        if r.tag.as_ref().unwrap().lift == 0 {
            r.arm()
        }
        r.state = State::Mounted;
        r.tag.as_mut().unwrap().close();
        0
    })
}
extern "C" fn mount_short(h: Handle, model: i32) -> u32 {
    mount(h, model, 0)
}
extern "C" fn unmount(_: Handle) -> u32 {
    let mut ev = 0;
    let result = with_reader(c"Unmount", true, |r| {
        let t = r.tag.as_mut().unwrap();
        if t.dirty() {
            t.area = t.load_area()
        }
        t.close();
        r.state = State::Found;
        ev = r.expire();
        0
    });
    signal(ev);
    result
}
unsafe extern "C" fn tag_info(out: *mut u8, _: Handle) -> u32 {
    with_tag(c"GetTagInfo", false, |t| {
        let mut data = [0u8; 0x58];
        data[..7].copy_from_slice(&t.uid());
        data[10] = 7;
        data[0x20] = 1;
        data[0x24] = 2;
        unsafe { out.copy_from_nonoverlapping(data.as_ptr(), data.len()) }
        0
    })
}
unsafe extern "C" fn model_info(out: *mut u8, _: Handle) -> u32 {
    with_tag(c"GetModelInfo", true, |t| {
        let m = &t.dump[0x54..];
        let mut data = [0u8; 0x40];
        data[..7].copy_from_slice(&[m[0], m[1], m[2], m[6], m[5], m[4], m[3]]);
        unsafe { out.copy_from_nonoverlapping(data.as_ptr(), data.len()) }
        0
    })
}
unsafe extern "C" fn common_info(out: *mut u8, _: Handle) -> u32 {
    with_tag(c"GetCommonInfo", true, |t| {
        let mut data = [0u8; 0x40];
        data[..4].copy_from_slice(&today());
        data[4] = t.dump[0x12];
        data[5] = t.dump[0x11];
        data[8] = AREA_SIZE as u8;
        unsafe { out.copy_from_nonoverlapping(data.as_ptr(), data.len()) }
        0
    })
}
unsafe extern "C" fn register_info(out: *mut u8, _: Handle) -> u32 {
    with_tag(c"GetRegisterInfo", true, |_| {
        let mut data = [0u8; 0x100];
        unsafe { dm_mii_default_charinfo(data.as_mut_ptr().cast()) }
        data[0x58..0x5c].copy_from_slice(&today());
        data[0x5c..0x64].copy_from_slice(b"NX2Apple");
        unsafe { out.copy_from_nonoverlapping(data.as_ptr(), data.len()) }
        0
    })
}
extern "C" fn flush(_: Handle) -> u32 {
    with_reader(c"Flush", true, |r| {
        let t = r.tag.as_mut().unwrap();
        if t.dirty() {
            if t.save(t.area.as_ref().unwrap()) != 0 {
                return WRITE_FAILED;
            }
            t.area.as_mut().unwrap().dirty = false;
            if t.lift != 0 && unsafe { now_ns() } >= t.lift {
                r.arm()
            }
        }
        0
    })
}
extern "C" fn open_area(_: Handle, id: u32) -> u32 {
    with_tag(c"OpenApplicationArea", true, |t| {
        let (rc, desc) = if let Some(area) = &mut t.area {
            area.open = area.id == id;
            if area.open {
                (0, c"opened")
            } else {
                (WRONG_ID, c"another game's")
            }
        } else {
            (
                NO_AREA,
                c"none yet (a dump's own is encrypted, the host starts each amiibo empty)",
            )
        };
        unsafe {
            dm_log(
                c"[dm] nfp: OpenApplicationArea(%#x) on %s → %s".as_ptr(),
                id,
                t.name.as_ptr(),
                desc.as_ptr(),
            )
        }
        rc
    })
}
unsafe extern "C" fn get_area(buf: Ptr, n: *mut u64, _: Handle, size: u64) -> u32 {
    if !n.is_null() {
        unsafe { n.write_unaligned(0) }
    }
    with_tag(c"GetApplicationArea", true, |t| {
        let Some(area) = t.area.as_ref().filter(|a| a.open) else {
            return NO_AREA;
        };
        if !buf.is_null() {
            let size = (size as usize).min(AREA_SIZE);
            unsafe {
                buf.cast::<u8>()
                    .copy_from_nonoverlapping(area.data.as_ptr(), size);
                if !n.is_null() {
                    n.write_unaligned(size as u64)
                }
            }
        }
        0
    })
}
unsafe fn area_data(buf: Arg, size: u64) -> Option<[u8; AREA_SIZE]> {
    if size > AREA_SIZE as u64 || size != 0 && buf.is_null() {
        return None;
    }
    let mut data = [0; AREA_SIZE];
    if size != 0 {
        unsafe {
            data.as_mut_ptr()
                .copy_from_nonoverlapping(buf.cast(), size as usize)
        }
    }
    Some(data)
}
unsafe extern "C" fn set_area(_: Handle, buf: Arg, size: u64) -> u32 {
    with_tag(c"SetApplicationArea", true, |t| {
        let Some(area) = t.area.as_mut().filter(|a| a.open) else {
            return NO_AREA;
        };
        let Some(data) = (unsafe { area_data(buf, size) }) else {
            return WRONG_SIZE;
        };
        area.data = data;
        area.dirty = true;
        0
    })
}
unsafe fn create(info: *const u8, again: bool) -> u32 {
    let op = if again {
        c"RecreateApplicationArea"
    } else {
        c"CreateApplicationArea"
    };
    with_tag(op, true, |t| {
        if info.is_null() {
            return WRONG_SIZE;
        }
        if t.area.is_some() && !again {
            return AREA_EXISTS;
        }
        let (id, buf, size) = unsafe {
            (
                info.cast::<u32>().read_unaligned(),
                info.add(8).cast::<Arg>().read_unaligned(),
                info.add(16).cast::<u64>().read_unaligned(),
            )
        };
        let Some(data) = (unsafe { area_data(buf, size) }) else {
            return WRONG_SIZE;
        };
        // Keep any pending edits intact until the file replacement succeeds.
        let area = Area {
            id,
            data,
            open: false,
            dirty: false,
        };
        if t.save(&area) != 0 {
            return WRITE_FAILED;
        }
        t.area = Some(area);
        unsafe {
            dm_log(
                c"[dm] nfp: %s(%#x) on %s: %llu bytes".as_ptr(),
                op.as_ptr(),
                id,
                t.name.as_ptr(),
                size,
            )
        }
        0
    })
}
unsafe extern "C" fn create_area(_: Handle, info: *const u8) -> u32 {
    unsafe { create(info, false) }
}
unsafe extern "C" fn recreate(_: Handle, info: *const u8) -> u32 {
    unsafe { create(info, true) }
}
unsafe extern "C" fn get_ext(_: Ptr, n: *mut u64, _: Handle, _: u64) -> u32 {
    if !n.is_null() {
        unsafe { n.write_unaligned(0) }
    }
    with_tag(c"GetExtendedApplicationArea", true, |_| NO_AREA)
}
extern "C" fn set_ext(_: Handle, _: Arg, _: u64) -> u32 {
    with_tag(c"SetExtendedApplicationArea", true, |_| NO_AREA)
}
extern "C" fn ext_info(_: Ptr, _: Handle) -> u32 {
    with_tag(c"GetExtendedApplicationAreaInfo", true, |_| NO_AREA)
}
extern "C" fn restore(_: Handle) -> u32 {
    with_tag(c"Restore", false, |_| 0)
}
extern "C" fn restorer(_: *mut u64, _: Arg, _: Arg) -> u32 {
    no_tag(c"StartRestorer")
}
extern "C" fn eraser(_: *mut u64, _: Arg, _: Arg) -> u32 {
    no_tag(c"StartGameDataEraser")
}
unsafe extern "C" fn nickname(_: *mut u64, changed: *mut u8, _: Ptr, _: Arg, _: Arg) -> u32 {
    if !changed.is_null() {
        unsafe { changed.write(0) }
    }
    no_tag(c"StartNicknameAndOwnerSettings")
}
unsafe extern "C" fn nickname_old(
    h: *mut u64,
    changed: *mut u8,
    reg: Ptr,
    p: Arg,
    tag: Arg,
    _: Arg,
) -> u32 {
    unsafe { nickname(h, changed, reg, p, tag) }
}

#[unsafe(no_mangle)]
extern "C" fn dm_sdk16_teardown() {
    {
        let mut fonts = lock(&FONTS);
        let base = fonts[0].unwrap_or_default().base;
        for (i, slot) in fonts.iter_mut().enumerate().rev() {
            if let Some(f) = slot.take()
                && f.base != 0
                && (i == 0 || f.base != base)
            {
                unsafe { munmap(f.base as Ptr, f.len) };
            }
        }
    }
    NFC.store(false, SeqCst);
    NFP.store(false, SeqCst);
    ENV_SCAN.store(false, SeqCst);
    LOGGED.store(false, SeqCst);
    let mut reader = lock(&READER);
    // A pending dispatch callback from this run must not match a new tag.
    *reader = Reader {
        generation: reader.generation.wrapping_add(1),
        ..Reader::default()
    };
}

// VI. At most one worker per binding. A new event at the same guest
// address must never inherit a tick from a destroyed event.
const PERIOD: u64 = 1_000_000_000 / 60;
static STOP: AtomicBool = AtomicBool::new(false);
static WORKERS: Mutex<Vec<u64>> = Mutex::new(Vec::new());

unsafe extern "C" {
    fn dm_host_helper_qos(qos: u32);
    fn mtl_link_wait_vsync(seen: *mut u64, timeout: u64) -> i32;
    fn nvn_vsync_hz() -> i32;
    fn getenv(name: Text) -> *mut c_char;
    fn atof(value: Text) -> f64;
    fn pthread_create(
        thread: *mut Ptr,
        attr: Arg,
        start: unsafe extern "C" fn(Ptr) -> Ptr,
        arg: Ptr,
    ) -> i32;
    fn pthread_detach(thread: Ptr) -> i32;
    fn nanosleep(duration: *const [i64; 2], left: *mut [i64; 2]) -> i32;
    fn dm_backtrace(fp: u64);
    fn dm_bigstack_caller(lr: Ptr) -> Ptr;
    fn module_of(address: Arg) -> Ptr;
}
#[unsafe(no_mangle)]
extern "C" fn dm_vsync_stop_all() {
    STOP.store(true, SeqCst)
}
fn sleep_until(deadline: u64) {
    // Converge in 3/4 steps to allow for Darwin nanosleep coalescing.
    for _ in 0..16 {
        let left = deadline.saturating_sub(unsafe { now_ns() });
        if left <= 20_000 {
            return;
        }
        let nanos = if left < 100_000 {
            left
        } else {
            left - left / 4
        };
        let ts = [
            (nanos / 1_000_000_000) as i64,
            (nanos % 1_000_000_000) as i64,
        ];
        unsafe { nanosleep(&ts, null_mut()) };
    }
}
unsafe extern "C" fn vsync_worker(arg: Ptr) -> Ptr {
    // SAFETY: pthread_create transfers this allocation to the worker. The
    // guest address is for diagnostics only and may already be invalid.
    let (event, id) = unsafe { *Box::from_raw(arg.cast::<(Ptr, u64)>()) };
    unsafe { dm_host_helper_qos(0x21) };
    let env = unsafe { getenv(c"DM_VSYNC_HZ".as_ptr()) };
    let hz = if env.is_null() {
        60.
    } else {
        unsafe { atof(env) }
    };
    let mut period = if hz <= 0. { PERIOD } else { (1e9 / hz) as u64 };
    let mut next = unsafe { now_ns() }.wrapping_add(period);
    let mut seen = 0;
    loop {
        if env.is_null() {
            period = if unsafe { nvn_vsync_hz() } == 120 {
                1_000_000_000 / 120
            } else {
                PERIOD
            }
        }
        let linked =
            env.is_null() && unsafe { mtl_link_wait_vsync(&mut seen, period.max(PERIOD) * 2) } != 0;
        if !linked {
            sleep_until(next)
        }
        if STOP.load(SeqCst) || unsafe { hle_signal_system_event_binding(id) } == 0 {
            break;
        }
        let after = unsafe { now_ns() };
        next = next.wrapping_add(period);
        if linked || after >= next {
            next = after.wrapping_add(period)
        }
    }
    lock(&WORKERS).retain(|&binding| binding != id);
    if !STOP.load(SeqCst) {
        unsafe {
            dm_log(
                c"[dm] vi: vsync event %p destroyed by the game, its thread ends".as_ptr(),
                event,
            )
        }
    }
    null_mut()
}
unsafe extern "C" fn vsync(event: Ptr, _: Ptr) -> u32 {
    unsafe { hle_bind_system_event(event, 1) }
    let id = unsafe { hle_system_event_binding(event) };
    let mut workers = lock(&WORKERS);
    let running = workers.contains(&id);
    if !running {
        workers.push(id);
        let mut thread = null_mut();
        let arg = Box::into_raw(Box::new((event, id)));
        unsafe {
            if pthread_create(&mut thread, null(), vsync_worker, arg.cast()) != 0 {
                dm_log(c"[dm] FATAL cannot start the vsync thread".as_ptr());
                std::process::abort()
            }
            pthread_detach(thread);
        }
    }
    drop(workers);
    unsafe {
        dm_log(
            c"[dm] vi::GetDisplayVsyncEvent: %p signalled by the host at 60 Hz%s".as_ptr(),
            event,
            if running {
                c" (its thread already runs)"
            } else {
                c""
            }
            .as_ptr(),
        )
    }
    0
}
unsafe extern "C" fn indirect(size: *mut usize, align: *mut usize, w: i32, h: i32) -> u32 {
    let len = w.max(0) as usize * h.max(0) as usize * 4;
    unsafe {
        size.write_unaligned((len + 4095) & !4095);
        align.write_unaligned(4096)
    }
    0
}

// Diagnostics. Save the entry LR before a Rust prologue can overwrite it.
// The frame record matches the one dm_backtrace receives from an HLE hook.
unsafe extern "C" fn put(_: Arg, s: Text, mut n: usize) {
    while n != 0 && matches!(unsafe { *s.add(n - 1) }, 0 | 10) {
        n -= 1
    }
    if n != 0 {
        unsafe { dm_log(c"[dm] [game] %.*s".as_ptr(), n as i32, s) }
    }
}
unsafe extern "C" fn abort_impl(result: *const u32, lr: Ptr, fp: u64) -> ! {
    unsafe {
        let res = if result.is_null() {
            0
        } else {
            result.read_unaligned()
        };
        let pc = dm_bigstack_caller(lr);
        let m = module_of(pc).cast::<Module>();
        let (name, base) = if m.is_null() {
            (c"?".as_ptr(), 0)
        } else {
            ((&raw const (*m).name).cast(), (*m).base)
        };
        dm_log(
            c"[dm] game called nn::diag abort: Result %#x, call site %s+%#llx".as_ptr(),
            res,
            name,
            pc.addr().wrapping_sub(base),
        );
        dm_backtrace(fp);
        dm_log(c"[dm] FATAL game aborted".as_ptr());
        std::process::abort()
    }
}
#[unsafe(naked)]
unsafe extern "C" fn abort_empty() {
    core::arch::naked_asm!("mov x0, xzr","b {f}",f=sym abort_result)
}
#[unsafe(naked)]
unsafe extern "C" fn abort_result(_: *const u32) {
    core::arch::naked_asm!("stp x29, x30, [sp, #-16]!","mov x29, sp","mov x1, x30","mov x2, x29","b {f}",f=sym abort_impl)
}
extern "C" fn abort_message(function: Text, expression: Text, file: Text, line: i32, fmt: Text) {
    let text = |s: Text| if s.is_null() { c"?".as_ptr() } else { s };
    unsafe {
        dm_log(
            c"[dm] [diag] abort at %s: %s (%s:%d) message format %s".as_ptr(),
            text(function),
            text(expression),
            text(file),
            line,
            text(fmt),
        )
    }
}
#[unsafe(naked)]
unsafe extern "C" fn verbose_abort(
    _: Text,
    _: Text,
    _: Text,
    _: i32,
    _: Arg,
    _: Arg,
    _: Text,
    _: Ptr,
) {
    // Pass the format verbatim. The guest va_list has a different layout.
    core::arch::naked_asm!(
        "stp x29, x30, [sp, #-32]!", "mov x29, sp", "str x4, [sp, #16]",
        "mov x4, x6", "bl {message}", "ldr x0, [sp, #16]",
        "ldr x1, [sp, #8]", "mov x2, x29", "b {fail}",
        message=sym abort_message, fail=sym abort_impl)
}
extern "C" fn backtrace(_: *mut u64, _: i32) -> i32 {
    0
}
unsafe extern "C" fn symbol_name(out: *mut c_char, n: usize, _: u64) -> u64 {
    if !out.is_null() && n != 0 {
        unsafe { out.write(0) }
    }
    0
}

// Settings preserves both spellings in the enumerated list. Only equality
// accepts the equivalent region and script identifiers.
const CODES: [&[u8]; 20] = [
    b"ja", b"en-US", b"fr", b"de", b"it", b"es", b"zh-CN", b"ko", b"nl", b"pt", b"ru", b"zh-TW",
    b"en-GB", b"fr-CA", b"es-419", b"zh-Hans", b"zh-Hant", b"pt-BR", b"pl", b"th",
];
unsafe extern "C" fn lang_eq(lang: *const i32, code: Text) -> u32 {
    let lang = unsafe { lang.read_unaligned() };
    let Some(expected) = CODES.get(lang as usize) else {
        return 0;
    };
    let mut parsed = [0; 8];
    for (i, byte) in parsed.iter_mut().enumerate() {
        *byte = unsafe { code.add(i).read() } as u8;
        if *byte == 0 {
            let other = match lang {
                6 => 15,
                15 => 6,
                11 => 16,
                16 => 11,
                _ => lang as usize,
            };
            return u32::from(&parsed[..i] == *expected || &parsed[..i] == CODES[other]);
        }
    }
    0
}
unsafe extern "C" fn lang_eq_rev(code: Text, lang: *const i32) -> u32 {
    unsafe { lang_eq(lang, code) }
}
extern "C" fn make_lang(lang: i32) -> u64 {
    let mut data = [0; 8];
    if let Some(code) = CODES.get(lang as usize) {
        data[..code.len()].copy_from_slice(code)
    }
    u64::from_le_bytes(data)
}
extern "C" fn lang_count() -> i32 {
    if (0..4).contains(&unsafe { dm_sdk_major() }) {
        15
    } else {
        18
    }
}
unsafe extern "C" fn available(out: *mut c_char, count: i32) -> i32 {
    let n = count.clamp(0, lang_count());
    for i in 0..n {
        unsafe {
            out.cast::<u64>()
                .add(i as usize)
                .write_unaligned(make_lang(i))
        }
    }
    n
}

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
static feo_sdk16_services:[Entry;80]=[
    service!(c"_ZN2nn2oe15SetCpuBoostModeENS0_12CpuBoostModeE", c"CPU boost mode; the host does not scale clocks", ignore_int(i32)),
    service!(c"_ZN2nn2oe17GetDisplayVersionEPNS0_14DisplayVersionE", c"display version (from control.nacp, else the main build ID)", display_version(*mut c_char)),
    service!(c"_ZN2nn2oe24GetExpectedVolumeBalanceEPfS1_", c"system / application volume balance; the host always reports 1:1", get_volume(*mut f32, *mut f32)),
    service!(c"_ZN2nn2oe24SetExpectedVolumeBalanceEff", c"volume balance; the host ignores it", set_volume(f32, f32)),
    service!(c"_ZN2nn2oe25GetProgramTotalActiveTimeEv", c"total active time → time since the host started", active_time() -> i64),
    service!(c"_ZN2nn4time19ToCalendarTimeInUtcERKNS0_9PosixTimeE", c"absolute seconds → UTC calendar (host gmtime_r)", calendar(*const i64) -> u64),
    service!(c"_ZN2nn4time8FinalizeEv", c"pairs with Initialize; the host has no session", zero() -> u32),
    service!(c"_ZN2nn4time39AsyncEnsureNetworkClockAvailabilityTaskC1Ev", c"network clock task constructor; the host opens no session", ignore_ptr(Ptr)),
    service!(c"_ZN2nn4time39AsyncEnsureNetworkClockAvailabilityTaskD1Ev", c"network clock task destructor; no session to close", ignore_ptr(Ptr)),
    service!(c"_ZN2nn4time39AsyncEnsureNetworkClockAvailabilityTask10InitializeENS_2os14EventClearModeE", c"network clock task init (offline)", clock_init(Ptr, i32) -> u32),
    service!(c"_ZN2nn4time39AsyncEnsureNetworkClockAvailabilityTask9StartTaskEv", c"network clock task start: finishes at once with failure", clock_start(Ptr) -> u32),
    service!(c"_ZN2nn4time39AsyncEnsureNetworkClockAvailabilityTask14GetFinishEventEv", c"network clock task finish event: already signalled", clock_event(Ptr) -> Ptr),
    service!(c"_ZN2nn4time39AsyncEnsureNetworkClockAvailabilityTask9GetResultEv", c"network clock task result: offline, failure", clock_result(Ptr) -> u32),
    service!(c"_ZN2nn6fontll18ScalableFontEngine8LoadFontEPcPKvjj", c"shared font BFTTF allocation base → TTF payload; parsing and errors stay in the SDK", load_font(Ptr, *mut c_char, Arg, u32, u32) -> u32),
    service!(c"_ZN2nn2pl22GetSharedFontLoadStateENS0_14SharedFontTypeE", c"shared font load state: loaded (1)", loaded(i32) -> i32),
    service!(c"_ZN2nn2pl20GetSharedFontAddressENS0_14SharedFontTypeE", c"shared font address → BFTTF header (archive shared_font ttf: the TTF itself)", address(i32) -> Arg),
    service!(c"_ZN2nn2pl17RequestLoadNxFontEPvm", c"load the shared fonts into the game's buffer; the stand-in fonts need none of it", ignore_buffer(Ptr, usize)),
    service!(c"_ZN2nn2pl17GetSharedFontSizeENS0_14SharedFontTypeE", c"shared font size → 8-byte header + stand-in font file size (archive shared_font ttf: without the header)", font_size(i32) -> usize),
    service!(c"_ZN2nn2pl13GetSharedFontEPiPNS0_14SharedFontDataEiNS_8settings12LanguageCodeE", c"every shared font: the stand-in TTFs (past the BFTTF header), types 0-5 in order", shared_fonts(*mut i32, *mut FontData, i32, u64) -> u32),
    service!(c"_ZN2nn2pl18GetBuiltInFontDataEPNS0_17BuiltInFontDataNxENS0_17BuiltInFontTypeNxEb", c"one built-in font (Switch 1 type): the stand-in TTFs", builtin(*mut FontData, i32, u32) -> u32),
    service!(c"_ZN2nn2pl18GetBuiltInFontDataEPNS0_20BuiltInFontDataOunceENS0_20BuiltInFontTypeOunceEb", c"one built-in font (Switch 2 type): the stand-in TTFs", builtin(*mut FontData, i32, u32) -> u32),
    service!(c"_ZN2nn2pl21GetBuiltInFontDataSetEPiPNS0_20BuiltInFontDataOunceEPKNS0_20BuiltInFontTypeOunceEiNS_8settings12LanguageCodeEb", c"built-in fonts by a list of types (Switch 2 types, at most 6): the stand-in TTFs", set_ounce(*mut i32, *mut FontData, *const u8, i32, u64, u32) -> u32),
    service!(c"_ZN2nn2pl21GetBuiltInFontDataSetEPiPNS0_17BuiltInFontDataNxEPKNS0_17BuiltInFontTypeNxEiNS_8settings12LanguageCodeEb", c"built-in fonts by a list of types (Switch 1 types, at most 7): the stand-in TTFs", set_nx(*mut i32, *mut FontData, *const u8, i32, u64, u32) -> u32),
    service!(c"_ZN2nn2pl16IsRunningOnOunceEv", c"running on Switch 2: no", zero() -> u32),
    service!(c"_ZN2nn2pl21RequestSharedFontLoadENS0_14SharedFontTypeE", c"request shared font load; the stand-in font is always available, no-op", ignore_int(i32)),
    service!(c"_ZN2nn2pl8IsVrModeEv", c"VR mode: no", zero() -> u32),
    service!(c"_ZN2nn2pl11BeginVrModeEv", c"enter VR mode (through am); the host does not: stereo vision not permitted", begin_vr() -> u32),
    service!(c"_ZN2nn2pl9EndVrModeEv", c"leave VR mode (through am)", noop()),
    service!(c"_ZN2nn2ec40ShowShopApplicationInformationForUpgradeENS0_14UpgradeEditionE", c"shop upgrade page, out of scope; no-op", upgrade(i32)),
    service!(c"_ZN2nn2ec40ShowShopApplicationInformationForUpgradeENS0_14UpgradeEditionERKNS_7account10UserHandleE", c"shop upgrade page (given user), out of scope; no-op", upgrade_user(i32, Arg)),
    service!(c"_ZN2nn3nfc10InitializeEv", c"NFC library init; the host has no physical NFC reader", nfc_init()),
    service!(c"_ZN2nn3nfc8FinalizeEv", c"NFC library finalize; no service session to close", nfc_fini()),
    service!(c"_ZN2nn3nfc8GetStateEv", c"NFC library state: uninitialized (0) / initialized (1)", nfc_state() -> i32),
    service!(c"_ZN2nn3nfc12IsNfcEnabledEv", c"NFC switched on or off (returns bool): on when a virtual amiibo is on the reader, else off", enabled() -> u32),
    service!(c"_ZN2nn3nfp10InitializeEv", c"amiibo library init; the host has one NFC device, which finds the amiibo file the player scans", nfp_init()),
    service!(c"_ZN2nn3nfp37InitializeWithExtendedApplicationAreaEv", c"amiibo library init with the extended application area; the same device", nfp_init()),
    service!(c"_ZN2nn3nfp29AttachAvailabilityChangeEventEPNS_2os15SystemEventTypeE", c"NFC availability change event; bound to a kernel event, never signalled", attach_available(Ptr)),
    service!(c"_ZN2nn3nfp11ListDevicesEPNS0_12DeviceHandleEPii", c"NFC device list: one device", list(*mut u64, *mut i32, i32) -> u32),
    service!(c"_ZN2nn3nfp9GetNpadIdEPjRKNS0_12DeviceHandleE", c"controller the NFC device is on: the one connected now", npad(*mut u32, Handle) -> u32),
    service!(c"_ZN2nn3nfp14StartDetectionERKNS0_12DeviceHandleE", c"start tag detection: finds the scanned amiibo, if one is on the reader", start(Handle) -> u32),
    service!(c"_ZN2nn3nfp13StopDetectionERKNS0_12DeviceHandleE", c"stop tag detection", stop(Handle) -> u32),
    service!(c"_ZN2nn3nfp14GetDeviceStateERKNS0_12DeviceHandleE", c"device state: initialized / searching / tag found / removed / mounted", state(Handle) -> i32),
    service!(c"_ZN2nn3nfp10GetTagInfoEPNS0_7TagInfoERKNS0_12DeviceHandleE", c"tag info: the dump's UID, an NFC-A type 2 tag", tag_info(*mut u8, Handle) -> u32),
    service!(c"_ZN2nn3nfp12GetModelInfoEPNS0_9ModelInfoERKNS0_12DeviceHandleE", c"model info: the dump's model block", model_info(*mut u8, Handle) -> u32),
    service!(c"_ZN2nn3nfp5MountERKNS0_12DeviceHandleENS0_9ModelTypeENS0_11MountTargetE", c"mount the scanned amiibo", mount(Handle, i32, i32) -> u32),
    service!(c"_ZN2nn3nfp19AttachActivateEventEPNS_2os15SystemEventTypeERKNS0_12DeviceHandleE", c"tag placed event: signalled when a scanned amiibo is found", activate(Ptr, Handle) -> u32),
    service!(c"_ZN2nn3nfp21AttachDeactivateEventEPNS_2os15SystemEventTypeERKNS0_12DeviceHandleE", c"tag removed event: signalled when the amiibo is taken away", deactivate(Ptr, Handle) -> u32),
    service!(c"_ZN2nn3nfp5MountERKNS0_12DeviceHandleENS0_9ModelTypeE", c"mount the scanned amiibo (two arguments)", mount_short(Handle, i32) -> u32),
    service!(c"_ZN2nn3nfp7UnmountERKNS0_12DeviceHandleE", c"unmount the amiibo: it stays on the reader, unflushed area writes are dropped", unmount(Handle) -> u32),
    service!(c"_ZN2nn3nfp13GetCommonInfoEPNS0_10CommonInfoERKNS0_12DeviceHandleE", c"common info: the dump's write counter, today's date", common_info(*mut u8, Handle) -> u32),
    service!(c"_ZN2nn3nfp15GetRegisterInfoEPNS0_12RegisterInfoERKNS0_12DeviceHandleE", c"register info: the default Mii as the owner (the dump's own is encrypted)", register_info(*mut u8, Handle) -> u32),
    service!(c"_ZN2nn3nfp8GetStateEv", c"amiibo library state: uninitialized (0) / initialized (1)", lib_state() -> i32),
    service!(c"_ZN2nn3nfp8FinalizeEv", c"amiibo library finalize: resets device state and event bindings", nfp_fini()),
    service!(c"_ZN2nn3nfp5FlushERKNS0_12DeviceHandleE", c"flush: the application area goes to its file", flush(Handle) -> u32),
    service!(c"_ZN2nn3nfp19OpenApplicationAreaERKNS0_12DeviceHandleEj", c"open the amiibo's application area, if a game made one with this access ID", open_area(Handle, u32) -> u32),
    service!(c"_ZN2nn3nfp18GetApplicationAreaEPvPmRKNS0_12DeviceHandleEm", c"read the application area", get_area(Ptr, *mut u64, Handle, u64) -> u32),
    service!(c"_ZN2nn3nfp18SetApplicationAreaERKNS0_12DeviceHandleEPKvm", c"write the application area (committed by Flush)", set_area(Handle, Arg, u64) -> u32),
    service!(c"_ZN2nn3nfp21CreateApplicationAreaERKNS0_12DeviceHandleERKNS0_25ApplicationAreaCreateInfoE", c"create the application area in the amiibo's file", create_area(Handle, *const u8) -> u32),
    service!(c"_ZN2nn3nfp23RecreateApplicationAreaERKNS0_12DeviceHandleERKNS0_25ApplicationAreaCreateInfoE", c"replace the application area in the amiibo's file", recreate(Handle, *const u8) -> u32),
    service!(c"_ZN2nn3nfp26GetExtendedApplicationAreaEPvPmRKNS0_12DeviceHandleEm", c"read extended application area: the host keeps none", get_ext(Ptr, *mut u64, Handle, u64) -> u32),
    service!(c"_ZN2nn3nfp26SetExtendedApplicationAreaERKNS0_12DeviceHandleEPKvm", c"write extended application area: the host keeps none", set_ext(Handle, Arg, u64) -> u32),
    service!(c"_ZN2nn3nfp30GetExtendedApplicationAreaInfoEPNS0_27ExtendedApplicationAreaInfoERKNS0_12DeviceHandleE", c"extended application area info: the host keeps none", ext_info(Ptr, Handle) -> u32),
    service!(c"_ZN2nn3nfp7RestoreERKNS0_12DeviceHandleE", c"restore tag: a dump file is never damaged", restore(Handle) -> u32),
    service!(c"_ZN2nn3nfp13StartRestorerEPNS0_12DeviceHandleERKNS0_24AmiiboSettingsStartParamERKNS0_7TagInfoE", c"amiibo restorer applet: unimplemented, no tag", restorer(*mut u64, Arg, Arg) -> u32),
    service!(c"_ZN2nn3nfp19StartGameDataEraserEPNS0_12DeviceHandleERKNS0_24AmiiboSettingsStartParamERKNS0_7TagInfoE", c"amiibo game data eraser applet: unimplemented, no tag", eraser(*mut u64, Arg, Arg) -> u32),
    service!(c"_ZN2nn3nfp29StartNicknameAndOwnerSettingsEPNS0_12DeviceHandleEPbPNS0_12RegisterInfoERKNS0_24AmiiboSettingsStartParamERKNS0_7TagInfoE", c"amiibo nickname and owner settings applet: unimplemented, no tag", nickname(*mut u64, *mut u8, Ptr, Arg, Arg) -> u32),
    service!(c"_ZN2nn3nfp29StartNicknameAndOwnerSettingsEPNS0_12DeviceHandleEPbPNS0_12RegisterInfoERKNS0_24AmiiboSettingsStartParamERKNS0_7TagInfoERKS4_", c"amiibo nickname and owner settings applet (with the old register info): unimplemented, no tag", nickname_old(*mut u64, *mut u8, Ptr, Arg, Arg, Arg) -> u32),
    service!(c"_ZN2nn2vi33GetIndirectImageMemoryRequirementEPmS1_ii", c"indirect layer image memory: RGBA8 linear, 4 KB aligned", indirect(*mut usize, *mut usize, i32, i32) -> u32),
    service!(c"_ZN2nn2vi20GetDisplayVsyncEventEPNS_2os15SystemEventTypeEPNS0_7DisplayE", c"vsync event: a host thread signals it at 60 Hz", vsync(Ptr, Ptr) -> u32),
    service!(c"_ZN2nn4diag6detail7PutImplERKNS0_11LogMetaDataEPKcm", c"game log → host log", put(Arg, Text, usize)),
    service!(c"_ZN2nn4diag6detail9AbortImplEv", c"game aborted", abort_empty()),
    service!(c"_ZN2nn4diag6detail9AbortImplEPKNS_6ResultE", c"game aborted (with Result)", abort_result(*const u32)),
    service!(c"_ZN2nn4diag12GetBacktraceEPmi", c"backtrace; the host provides none (0 frames)", backtrace(*mut u64, i32) -> i32),
    service!(c"_ZN2nn4diag6detail10VAbortImplEPKcS3_S3_iPKNS_6ResultEPKNS_2os17UserExceptionInfoES3_RSt9__va_list", c"SDK abort message", verbose_abort(Text, Text, Text, i32, Arg, Arg, Text, Ptr)),
    service!(c"_ZN2nn4diag13GetSymbolNameEPcmm", c"symbol name; the host provides none (empty string)", symbol_name(*mut c_char, usize, u64) -> u64),
    service!(c"_ZN2nn8settingseqERKNS0_8LanguageERKNS0_12LanguageCodeE", c"language enum vs. language code comparison (returns bool)", lang_eq(*const i32, Text) -> u32),
    service!(c"_ZN2nn8settingseqERKNS0_12LanguageCodeERKNS0_8LanguageE", c"language code vs. language enum comparison (returns bool)", lang_eq_rev(Text, *const i32) -> u32),
    service!(c"_ZN2nn8settings12LanguageCode4MakeENS0_8LanguageE", c"language enum → language code (8 bytes returned by value)", make_lang(i32) -> u64),
    service!(c"_ZN2nn8settings25GetAvailableLanguageCodesEPNS0_12LanguageCodeEi", c"available language codes (settings-service fallback)", available(*mut c_char, i32) -> i32),
    service!(c"_ZN2nn8settings29GetAvailableLanguageCodeCountEv", c"number of available language codes (settings-service fallback)", lang_count() -> i32),
];
