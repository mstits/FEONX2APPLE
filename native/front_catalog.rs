// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Optional macOS catalog menu. Rebuild from the current picker directory
//! on each open. The menu holds paths only and leaves selection to the picker.
use crate::{
    front::{class, ns},
    front_picker::{choose, directory, open_panel},
    mac_l10n::dm_mac_l10n_apply,
    metal_library::{Id, Owned, objc_msgSend, sel_registerName, send},
};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    ptr::null_mut,
    sync::OnceLock,
};

type Text = *const c_char;
type Ref = *const c_void;
const NIL: Id = null_mut();
const SHIFT_COMMAND: usize = (1 << 17) | (1 << 20);
const SKIP_HIDDEN: usize = 1 << 2;
const GROUPS: [&str; 5] = ["A-F", "G-M", "N-S", "T-Z", "#"];

unsafe extern "C" {
    fn dm_game_imports(prefix: Text) -> i32;
    fn dm_amiibo_name(out: *mut c_char, cap: usize) -> i32;
    fn dm_amiibo_remove();

    static NSURLIsRegularFileKey: Id;
    fn objc_setAssociatedObject(object: Id, key: Ref, value: Id, policy: usize);
    fn objc_allocateClassPair(parent: Id, name: Text, extra: usize) -> Id;
    fn objc_registerClassPair(cls: Id);
    fn objc_getProtocol(name: Text) -> Id;
    fn class_addProtocol(cls: Id, proto: Id) -> bool;
    fn class_addMethod(cls: Id, selector: Id, imp: Ref, types: Text) -> bool;
}

unsafe fn add(menu: Id, title: Id, action: Option<&CStr>, key: &CStr) -> Id {
    unsafe {
        let sel = action.map_or(NIL, |s| sel_registerName(s.as_ptr()));
        send!(menu, c"addItemWithTitle:action:keyEquivalent:", Id => title, Id => sel, Id => ns(key); Id)
    }
}

unsafe fn new_menu(title: Id) -> Owned {
    unsafe {
        let raw = send!(class(c"NSMenu"), c"alloc"; Id);
        let menu = Owned(send!(raw, c"initWithTitle:", Id => title; Id));
        send!(menu.0, c"setAutoenablesItems:", bool => false; ());
        menu
    }
}

// All strings and URLs are borrowed within the current menu update. Compare
// whole filenames with Foundation's locale rules before stripping extensions.
struct Entry {
    url: Id,
    name: Id,
}

unsafe fn entries(dir: Id) -> Vec<Entry> {
    unsafe {
        let fm = send!(class(c"NSFileManager"), c"defaultManager"; Id);
        let folder =
            send!(class(c"NSURL"), c"fileURLWithPath:isDirectory:", Id => dir, bool => true; Id);
        let key = NSURLIsRegularFileKey;
        let keys = send!(class(c"NSArray"), c"arrayWithObject:", Id => key; Id);
        let urls = send!(fm, c"contentsOfDirectoryAtURL:includingPropertiesForKeys:options:error:",
            Id => folder, Id => keys, usize => SKIP_HIDDEN, *mut Id => null_mut(); Id);
        let mut files = Vec::new();
        let bin = ns(c"bin");
        for i in 0..send!(urls, c"count"; usize) {
            let url = send!(urls, c"objectAtIndex:", usize => i; Id);
            let ext = send!(url, c"pathExtension"; Id);
            let lower = send!(ext, c"lowercaseString"; Id);
            if !send!(lower, c"isEqualToString:", Id => bin; bool) {
                continue;
            }
            // Preserve entries when the filesystem could not report a type.
            let mut regular = NIL;
            send!(url, c"getResourceValue:forKey:error:", *mut Id => &mut regular, Id => key, *mut Id => null_mut(); bool);
            if !regular.is_null() && !send!(regular, c"boolValue"; bool) {
                continue;
            }
            let name = send!(url, c"lastPathComponent"; Id);
            files.push(Entry { url, name });
        }
        files.sort_by(|a, b| {
            send!(a.name, c"localizedCaseInsensitiveCompare:", Id => b.name; isize).cmp(&0)
        });
        for file in &mut files {
            let base = send!(file.url, c"URLByDeletingPathExtension"; Id);
            file.name = send!(base, c"lastPathComponent"; Id);
        }
        files
    }
}

unsafe fn group(title: Id, spaces: Id) -> usize {
    unsafe {
        let trimmed = send!(title, c"stringByTrimmingCharactersInSet:", Id => spaces; Id);
        let upper = send!(trimmed, c"uppercaseString"; Id);
        let first = if send!(upper, c"length"; usize) == 0 {
            0
        } else {
            send!(upper, c"characterAtIndex:", usize => 0; u16)
        };
        // NSString indexes UTF-16. Only ASCII initials belong to letter groups.
        match u8::try_from(first) {
            Ok(b'A'..=b'F') => 0,
            Ok(b'G'..=b'M') => 1,
            Ok(b'N'..=b'S') => 2,
            Ok(b'T'..=b'Z') => 3,
            _ => 4,
        }
    }
}

