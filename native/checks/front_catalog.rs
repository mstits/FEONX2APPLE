// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// Compare the registered menu, every row, and all actions against the pinned
// delegate. All URL objects, metadata and picker actions are test doubles.
#[path = "../front_catalog.rs"]
mod front_catalog;
#[path = "../metal_library.rs"]
mod metal_library;

use front::{class, ns};
use metal_library::{Id, Owned, objc_msgSend, sel_registerName, send};
use std::{
    cell::{Cell, RefCell},
    ffi::{CStr, CString, c_char},
    ptr::null_mut,
};

const NIL: Id = null_mut();
type Install = unsafe extern "C" fn(Id);
unsafe extern "C" {
    fn reference_catalog(bar: Id);
    fn objc_getProtocol(name: *const c_char) -> Id;
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    fn sel_getName(selector: Id) -> *const c_char;
}

mod front {
    use crate::metal_library::{Id, objc_getClass, string};
    use std::ffi::CStr;

    pub(crate) fn class(name: &CStr) -> Id {
        let name = match name.to_bytes() {
            b"NSFileManager" => c"CatalogManager",
            b"NSURL" => c"CatalogURL",
            _ => name,
        };
        unsafe { objc_getClass(name.as_ptr()) }
    }
    pub(crate) fn ns(name: &CStr) -> Id {
        unsafe { string(name) }
    }
}

#[derive(Debug, PartialEq)]
enum Event {
    Imports,
    Reader,
    Directory,
    Enumerate,
    Localize(usize),
    Open,
    Pick(String),
    Remove,
    Menu(String, bool),
    Row {
        title: String,
        key: String,
        mask: usize,
        action: String,
        target: bool,
        enabled: bool,
        path: String,
    },
}

thread_local! {
    static SAMPLE: Cell<usize> = const { Cell::new(0) };
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
}

