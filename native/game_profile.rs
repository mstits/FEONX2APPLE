//! Mac runtime profile discovery, ownership and program selection.
//! Derived from nxnative game_profile.c (see LICENSE and NOTICE).
use crate::profile::{Game, parse};
use core::{
    ffi::{CStr, c_char},
    ptr,
    sync::atomic::{AtomicPtr, Ordering},
};
use std::{
    env,
    ffi::OsStr,
    fs::File,
    io::{Read, Write},
    os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

const LIMIT: usize = 16 << 20;

// Each published table owns the bytes referenced by its string fields.
// Keep earlier snapshots valid for lock-free readers through host teardown.
// A normal host session publishes once, or first defaults and then a file.
struct Snapshot {
    programs: Box<[Game]>,
    text: Vec<u8>,
}

struct Registry {
    snapshots: Vec<Snapshot>,
    replacement: *const Game,
}

// SAFETY: published file-backed records are immutable and owned by the
// registry. The host must retain any override and quiesce readers before
// reclaiming an override or calling teardown (the game_profile.h contract).
unsafe impl Send for Registry {}
static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
    snapshots: Vec::new(),
    replacement: ptr::null(),
});
static CURRENT: AtomicPtr<Game> = AtomicPtr::new(ptr::null_mut());

fn defaults() -> Game {
    // SAFETY: dm_game_t consists entirely of integers and raw pointers.
    let mut g: Game = unsafe { core::mem::zeroed() };
    g.id = c"0000000000002000".as_ptr();
    g.title_id = g.id;
    g.name = c"default".as_ptr();
    g.program_id = 0x2000;
    g.modules[0] = c"main".as_ptr();
    g.modules[1] = c"sdk".as_ptr();
    g.nmod = 2;
    g.romfs_marker = c"".as_ptr();
    g.mem_reserve = 0x1_4000_0000;
    g.mem_alias = 0x1000_0000;
    g.mem_stack = 0x0400_0000;
    g.app_pool = 0xcd50_0000;
    g.mem_used = 0x0400_0000;
    g.sys_resource = 0x0200_0000;
    g.args = c"".as_ptr();
    g.env = c"".as_ptr();
    g.launch_param = c"".as_ptr();
    g.snowdrop_large = 2048 << 20;
    g.snowdrop_512k = 512 << 20;
    g.snowdrop_64k = 1280 << 20;
    g.fps_max = 60;
    g.fps_hold = 1;
    g.ue_fps_cvar = c"t.MaxFPS".as_ptr();
    g.shared_font_ttf = -1;
    g.opmode = 1;
    g.upscaler_keys = c"".as_ptr();
    g
}