unsafe fn rows(menu: Id, target: Id, files: &[Entry]) {
    unsafe {
        for file in files {
            let item = add(menu, file.name, Some(c"quickScanAmiibo:"), c"");
            send!(item, c"setTarget:", Id => target; ());
            send!(item, c"setRepresentedObject:", Id => send!(file.url, c"path"; Id); ());
        }
    }
}

unsafe fn list(menu: Id, target: Id, files: Vec<Entry>) {
    if files.is_empty() {
        return;
    }
    unsafe {
        let sep = send!(class(c"NSMenuItem"), c"separatorItem"; Id);
        send!(menu, c"addItem:", Id => sep; ());
        if files.len() <= 25 {
            rows(menu, target, &files);
            return;
        }
        let spaces = send!(class(c"NSCharacterSet"), c"whitespaceAndNewlineCharacterSet"; Id);
        let mut groups: [Vec<Entry>; GROUPS.len()] = std::array::from_fn(|_| Vec::new());
        for file in files {
            groups[group(file.name, spaces)].push(file);
        }
        for (label, members) in GROUPS.into_iter().zip(groups) {
            if members.is_empty() {
                continue;
            }
            let heading = CString::new(format!("{label} ({})", members.len())).unwrap();
            let item = add(menu, ns(&heading), None, c"");
            let sub = new_menu(send!(item, c"title"; Id));
            rows(sub.0, target, &members);
            send!(item, c"setSubmenu:", Id => sub.0; ());
        }
    }
}

unsafe extern "C" fn update(target: Id, _: Id, menu: Id) {
    unsafe {
        send!(menu, c"removeAllItems"; ());
        let scan = add(menu, ns(c"Scan Amiibo…"), Some(c"scanAmiibo:"), c"a");
        send!(scan, c"setTarget:", Id => target; ());
        send!(scan, c"setKeyEquivalentModifierMask:", usize => SHIFT_COMMAND; ());

        let mut name = [0u8; 128];
        let have = dm_amiibo_name(name.as_mut_ptr().cast(), name.len()) != 0;
        let title = if have {
            let text = CStr::from_bytes_until_nul(&name).map_or(NIL, ns);
            let text = if text.is_null() { ns(c"(null)") } else { text };
            send!(ns(c"Remove "), c"stringByAppendingString:", Id => text; Id)
        } else {
            ns(c"No amiibo on the reader")
        };
        let remove = add(menu, title, have.then_some(c"removeAmiibo:"), c"");
        send!(remove, c"setTarget:", Id => target; ());
        send!(remove, c"setEnabled:", bool => have; ());

        let dir = directory();
        if send!(dir, c"length"; usize) > 0 {
            list(menu, target, entries(dir));
        }
        dm_mac_l10n_apply(menu);
    }
}

unsafe extern "C" fn browse(_: Id, _: Id, _: Id) {
    unsafe { open_panel() }
}
unsafe extern "C" fn pick(_: Id, _: Id, item: Id) {
    unsafe {
        let path = send!(item, c"representedObject"; Id);
        if send!(path, c"isKindOfClass:", Id => class(c"NSString"); bool)
            && send!(path, c"length"; usize) != 0
        {
            choose(path);
        }
    }
}
unsafe extern "C" fn remove(_: Id, _: Id, _: Id) {
    unsafe { dm_amiibo_remove() }
}

fn delegate_class() -> Id {
    static CLASS: OnceLock<usize> = OnceLock::new();
    *CLASS.get_or_init(|| unsafe {
        let cls = objc_allocateClassPair(class(c"NSObject"), c"DmAmiiboMenuDelegate".as_ptr(), 0);
        assert!(!cls.is_null());
        let protocol = objc_getProtocol(c"NSMenuDelegate".as_ptr());
        if !protocol.is_null() {
            class_addProtocol(cls, protocol);
        }
        for (selector, imp) in [
            (c"menuNeedsUpdate:", update as Ref),
            (c"scanAmiibo:", browse as Ref),
            (c"quickScanAmiibo:", pick as Ref),
            (c"removeAmiibo:", remove as Ref),
        ] {
            assert!(class_addMethod(
                cls,
                sel_registerName(selector.as_ptr()),
                imp,
                c"v@:@".as_ptr()
            ));
        }
        objc_registerClassPair(cls);
        cls as usize
    }) as Id
}

/// The launch menu needs its shortcut before AppKit first asks for an update.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_front_catalog(bar: Id) {
    static DELEGATE: u8 = 0;
    unsafe {
        if dm_game_imports(c"_ZN2nn3nfp".as_ptr()) == 0 {
            return;
        }
        let target = Owned(send!(delegate_class(), c"new"; Id));
        let title = ns(c"Amiibo");
        let menu = new_menu(title);
        // The delegate and item targets are weak. Let the menu own the target.
        objc_setAssociatedObject(menu.0, (&raw const DELEGATE).cast(), target.0, 1);
        send!(menu.0, c"setDelegate:", Id => target.0; ());
        update(target.0, NIL, menu.0);
        let item = add(bar, title, None, c"");
        send!(item, c"setSubmenu:", Id => menu.0; ());
    }
}
