// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Resolve guest EGL and GL entry points against the linked host section
//! and the pinned, sorted alias table. Only explicit aliases are compatible.
use std::{
    ffi::{c_char, c_void},
    ptr,
    sync::atomic::{AtomicPtr, AtomicU8, Ordering},
};

type Name = *const c_char;
type Address = *mut c_void;
const MAX_MISSES: usize = 512;
const MAX_STUBS: usize = 4096;

#[repr(C)]
struct Entry {
    name: Name,
    address: Address,
}

#[repr(C)]
struct Alias {
    name: Name,
    same: Name,
}

#[repr(C)]
struct History {
    misses: [Name; MAX_MISSES],
    names: [AtomicPtr<c_char>; MAX_STUBS],
    seen: [AtomicU8; MAX_STUBS],
    asked: i32,
    found: i32,
    nmiss: i32,
    nstub: i32,
    enabled: i32,
}

const _: () = {
    assert!(size_of::<Entry>() == 16 && size_of::<Alias>() == 16);
    assert!(size_of::<History>() == 40984 && std::mem::offset_of!(History, asked) == 40960);
};

unsafe extern "C" {
    fn strcmp(a: Name, b: Name) -> i32;
    fn strncmp(a: Name, b: Name, n: usize) -> i32;
    fn strdup(name: Name) -> *mut c_char;
    fn getenv(name: Name) -> *mut c_char;
    fn atoi(s: Name) -> i32;
}

// Section names use C strings. strcmp can reject most entries on the first
// few bytes without walking the entire name to discover its length.
unsafe fn entry(name: Name, entries: *const Entry, count: usize) -> Address {
    if !entries.is_null() {
        for i in 0..count {
            unsafe {
                let e = &*entries.add(i);
                if strcmp(e.name, name) == 0 {
                    return e.address;
                }
            }
        }
    }
    ptr::null_mut()
}

unsafe fn resolve(
    name: Name,
    entries: *const Entry,
    count: usize,
    aliases: *const Alias,
    len: usize,
) -> Address {
    unsafe {
        let direct = entry(name, entries, count);
        if !direct.is_null() {
            return direct;
        }
        let table = std::slice::from_raw_parts(aliases, len);
        if let Ok(i) = table.binary_search_by(|a| strcmp(a.name, name).cmp(&0)) {
            return entry(table[i].same, entries, count);
        }
    }
    ptr::null_mut()
}

// Only the resolver mutates the counters and missed names, under the host
// mutex. Published stubs may run on any thread outside that mutex.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_lookup(
    state: *mut History,
    name: Name,
    entries: *const Entry,
    count: usize,
    aliases: *const Alias,
    len: usize,
    stubs: *const u8,
    log: i32,
    report: unsafe extern "C" fn(Name, i32, i32, i32, i32),
) -> Address {
    unsafe {
        let ours = !name.is_null()
            && (strncmp(name, c"gl".as_ptr(), 2) == 0 || strncmp(name, c"egl".as_ptr(), 3) == 0);
        let found = if ours {
            resolve(name, entries, count, aliases, len)
        } else {
            ptr::null_mut()
        };
        (*state).asked = (*state).asked.wrapping_add(1);
        if !found.is_null() {
            (*state).found = (*state).found.wrapping_add(1);
        } else if ours {
            let n = (*state).nmiss as usize;
            if !(0..n).any(|i| strcmp((*state).misses[i], name) == 0) {
                if n < MAX_MISSES {
                    let copy = strdup(name);
                    if !copy.is_null() {
                        (*state).misses[n] = copy;
                        (*state).nmiss += 1;
                    }
                }
                if !getenv(c"DM_GL_MISSES".as_ptr()).is_null() {
                    report(name, 1, (*state).asked, (*state).found, (*state).nmiss);
                }
            }
        }
        if (*state).asked % 500 == 0 || (!found.is_null() && log != 0) {
            report(name, 0, (*state).asked, (*state).found, (*state).nmiss);
        }
        if !ours || !found.is_null() {
            return found;
        }
        if (*state).enabled == 0 {
            let value = getenv(c"DM_GL_STUBS".as_ptr());
            (*state).enabled = if !value.is_null() && atoi(value) != 0 {
                1
            } else {
                -1
            };
        }
        let index = (*state).nstub as usize;
        if (*state).enabled < 0 || index == MAX_STUBS {
            return ptr::null_mut();
        }
        let copy = strdup(name);
        if copy.is_null() {
            return ptr::null_mut();
        }
        (*state).names[index].store(copy, Ordering::Release);
        (*state).nstub += 1;
        stubs.add(8 * index).cast_mut().cast()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_lookup_stub(state: *const History, index: u64) -> Name {
    let i = index as usize;
    unsafe {
        if i < MAX_STUBS && (*state).seen[i].fetch_add(1, Ordering::Relaxed) == 0 {
            return (*state).names[i].load(Ordering::Acquire);
        }
    }
    ptr::null()
}
