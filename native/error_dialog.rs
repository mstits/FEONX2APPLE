// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! The error applet runs on a guarded host stack. A guest can supply two
//! bounded messages. Neither message may ever be used as a format string.
use crate::force::{Entry, service};
use std::{
    env,
    ffi::{CStr, OsString, c_char, c_void},
    fs::File,
    os::unix::{ffi::OsStringExt, fs::FileExt},
    slice,
    sync::Mutex,
};

type Arg = *const u8;
type Text = *const c_char;
const REPORTED: &CStr = c"The game reported this error.";
const FALLBACK: &str = "The game reported an error.";

unsafe extern "C" {
    fn dm_log(format: Text, ...);
    fn dm_applet_enter(name: Text);
    fn dm_applet_leave();
    fn dm_thread_native_wait(entering: i32);
    fn dm_input_hold(hold: i32);
    fn front_metal_layer() -> *mut c_void;
    fn front_message(title: Text, text: Text) -> i32;
    fn strnlen(text: Text, max: usize) -> usize;
}

#[unsafe(no_mangle)]
extern "C" fn err_code_of_result(result: u32) -> u64 {
    u64::from(2000 + (result & 0x1ff)) | (u64::from((result >> 9) & 0x1fff) << 32)
}

// Match snprintf, including byte truncation and zero-capacity outputs. The
// caller supplies cap writable bytes, which need not have been initialized.
unsafe fn put(out: *mut c_char, cap: usize, value: &str) {
    if cap != 0 && !out.is_null() {
        let n = value.len().min(cap - 1);
        unsafe {
            out.cast::<u8>().copy_from_nonoverlapping(value.as_ptr(), n);
            out.add(n).write(0);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn err_code_string(out: *mut c_char, code: u64) {
    let (category, number) = (code as u32, code >> 32);
    if (2000..=2999).contains(&category) && number <= 9999 {
        unsafe { put(out, 16, &format!("{category}-{number:04}")) }
    } else {
        unsafe { put(out, 16, "2999-9999") }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn err_utf8_valid(s: Arg, len: usize) -> i32 {
    if len == 0 {
        return 1;
    }
    if s.is_null() || len > isize::MAX as usize {
        return 0;
    }
    i32::from(str::from_utf8(unsafe { slice::from_raw_parts(s, len) }).is_ok())
}

// Resolve control.nacp like dm_control_read in hle.h, including its byte
// limit, explicit empty DM_ROMFS and the trailing slash on directory images.
fn category() -> Option<String> {
    let mut path = if let Some(path) = env::var_os("DM_CONTROL_NACP").filter(|p| !p.is_empty()) {
        path.into_vec()
    } else {
        let mut rom = env::var_os("DM_ROMFS")
            .unwrap_or_else(|| {
                let mut root = env::var_os("DM_ROOT").unwrap_or_else(|| {
                    let mut home = env::var_os("HOME").unwrap_or_default();
                    home.push("/dm-work");
                    home
                });
                root.push("/romfs");
                root
            })
            .into_vec();
        rom.truncate(1099);
        while rom.len() > 1 && rom.last() == Some(&b'/') {
            rom.pop();
        }
        rom.truncate(rom.iter().rposition(|&b| b == b'/').map_or(0, |i| i + 1));
        rom.extend_from_slice(b"control.nacp");
        rom
    };
    path.truncate(1099);
    let mut field = [0u8; 8];
    File::open(OsString::from_vec(path))
        .ok()?
        .read_exact_at(&mut field, 0x30a8)
        .ok()?;
    let value = field.split(|&b| b == 0).next()?;
    if value.is_empty() || !value.iter().all(u8::is_ascii_graphic) {
        return None;
    }
    Some(str::from_utf8(value).ok()?.to_owned())
}

unsafe fn message(arg: Arg, offset: usize) -> Option<String> {
    // Only consume initialized bytes of the 0x800-byte guest field. The
    // last byte is reserved for the terminating NUL even on malformed input.
    let ptr = unsafe { arg.add(offset) };
    let len = unsafe { strnlen(ptr.cast(), 0x7ff) };
    if len == 0 {
        return None;
    }
    match str::from_utf8(unsafe { slice::from_raw_parts(ptr, len) }) {
        Ok(s) => Some(s.to_owned()),
        Err(_) => {
            unsafe {
                dm_log(c"[dm] [RED] err: the application error's message at +%#zx is not valid UTF-8; shown without it".as_ptr(), offset);
            }
            None
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn err_app_dialog(
    arg: Arg,
    title: *mut c_char,
    title_cap: usize,
    text: *mut c_char,
    text_cap: usize,
) {
    // A version other than 2 does not guarantee any bytes after the tag.
    match unsafe { arg.as_ref() }.copied() {
        None => unsafe {
            dm_log(c"[dm] [RED] err: ShowApplicationError called with a null argument; shown without its code number and messages".as_ptr());
        },
        Some(2) => {
            // SAFETY: ApplicationErrorArg v2 is a packed 0x1014-byte record.
            let number = unsafe { arg.add(8).cast::<u32>().read_unaligned() };
            let heading = if (1..=9999).contains(&number)
                && let Some(cat) = category()
            {
                format!("Error code 2-{cat}-{number:04}")
            } else {
                format!("Error code {number}")
            };
            let dialog = unsafe { message(arg, 0x14) };
            let full = unsafe { message(arg, 0x814) };
            let body = match (dialog, full) {
                (Some(d), Some(f)) if d != f => format!("{d}\n\n{f}"),
                (Some(s), _) | (_, Some(s)) => s,
                _ => FALLBACK.to_owned(),
            };
            unsafe {
                put(title, title_cap, &heading);
                put(text, text_cap, &body);
            }
            return;
        }
        Some(version) => unsafe {
            dm_log(c"[dm] [RED] err: ApplicationErrorArg version %u, whose layout is not known: shown without its code number and messages".as_ptr(), u32::from(version));
        },
    }
    unsafe {
        put(title, title_cap, "Error");
        put(text, text_cap, FALLBACK);
    }
}

unsafe fn show(title: Text, text: Text) -> i32 {
    static SHOW: Mutex<()> = Mutex::new(());
    // Yield the guest core before waiting for another dialog to finish.
    unsafe { dm_thread_native_wait(1) };
    let lock = SHOW.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        dm_log(
            c"[dm] err: the game shows an error: %s: %s".as_ptr(),
            title,
            text,
        )
    };
    let scripted = ["DM_KEYS", "DM_CTL"]
        .iter()
        .any(|key| env::var_os(key).is_some_and(|v| !v.is_empty()));
    let mut closed = false;
    if !scripted {
        // The front end handles a missing window and returns immediately.
        let window = !unsafe { front_metal_layer() }.is_null();
        if window {
            unsafe { dm_input_hold(1) };
        }
        closed = unsafe { front_message(title, text) } > 0;
        if window {
            unsafe { dm_input_hold(0) };
        }
    }
    let status = if closed {
        c"[dm] err: the player closed the error dialog"
    } else {
        c"[dm] err: no dialog (no window or scripted input), the call returns"
    };
    unsafe { dm_log(status.as_ptr()) };
    drop(lock);
    unsafe { dm_thread_native_wait(0) };
    i32::from(closed)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn err_show_code(code: u64, text: Text) -> i32 {
    let mut title = [0u8; 32];
    let prefix = b"Error code ";
    title[..prefix.len()].copy_from_slice(prefix);
    let text = if text.is_null() {
        REPORTED.as_ptr()
    } else {
        text
    };
    unsafe {
        err_code_string(title[prefix.len()..].as_mut_ptr().cast(), code);
        show(title.as_ptr().cast(), text)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn err_show_app(arg: Arg) -> i32 {
    let mut title = [0; 64];
    let mut text = [0; 0x1002];
    unsafe {
        err_app_dialog(
            arg,
            title.as_mut_ptr(),
            title.len(),
            text.as_mut_ptr(),
            text.len(),
        );
        show(title.as_ptr(), text.as_ptr())
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn err_show_variant(arg: Arg) -> i32 {
    if arg.is_null() {
        unsafe {
            dm_log(
                c"[dm] [RED] err: ShowError called with a null ErrorResultVariant; nothing shown"
                    .as_ptr(),
            )
        };
        return 0;
    }
    // The tag determines the size of the unaligned payload at byte four.
    let code = match unsafe { arg.cast::<u32>().read_unaligned() } {
        1 => err_code_of_result(unsafe { arg.add(4).cast::<u32>().read_unaligned() }),
        2 => unsafe { arg.add(4).cast::<u64>().read_unaligned() },
        state => {
            unsafe {
                dm_log(c"[dm] [RED] err: ShowError of an ErrorResultVariant in state %u, which holds no error (the SDK aborts on it); nothing shown".as_ptr(), state)
            };
            return 0;
        }
    };
    unsafe { err_show_code(code, REPORTED.as_ptr()) }
}

// Only calls from the guest service table take applet focus. Keep the
// public C formatting and display helpers usable independently.
fn applet(action: impl FnOnce()) {
    unsafe { dm_applet_enter(c"error".as_ptr()) };
    action();
    unsafe { dm_applet_leave() };
}
extern "C" fn show_result(result: u32) {
    applet(|| unsafe {
        dm_log(
            c"[dm] err::ShowError Result=%#x (module %u, description %u)".as_ptr(),
            result,
            result & 0x1ff,
            (result >> 9) & 0x1fff,
        );
        err_show_code(err_code_of_result(result), REPORTED.as_ptr());
    });
}
extern "C" fn show_code(code: u64) {
    applet(|| unsafe {
        err_show_code(code, REPORTED.as_ptr());
    });
}
unsafe extern "C" fn show_variant(arg: Arg) {
    applet(|| unsafe {
        err_show_variant(arg);
    });
}
unsafe extern "C" fn show_application(arg: Arg) {
    applet(|| unsafe {
        err_show_app(arg);
    });
}
extern "C" fn addon_version() {
    applet(|| unsafe {
        err_show_code(
            err_code_of_result(0xcaa2),
            c"The add-on content cannot be used with this version of the game.".as_ptr(),
        );
    });
}
extern "C" fn upgrade_version() {
    applet(|| unsafe {
        dm_log(c"[dm] [RED] game asks to show an error: its upgrade add-on content is older than this program needs (pack the add-on of the same version as the game)".as_ptr());
        err_show_code(err_code_of_result(0xcca2), c"The upgrade add-on content is older than this version of the game needs. Pack the add-on of the same version as the game.".as_ptr());
    });
}
extern "C" fn app_version() {
    applet(|| unsafe {
        err_show_code(
            err_code_of_result(0xc8a2),
            c"This version of the game cannot be used.".as_ptr(),
        );
    });
}

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
static feo_error_services: [Entry; 7] = [
    service!(c"_ZN2nn3err9ShowErrorENS_6ResultE", c"error applet: a dialog with the Result's code (front_message)", show_result(u32)),
    service!(c"_ZN2nn3err9ShowErrorENS0_9ErrorCodeE", c"error applet: a dialog with the error code (front_message)", show_code(u64)),
    service!(c"_ZN2nn3err9ShowErrorERKNS0_18ErrorResultVariantE", c"error applet: a dialog with the variant's code (front_message)", show_variant(Arg)),
    service!(c"_ZN2nn3err40ShowUnacceptableAddOnContentVersionErrorEv", c"add-on content version error applet: a dialog with its code (front_message)", addon_version()),
    service!(c"_ZN2nn3err50ShowUnacceptableAddOnContentForUpgradeVersionErrorEv", c"upgrade add-on too old error applet: a dialog with its code (front_message)", upgrade_version()),
    service!(c"_ZN2nn3err39ShowUnacceptableApplicationVersionErrorEv", c"game version error applet: a dialog with its code (front_message)", app_version()),
    service!(c"_ZN2nn3err20ShowApplicationErrorERKNS0_19ApplicationErrorArgE", c"application error applet: a dialog with the game's code number and message (front_message)", show_application(Arg)),
];
