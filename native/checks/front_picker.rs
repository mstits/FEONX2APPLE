// Drive both the pinned Objective-C functions and the Rust port using the
// same synthetic inputs. The service receives only a path and returns a
// scripted status. No operation below accesses that path.
use metal_library::{Id, objc_msgSend, sel_registerName, send, string};
use std::{
    cell::Cell,
    ffi::{CStr, CString, c_char},
    ptr::null_mut,
};

#[cfg(rust)]
use front_picker::{choose, directory, open_panel};
#[cfg(reference)]
unsafe extern "C" {
    fn choose(path: Id);
    fn directory() -> Id;
    fn open_panel();
}
unsafe extern "C" {
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    fn fixture_complete(slot: i32, response: isize, kind: i32, path: Id);
    fn fixture_metadata(st: Id, mode: u16, size: i64);
}

#[cfg(rust)]
mod front {
    pub(crate) use super::ns;
    use super::{CStr, Id, fixture_window, null_mut};
    use crate::metal_library::objc_getClass;

    pub(crate) fn class(name: &CStr) -> Id {
        let name = match name.to_bytes() {
            b"NSAlert" | b"NSFileManager" | b"NSURL" | b"NSOpenPanel" | b"UTType" => c"Picker",
            b"NSArray" => name,
            _ => panic!("unexpected picker class"),
        };
        unsafe { objc_getClass(name.as_ptr()) }
    }
    pub(crate) fn win() -> Id {
        if fixture_window() {
            class(c"NSOpenPanel")
        } else {
            null_mut()
        }
    }
}

thread_local! {
    static ROUND: Cell<usize> = const { Cell::new(0) };
    static PANELS: Cell<i32> = const { Cell::new(0) };
}

fn pool(run: impl FnOnce()) {
    let pool = unsafe { objc_autoreleasePoolPush() };
    run();
    unsafe { objc_autoreleasePoolPop(pool) };
}

pub(crate) fn ns(text: &CStr) -> Id {
    unsafe { string(text) }
}

fn text(value: Id) -> String {
    if value.is_null() {
        return "<nil>".into();
    }
    unsafe {
        CStr::from_ptr(send!(value, c"UTF8String"; *const c_char))
            .to_string_lossy()
            .into_owned()
    }
}

mod mac_l10n {
    use super::*;
    #[unsafe(no_mangle)]
    pub(crate) unsafe extern "C" fn dm_mac_menu_str(key: *const c_char, fallback: Id) -> Id {
        let key = unsafe { CStr::from_ptr(key) };
        println!("label {key:?} {}", text(fallback));
        if ROUND.get() & 1 == 0 {
            ns(key)
        } else {
            fallback
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_getenv(name: *const c_char) -> *mut c_char {
    assert_eq!(unsafe { CStr::from_ptr(name) }, c"DM_SAVE");
    let save = match ROUND.get() % 9 {
        0 => return null_mut(),
        1 => c"",
        2 => c"/",
        3 => c"/save",
        4 => c"save",
        5 => c"relative/save",
        6 => c"/synthetic/café/save/",
        7 => c"/synthetic/space %/save",
        _ => c"/synthetic/日本語/save",
    };
    save.as_ptr().cast_mut()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_exists(path: Id, dir: *mut bool) -> bool {
    let kind = ROUND.get() / 9 % 4;
    unsafe { dir.write(kind & 1 != 0) };
    println!("exists {} {kind}", text(path));
    kind & 2 != 0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_lstat(path: *const c_char, st: Id) -> i32 {
    let i = ROUND.get() % 19;
    println!("metadata {:?} {i}", unsafe { CStr::from_ptr(path) });
    let (mode, size) = match i {
        0 => return -1,
        1 => (0o120777, 540), // symlink
        2 => (0o040755, 540), // directory
        3 => (0o010644, 540), // FIFO
        4 => (0o100600, -1),
        5 => (0o100600, 0),
        6 => (0o100600, 519),
        7 => (0o100600, 520),
        8 => (0o100600, 572),
        9 => (0o100600, 573),
        10 => (0o100600, 4096),
        11 => (0o100600, 4097),
        12 => (0o100600, i64::MAX),
        _ => (0o100444, 540),
    };
    unsafe { fixture_metadata(st, mode, size) };
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_access(path: *const c_char, mode: i32) -> i32 {
    assert_eq!(mode, 4);
    println!("access {:?}", unsafe { CStr::from_ptr(path) });
    if ROUND.get() % 19 == 13 { -1 } else { 0 }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_amiibo_scan(path: *const c_char) -> i32 {
    let status = [i32::MIN, -1, 0, 1, 2, i32::MAX][ROUND.get() / 19 % 6];
    println!("handoff {:?} {status}", unsafe { CStr::from_ptr(path) });
    status
}

#[unsafe(no_mangle)]
extern "C" fn fixture_bin() -> bool {
    ROUND.get() & 2 != 0
}

#[unsafe(no_mangle)]
extern "C" fn fixture_window() -> bool {
    ROUND.get() & 4 != 0
}

#[unsafe(no_mangle)]
extern "C" fn fixture_focus() {
    println!("focus");
}

#[unsafe(no_mangle)]
extern "C" fn fixture_alert(title: Id, info: Id, button: Id) {
    println!("alert {} / {} / {}", text(title), text(info), text(button));
}

#[unsafe(no_mangle)]
extern "C" fn fixture_panel(
    message: Id,
    prompt: Id,
    dir: Id,
    types: Id,
    multiple: bool,
    dirs: bool,
) -> i32 {
    assert!(!multiple && !dirs);
    let i = PANELS.get();
    PANELS.set(i + 1);
    println!(
        "panel {i} {} / {} / {} / {}",
        text(message),
        text(prompt),
        text(dir),
        text(types)
    );
    i
}

fn main() {
    for i in 0..512 {
        println!("session {i}");
        ROUND.set(i);
        PANELS.set(0);
        let path = CString::new(format!("/synthetic/é-{i} %.bin")).unwrap();
        pool(|| unsafe {
            println!("directory {}", text(directory()));
            choose(null_mut());
            choose(ns(c""));
            choose(ns(&path));
            open_panel();
            open_panel();
        });
        assert_eq!(PANELS.get(), 2);
        // The opening pool has drained. Exercise both completion orders and
        // file, non-file, missing URL, cancellation and non-OK responses.
        for slot in if i & 8 != 0 { [0, 1] } else { [1, 0] } {
            let (response, kind) = if slot == 0 {
                (1, 1)
            } else {
                [(0, 1), (-1000, 1), (1, 0), (1, 2), (1, 1)][i % 5]
            };
            let path = CString::new(format!("/synthetic/{i}/panel {slot}.bin")).unwrap();
            pool(|| unsafe { fixture_complete(slot, response, kind, ns(&path)) });
        }
    }
}
