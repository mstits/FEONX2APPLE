// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Live Mac menu locks, launcher defaults and saved choices.
//! Callers borrow Foundation objects within the current autorelease pool.
//! Menu item updates run on AppKit's main thread.
use crate::{
    front::{class, ns},
    mac_l10n::{dm_mac_menu_fmt1, dm_mac_menu_str},
    metal_library::{Id, objc_msgSend, sel_registerName, send},
    profile::Game,
};
use std::ffi::{CStr, c_char, c_void};

type Cf = *const c_void;
const NIL: Id = std::ptr::null_mut();
const ENV_FILE: i32 = 1;
const LAUNCH: i32 = 2;

unsafe extern "C" {
    fn dm_game_cur() -> *const Game;
    fn CFPreferencesSetAppValue(key: Cf, value: Cf, domain: Cf);
    fn CFPreferencesAppSynchronize(domain: Cf) -> u8;
}

fn nonempty(text: Id) -> bool {
    unsafe { send!(text, c"length"; usize) != 0 }
}

fn kind(object: Id, name: &CStr) -> bool {
    unsafe { send!(object, c"isKindOfClass:", Id => class(name); bool) }
}

fn contains(list: &str, env: &CStr) -> bool {
    std::env::var_os(list).is_some_and(|v| {
        v.as_encoded_bytes()
            .split(|&b| b == b' ')
            .any(|key| key == env.to_bytes())
    })
}

// The launcher records the provenance of overrides in space-separated lists.
// A setting present in both belongs to env.txt.
pub(crate) unsafe fn setting_lock(env: &CStr) -> i32 {
    if env.is_empty() {
        0
    } else if contains("DM_ENV_FILE_KEYS", env) {
        ENV_FILE
    } else if contains("DM_ENV_LAUNCH_KEYS", env) {
        LAUNCH
    } else {
        0
    }
}

pub(crate) unsafe fn lock_subtitle(lock: i32, current_label: Id) -> Id {
    unsafe {
        match lock {
            ENV_FILE if nonempty(current_label) => dm_mac_menu_fmt1(
                c"settings.currentSetInEnvFile".as_ptr(),
                ns(c"%@, set in env.txt"),
                current_label,
            ),
            ENV_FILE => dm_mac_menu_str(c"settings.setInEnvFile".as_ptr(), ns(c"Set in env.txt")),
            LAUNCH if nonempty(current_label) => dm_mac_menu_fmt1(
                c"settings.currentSetAtLaunch".as_ptr(),
                ns(c"%@, set at launch"),
                current_label,
            ),
            LAUNCH => dm_mac_menu_str(c"settings.setAtLaunch".as_ptr(), ns(c"Set at launch")),
            _ => NIL,
        }
    }
}

pub(crate) unsafe fn set_subtitle(item: Id, subtitle: Id) {
    if item.is_null() {
        return;
    }
    unsafe {
        let setter = sel_registerName(c"setSubtitle:".as_ptr());
        if send!(item, c"respondsToSelector:", Id => setter; bool) {
            send!(item, c"setSubtitle:", Id => subtitle; ());
        } else if nonempty(subtitle) {
            send!(item, c"setToolTip:", Id => subtitle; ());
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_dm_mac_launcher_json_rows(mut path: Id) -> Id {
    unsafe {
        if !nonempty(path) {
            let bundle = send!(class(c"NSBundle"), c"mainBundle"; Id);
            let resources = send!(bundle, c"resourceURL"; Id);
            let url = send!(resources, c"URLByAppendingPathComponent:", Id => ns(c"dm/launcher.json"); Id);
            path = send!(url, c"path"; Id);
        }
        let manager = send!(class(c"NSFileManager"), c"defaultManager"; Id);
        if !nonempty(path) || !send!(manager, c"isReadableFileAtPath:", Id => path; bool) {
            return NIL;
        }
        let data = send!(class(c"NSData"), c"dataWithContentsOfFile:", Id => path; Id);
        if data.is_null() {
            return NIL;
        }
        let root = send!(class(c"NSJSONSerialization"), c"JSONObjectWithData:options:error:",
            Id => data, usize => 0, *mut Id => std::ptr::null_mut(); Id);
        if !kind(root, c"NSDictionary") {
            return NIL;
        }
        let rows = send!(root, c"objectForKey:", Id => ns(c"settings"); Id);
        if kind(rows, c"NSArray") { rows } else { NIL }
    }
}

pub(crate) unsafe fn default_in(env: &CStr, fallback: Id, launcher_json_path: Id) -> Id {
    if !env.is_empty() {
        unsafe {
            let target = ns(env);
            let rows = feo_dm_mac_launcher_json_rows(launcher_json_path);
            let env_key = ns(c"env");
            let default_key = ns(c"default");
            for i in 0..send!(rows, c"count"; usize) {
                let row = send!(rows, c"objectAtIndex:", usize => i; Id);
                if !kind(row, c"NSDictionary") {
                    continue;
                }
                let name = send!(row, c"objectForKey:", Id => env_key; Id);
                if kind(name, c"NSString") && send!(name, c"isEqualToString:", Id => target; bool) {
                    let value = send!(row, c"objectForKey:", Id => default_key; Id);
                    if kind(value, c"NSString") {
                        return value;
                    }
                }
            }
        }
    }
    if fallback.is_null() {
        ns(c"")
    } else {
        fallback
    }
}

pub(crate) fn preferences_domain() -> Id {
    unsafe {
        let bundle = send!(class(c"NSBundle"), c"mainBundle"; Id);
        let identifier = send!(bundle, c"bundleIdentifier"; Id);
        if !identifier.is_null() {
            return identifier;
        }
        // The standalone host uses the current profile's ID outside a bundle.
        let game = ns(CStr::from_ptr((*dm_game_cur()).id));
        let domain = send!(ns(c"org.nxnative."), c"stringByAppendingString:", Id => game; Id);
        send!(domain, c"lowercaseString"; Id)
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_dm_mac_setting_persist_choice(
    domain: Id,
    env: *const c_char,
    value: Id,
    default: Id,
) -> bool {
    if env.is_null() || value.is_null() {
        return false;
    }
    let env = unsafe { CStr::from_ptr(env) };
    if env.is_empty() {
        return false;
    }
    if std::env::var_os("DM_SAVED_CHOICES").is_some_and(|v| v == "0") {
        return true;
    }
    let domain = if nonempty(domain) {
        domain
    } else {
        preferences_domain()
    };
    if !nonempty(domain) {
        return false;
    }
    unsafe {
        let key = send!(ns(c"launcher."), c"stringByAppendingString:", Id => ns(env); Id);
        // Remove the override so future changes to the tested default take effect.
        let stored = if !default.is_null() && send!(value, c"isEqualToString:", Id => default; bool)
        {
            NIL
        } else {
            value
        };
        CFPreferencesSetAppValue(key, stored, domain);
        CFPreferencesAppSynchronize(domain) != 0
    }
}