fn read(path: &Path) -> Option<Vec<u8>> {
    // Darwin O_NONBLOCK avoids waiting on a named pipe before fstat.
    let file = File::options().read(true).custom_flags(4).open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > LIMIT as u64 {
        return None;
    }
    let mut buf = Vec::with_capacity(meta.len() as usize + 1);
    file.take(meta.len() + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 != meta.len() || buf.contains(&0) {
        return None;
    }
    Some(buf)
}

fn decode(path: &Path, mut text: Vec<u8>) -> Option<Snapshot> {
    let len = text.len();
    text.push(0); // A final field need not be followed by a newline.
    let mut slots = vec![defaults(); 16];
    let count = match parse(&mut text[..len], slots.as_mut_slice().try_into().ok()?) {
        Ok(n) => n,
        Err(line) => {
            let _ = writeln!(
                std::io::stderr(),
                "[RED] game_profile: {}:{line}: invalid or incomplete program data",
                path.display()
            );
            return None;
        }
    };
    slots.truncate(count);
    Some(Snapshot {
        programs: slots.into_boxed_slice(),
        text,
    })
}

fn discover(modules: Option<&Path>) -> Option<Snapshot> {
    for key in ["DM_GAME_PROFILE", "DM_PROFILE"] {
        if let Some(value) = env::var_os(key).filter(|v| !v.is_empty()) {
            let path = Path::new(&value);
            let Some(data) = read(path) else {
                let _ = writeln!(
                    std::io::stderr(),
                    "[RED] game_profile: cannot read {key}={}",
                    path.display()
                );
                return None;
            };
            return decode(path, data);
        }
    }
    let exe = env::current_exe().ok();
    let dirs = exe
        .as_deref()
        .and_then(Path::parent)
        .into_iter()
        .flat_map(|dir| [dir.to_owned(), dir.join("dm"), dir.join("../Resources")]);
    for dir in modules.map(Path::to_owned).into_iter().chain(dirs) {
        for name in ["game_profile.tsv", "profile.tsv"] {
            let path = dir.join(name);
            if let Some(data) = read(&path) {
                return decode(&path, data);
            }
        }
    }
    None
}

// DM_PROGRAM follows atoi, including leading whitespace and a numeric prefix.
fn selected() -> i32 {
    let Some(raw) = env::var_os("DM_PROGRAM") else {
        return 0;
    };
    let bytes = raw.as_bytes().trim_ascii_start();
    let (negative, digits) = match bytes {
        [b'-', rest @ ..] => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        _ => (false, bytes),
    };
    let mut value = 0i64;
    for &b in digits.iter().take_while(|c| c.is_ascii_digit()) {
        let digit = i64::from(b - b'0');
        value = value
            .saturating_mul(10)
            .saturating_add(if negative { -digit } else { digit });
    }
    value as i32
}

impl Registry {
    fn has_profile(&self) -> bool {
        self.snapshots.last().is_some_and(|s| !s.text.is_empty())
    }
    fn needs_load(&self, retry: bool) -> bool {
        self.snapshots.is_empty() || (retry && !self.has_profile())
    }
    fn programs(&self) -> &[Game] {
        if !self.replacement.is_null() {
            // SAFETY: set_override borrows one immutable host-owned record.
            unsafe { core::slice::from_raw_parts(self.replacement, 1) }
        } else {
            self.snapshots.last().map_or(&[], |s| &s.programs)
        }
    }
    fn find(&self, n: i32) -> Option<&Game> {
        self.programs().iter().find(|g| g.program == n)
    }
    fn publish(&self) -> *const Game {
        let current = if !self.replacement.is_null() {
            self.replacement
        } else {
            self.find(selected())
                .or_else(|| self.programs().first())
                .map_or(ptr::null(), ptr::from_ref)
        };
        CURRENT.store(current.cast_mut(), Ordering::Release);
        current
    }
}

fn registry() -> MutexGuard<'static, Registry> {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

fn loaded(modules: Option<&Path>, retry: bool) -> MutexGuard<'static, Registry> {
    let mut state = registry();
    if state.needs_load(retry) {
        drop(state);
        let found = discover(modules);
        state = registry();
        if state.needs_load(retry) {
            if let Some(profile) = found {
                state.snapshots.push(profile);
            } else if state.snapshots.is_empty() {
                state.snapshots.push(Snapshot {
                    programs: Box::new([defaults()]),
                    text: Vec::new(),
                });
            }
        }
    }
    state.publish();
    state
}

unsafe fn path_arg(p: *const c_char) -> Option<PathBuf> {
    if p.is_null() {
        return None;
    }
    let bytes = unsafe { CStr::from_ptr(p) }.to_bytes();
    (!bytes.is_empty()).then(|| PathBuf::from(OsStr::from_bytes(bytes)))
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_game_default_fill(g: *mut Game) {
    if !g.is_null() {
        unsafe {
            g.write(defaults());
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_game_load_file(path: *const c_char) -> i32 {
    let Some(path) = (unsafe { path_arg(path) }) else {
        return 0;
    };
    let Some(profile) = read(&path).and_then(|text| decode(&path, text)) else {
        return 0;
    };
    let mut state = registry();
    state.snapshots.push(profile);
    state.publish();
    1
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_game_init(dir: *const c_char) -> i32 {
    let path = unsafe { path_arg(dir) };
    let state = loaded(path.as_deref(), true);
    i32::from(state.has_profile() || !state.replacement.is_null())
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn dm_game_is_loaded_from_file() -> i32 {
    i32::from(registry().has_profile())
}

/// The caller retains the record and its pointed-to data while it is in use.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_game_set_override(g: *const Game) {
    let mut state = registry();
    state.replacement = g;
    state.publish();
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn dm_game_by_program(index: i32) -> *const Game {
    loaded(None, false)
        .find(index)
        .map_or(ptr::null(), ptr::from_ref)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn dm_game_app_title_id() -> *const c_char {
    let state = loaded(None, false);
    let current = state.find(selected()).unwrap_or(&state.programs()[0]);
    for g in [state.find(0), Some(current)].into_iter().flatten() {
        if !g.title_id.is_null() && unsafe { *g.title_id != 0 } {
            return g.title_id;
        }
    }
    if current.id.is_null() {
        c"".as_ptr()
    } else {
        current.id
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn dm_game_program_count() -> i32 {
    loaded(None, false).programs().len() as i32
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn dm_game_cur() -> *const Game {
    let p = CURRENT.load(Ordering::Acquire);
    if !p.is_null() {
        return p;
    }
    let _state = loaded(None, false);
    CURRENT.load(Ordering::Acquire)
}

/// As with the C API, the host must finish using returned views before teardown.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_game_teardown() {
    let mut state = registry();
    CURRENT.store(ptr::null_mut(), Ordering::Release);
    state.replacement = ptr::null();
    state.snapshots.clear();
}