fn record(event: Event) {
    EVENTS.with_borrow_mut(|events| events.push(event));
}
unsafe fn text(obj: Id) -> String {
    if obj.is_null() {
        return String::from("<nil>");
    }
    unsafe {
        CStr::from_ptr(send!(obj, c"UTF8String"; *const c_char))
            .to_str()
            .unwrap()
            .to_owned()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_game_imports(prefix: *const c_char) -> i32 {
    assert_eq!(unsafe { CStr::from_ptr(prefix) }, c"_ZN2nn3nfp");
    record(Event::Imports);
    i32::from(!SAMPLE.get().is_multiple_of(9))
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_amiibo_name(out: *mut c_char, cap: usize) -> i32 {
    assert_eq!(cap, 128);
    record(Event::Reader);
    let bytes: &[u8] = match SAMPLE.get() % 7 {
        0 | 1 => return 0,
        2 => b"",
        3 => "Fixture 1 — Mercury".as_bytes(),
        4 => b"%@ 100%",
        5 => &[b'x'; 127],
        _ => b"\xff",
    };
    unsafe {
        out.cast::<u8>()
            .copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
        *out.add(bytes.len()) = 0;
    }
    1
}
#[unsafe(no_mangle)]
extern "C" fn dm_amiibo_remove() {
    record(Event::Remove);
}

mod front_picker {
    use super::*;
    #[unsafe(export_name = "dm_mac_amiibo_dir")]
    pub(crate) unsafe extern "C" fn directory() -> Id {
        record(Event::Directory);
        match SAMPLE.get() % 17 {
            0 => NIL,
            1 => ns(c""),
            _ => ns(c"fixture"),
        }
    }
    #[unsafe(export_name = "dm_mac_amiibo_open_panel")]
    pub(crate) unsafe extern "C" fn open_panel() {
        record(Event::Open);
    }
    #[unsafe(export_name = "dm_mac_amiibo_scan_path")]
    pub(crate) unsafe extern "C" fn choose(path: Id) {
        let path = unsafe { text(path) };
        assert!(path.starts_with("fixture/"));
        record(Event::Pick(path));
    }
}
mod mac_l10n {
    use super::*;
    #[unsafe(no_mangle)]
    pub(crate) unsafe extern "C" fn dm_mac_l10n_apply(menu: Id) {
        let rows = unsafe { send!(menu, c"items"; Id) };
        record(Event::Localize(unsafe { send!(rows, c"count"; usize) }));
    }
}

unsafe fn entry(array: Id, path: &str, regular: Option<bool>) {
    unsafe {
        let url = Owned(send!(class(c"NSURL"), c"new"; Id));
        let name = ns(&CString::new(path).unwrap());
        send!(url.0, c"setPath:", Id => name; ());
        if let Some(flag) = regular {
            let value = send!(class(c"NSNumber"), c"numberWithBool:", bool => flag; Id);
            send!(url.0, c"setRegular:", Id => value; ());
        }
        send!(array, c"addObject:", Id => url.0; ());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_entries() -> Id {
    record(Event::Enumerate);
    let sample = SAMPLE.get();
    if sample.is_multiple_of(19) {
        return NIL;
    }
    let counts = [0, 1, 3, 12, 24, 25, 26, 27, 31, 51, 80];
    let names = [
        "Alpha", "f", "g", "M", "n", "S", "t", "z", "é", "🔭", "  ", "9", "  \tA", "ß", "K", "İ",
        "Σ", "snow.dot", "Z", "alpha",
    ];
    unsafe {
        let list = send!(class(c"NSMutableArray"), c"array"; Id);
        // Exclusions must not affect the 25/26 grouping threshold.
        entry(list, "fixture/folder.bin", Some(false));
        entry(list, "fixture/note.txt", Some(true));
        entry(list, "fixture/file.bin.old", None);
        entry(list, "fixture/noextension", None);
        let count = if sample.is_multiple_of(127) {
            1_025
        } else {
            counts[sample % counts.len()]
        };
        for index in 0..count {
            let prefix = match sample % 13 {
                0 => "One",
                1 => "#",
                _ => names[(sample * 3 + index * 7) % names.len()],
            };
            let ext = ["bin", "BiN", "BIN"][(sample + index) % 3];
            let suffix = if sample.is_multiple_of(5) || prefix == "  " {
                String::new()
            } else {
                format!(" {index}")
            };
            let path = format!("fixture/{index}/{prefix}{suffix}.{ext}");
            let regular = (!index.is_multiple_of(3)).then_some(true);
            entry(list, &path, regular);
        }
        list
    }
}

unsafe fn inspect(menu: Id, delegate: Id) {
    unsafe {
        record(Event::Menu(
            text(send!(menu, c"title"; Id)),
            send!(menu, c"autoenablesItems"; bool),
        ));
        let items = send!(menu, c"items"; Id);
        for i in 0..send!(items, c"count"; usize) {
            let item = send!(items, c"objectAtIndex:", usize => i; Id);
            let sel = send!(item, c"action"; Id);
            let target = send!(item, c"target"; Id);
            assert!(target.is_null() || target == delegate);
            let action = if sel.is_null() {
                ""
            } else {
                assert_eq!(target, delegate);
                CStr::from_ptr(sel_getName(sel)).to_str().unwrap()
            };
            record(Event::Row {
                title: text(send!(item, c"title"; Id)),
                key: text(send!(item, c"keyEquivalent"; Id)),
                mask: send!(item, c"keyEquivalentModifierMask"; usize),
                action: action.to_owned(),
                target: !target.is_null(),
                enabled: send!(item, c"enabled"; bool),
                path: text(send!(item, c"representedObject"; Id)),
            });
            match action {
                "" => (),
                "scanAmiibo:" => send!(target, c"scanAmiibo:", Id => item; ()),
                "removeAmiibo:" => send!(target, c"removeAmiibo:", Id => item; ()),
                "quickScanAmiibo:" => send!(target, c"quickScanAmiibo:", Id => item; ()),
                _ => panic!("unexpected action {action}"),
            }
            let sub = send!(item, c"submenu"; Id);
            if !sub.is_null() {
                inspect(sub, delegate);
            }
        }
    }
}

unsafe fn exercise(sample: usize, install: Install) -> Vec<Event> {
    SAMPLE.set(sample);
    unsafe {
        let raw = send!(class(c"NSMenu"), c"alloc"; Id);
        let bar = Owned(send!(raw, c"initWithTitle:", Id => ns(c"Menu"); Id));
        let pool = objc_autoreleasePoolPush();
        install(bar.0);
        objc_autoreleasePoolPop(pool);

        let items = send!(bar.0, c"items"; Id);
        if sample.is_multiple_of(9) {
            assert_eq!(send!(items, c"count"; usize), 0);
            assert_eq!(EVENTS.take(), [Event::Imports]);
            return Vec::new();
        }
        assert_eq!(send!(items, c"count"; usize), 1);
        let root = send!(items, c"firstObject"; Id);
        assert_eq!(text(send!(root, c"title"; Id)), "Amiibo");
        let menu = send!(root, c"submenu"; Id);
        let delegate = send!(menu, c"delegate"; Id);
        assert!(!delegate.is_null());
        let protocol = objc_getProtocol(c"NSMenuDelegate".as_ptr());
        assert!(!protocol.is_null());
        assert!(send!(delegate, c"conformsToProtocol:", Id => protocol; bool));
        inspect(bar.0, delegate);
        for offset in [31, 137] {
            SAMPLE.set(sample + offset);
            let pool = objc_autoreleasePoolPush();
            send!(delegate, c"menuNeedsUpdate:", Id => menu; ());
            objc_autoreleasePoolPop(pool);
            inspect(menu, delegate);
        }

        // Menu items may be stale or lack a path. No picker callback is valid.
        let item = Owned(send!(class(c"NSMenuItem"), c"new"; Id));
        let before = EVENTS.with_borrow(Vec::len);
        for value in [NIL, ns(c""), send!(class(c"NSNull"), c"null"; Id)] {
            send!(item.0, c"setRepresentedObject:", Id => value; ());
            send!(delegate, c"quickScanAmiibo:", Id => item.0; ());
        }
        assert_eq!(before, EVENTS.with_borrow(Vec::len));
        EVENTS.take()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn compare_catalog() {
    for sample in 0..512 {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let expected = exercise(sample, reference_catalog);
            let actual = exercise(sample, front_catalog::feo_front_catalog);
            assert_eq!(actual.len(), expected.len(), "sample {sample}");
            for (i, (left, right)) in expected.iter().zip(&actual).enumerate() {
                assert_eq!(left, right, "sample {sample}, event {i}");
            }
            objc_autoreleasePoolPop(pool);
        }
    }
    println!(
        "Mac catalog matched 512 synthetic launches, including menu updates, grouping and action routing"
    );
}
