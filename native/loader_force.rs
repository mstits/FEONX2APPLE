// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Validate swforce registrations and track use in registration order.
use super::*;
use std::collections::HashMap;

#[repr(C)]
struct Entry {
    name: Text,
    function: Ptr,
    why: Text,
    alias: Text,
}
// SAFETY: All registrations reference immutable strings and functions
// belonging to the host image. Per-session counts live outside the image.
unsafe impl Sync for Entry {}
const _: () = assert!(size_of::<Entry>() == 32 && align_of::<Entry>() == 8);

#[repr(C)]
#[derive(Default)]
struct DlInfo {
    file: Text,
    base: Ptr,
    symbol: Text,
    address: Ptr,
}

unsafe extern "C" {
    static __dso_handle: u8;
    fn getsectiondata(image: *const u8, segment: Text, section: Text, len: *mut usize)
    -> *const u8;
    fn dladdr(function: Ptr, info: *mut DlInfo) -> i32;
    fn hlecount_wrap(kind: Text, name: Text, function: Ptr) -> Ptr;
}

#[derive(Default)]
pub(super) struct Index {
    entries: &'static [Entry],
    names: HashMap<&'static CStr, usize>,
    hits: Vec<u32>,
}
const DISABLED: u32 = u32::MAX;

unsafe fn label(entry: &Entry) -> Text {
    unsafe {
        if !entry.alias.is_null() {
            return entry.alias;
        }
        let mut info = DlInfo::default();
        if !entry.function.is_null()
            && dladdr(entry.function, &mut info) != 0
            && !info.symbol.is_null()
        {
            return info.symbol;
        }
        c"?".as_ptr()
    }
}

impl Index {
    pub(super) unsafe fn build(abort_on_error: bool) -> (Self, bool) {
        unsafe {
            let mut bad = false;
            macro_rules! invalid {
                ($fmt:literal $(,$arg:expr)* $(,)?) => {{
                    if abort_on_error {die!($fmt $(,$arg)*);}
                    log!($fmt $(,$arg)*);
                    bad=true;
                }};
            }
            let mut size = 0;
            let data = getsectiondata(
                &raw const __dso_handle,
                c"__DATA".as_ptr(),
                c"swforce".as_ptr(),
                &mut size,
            );
            if data.is_null() {
                return (Self::default(), false);
            }
            if !size.is_multiple_of(size_of::<Entry>()) {
                invalid!(
                    "forced takeover section size %lu is not a multiple of entry size %zu",
                    size,
                    size_of::<Entry>()
                );
                return (Self::default(), bad);
            }
            let count = size / size_of::<Entry>();
            let entries = std::slice::from_raw_parts(data.cast::<Entry>(), count);
            let mut names = HashMap::with_capacity(count);
            let mut hits = vec![0; count];
            let local = sdk::sdk_has_local_language_list();
            for (i, e) in entries.iter().enumerate() {
                if e.name.is_null() || e.why.is_null() || e.function.is_null() == e.alias.is_null()
                {
                    invalid!(
                        "malformed forced takeover entry %u (%s)",
                        i as u32,
                        if e.name.is_null() {
                            c"(null)".as_ptr()
                        } else {
                            e.name
                        }
                    );
                    continue;
                }
                let name = CStr::from_ptr(e.name);
                if local && (name == sdk::LANGUAGE_LIST || name == sdk::LANGUAGE_COUNT) {
                    hits[i] = DISABLED;
                }
                if let Some(&prev) = names.get(name) {
                    invalid!(
                        "duplicate entry in the forced takeover list: %s (%s and %s)",
                        e.name,
                        label(&entries[prev]),
                        label(e)
                    );
                } else {
                    names.insert(name, i);
                }
            }
            for e in entries {
                if !e.name.is_null()
                    && e.function.is_null()
                    && !e.alias.is_null()
                    && let Some(&i) = names.get(CStr::from_ptr(e.alias))
                    && hits[i] != DISABLED
                {
                    invalid!(
                        "forced alias %s: its target %s is itself taken over",
                        e.name,
                        e.alias
                    );
                }
            }
            (
                Self {
                    entries,
                    names,
                    hits,
                },
                bad,
            )
        }
    }

    pub(super) unsafe fn lookup(&mut self, order: &[usize], name: Text) -> Ptr {
        unsafe {
            let Some(&i) = self.names.get(CStr::from_ptr(name)) else {
                return ptr::null_mut();
            };
            if self.hits[i] == DISABLED {
                return ptr::null_mut();
            }
            let first = self.hits[i] == 0;
            self.hits[i] += 1;
            let entry = &self.entries[i];
            if !entry.alias.is_null() {
                let p = loaded_sym(order, entry.alias);
                if first {
                    if p.is_null() {
                        log!(
                            "[RED] forced alias %s: no loaded module defines %s; bound without the alias",
                            name,
                            entry.alias
                        );
                    } else if g_flag[4] != 0 {
                        log!("force %s -> %s  (%s)", name, entry.alias, entry.why);
                    }
                }
                if p.is_null() {
                    return p;
                }
                return hlecount_wrap(c"ALIAS".as_ptr(), name, p);
            }
            if first && g_flag[4] != 0 {
                log!("force %s  (%s)", name, entry.why);
            }
            hlecount_wrap(c"FORCE".as_ptr(), name, entry.function)
        }
    }

    pub(super) unsafe fn report(&self) {
        unsafe {
            let (mut unused, mut used) = (0u32, 0u32);
            for (entry, &hits) in self.entries.iter().zip(&self.hits) {
                match hits {
                    DISABLED => (),
                    0 => {
                        if g_flag[4] != 0 {
                            log!(
                                "forced takeover entry with no reference at all: %s",
                                entry.name
                            );
                        }
                        unused += 1;
                    }
                    _ => used += 1,
                }
            }
            log!(
                "force: %u entries hit, %u not referenced by this game",
                used,
                unused
            );
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_check_tables() -> i32 {
    unsafe {
        let (index, bad) = Index::build(false);
        if index.entries.is_empty() {
            log!("forced takeover list is empty");
            return 1;
        }
        bad as i32
    }
}
