// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! AppKit's optional file picker. The panel and menu share the same path
//! checks. Only a readable, regular file's path reaches the host service.
use crate::{
    front::{class, ns, win},
    mac_l10n::dm_mac_menu_str,
    metal_library::{Id, Owned, objc_msgSend, sel_registerName, send},
};
use std::{
    ffi::{CStr, c_char},
    mem::offset_of,
    ptr::null_mut,
};

type Text = *const c_char;
const NIL: Id = null_mut();
const MODAL_OK: isize = 1;

// Darwin arm64 struct stat. The UI reads only these two fields.
#[repr(C)]
struct Stat {
    device: i32,
    mode: u16,
    before_size: [u8; 90],
    size: i64,
    rest: [u8; 40],
}
const _: () = {
    assert!(size_of::<Stat>() == 144);
    assert!(offset_of!(Stat, mode) == 4 && offset_of!(Stat, size) == 96);
};

unsafe extern "C" {
    fn getenv(name: Text) -> *mut c_char;
    fn lstat(path: Text, metadata: *mut Stat) -> i32;
    fn access(path: Text, mode: i32) -> i32;
    fn dm_amiibo_scan(path: Text) -> i32;
    static UTTypeData: Id;
    static _NSConcreteStackBlock: [Id; 32];
    fn objc_retain(object: Id) -> Id;
    fn objc_release(object: Id);
}

// Borrow the path from the current autorelease pool. An unset DM_SAVE
// or a parent at the filesystem root leaves the location unset.
pub(crate) unsafe fn directory() -> Id {
    unsafe {
        let save = getenv(c"DM_SAVE".as_ptr());
        if save.is_null() || *save == 0 {
            return NIL;
        }
        let parent = send!(ns(CStr::from_ptr(save)), c"stringByDeletingLastPathComponent"; Id);
        if send!(parent, c"length"; usize) == 0
            || send!(parent, c"isEqualToString:", Id => ns(c"/"); bool)
        {
            return NIL;
        }
        let dir = send!(parent, c"stringByAppendingPathComponent:", Id => ns(c"amiibo"); Id);
        let manager = send!(class(c"NSFileManager"), c"defaultManager"; Id);
        let mut is_dir = false;
        if send!(manager, c"fileExistsAtPath:isDirectory:", Id => dir, *mut bool => &mut is_dir; bool)
            && is_dir
        {
            dir
        } else {
            NIL
        }
    }
}

fn label(key: &CStr, fallback: &CStr) -> Id {
    unsafe { dm_mac_menu_str(key.as_ptr(), ns(fallback)) }
}

unsafe fn refocus() {
    let window = win();
    if !window.is_null() {
        unsafe { send!(window, c"makeKeyWindow"; ()) };
    }
}

enum Notice {
    Unreadable,
    Invalid,
    Active,
}

impl Notice {
    unsafe fn show(self) {
        let (title, message) = match self {
            Self::Unreadable => (
                label(c"amiibo.unreadableTitle", c"Could not open file"),
                label(c"amiibo.unreadableMessage", c"The selected file could not be read."),
            ),
            Self::Invalid => (
                label(c"amiibo.invalidFileTitle", c"Not an amiibo dump"),
                label(c"amiibo.invalidFileMessage", c"The file is not a raw amiibo image (a .bin of 520 to 572 bytes)."),
            ),
            Self::Active => (
                label(c"amiibo.alreadyActiveTitle", c"Amiibo already on the reader"),
                label(c"amiibo.alreadyActiveMessage", c"Remove the current amiibo or wait for the game to finish reading it before scanning another."),
            ),
        };
        unsafe {
            let alert = Owned(send!(class(c"NSAlert"), c"new"; Id));
            send!(alert.0, c"setMessageText:", Id => title; ());
            send!(alert.0, c"setInformativeText:", Id => message; ());
            send!(alert.0, c"addButtonWithTitle:", Id => label(c"amiibo.ok", c"OK"); Id);
            send!(alert.0, c"runModal"; isize);
            refocus();
        }
    }
}

// Main thread. The caller keeps the selected NSString alive for the call.
pub(crate) unsafe fn choose(path: Id) {
    const S_IFMT: u16 = 0o170000;
    const S_IFREG: u16 = 0o100000;
    const R_OK: i32 = 4;
    unsafe {
        if send!(path, c"length"; usize) == 0 {
            return;
        }
        let name = send!(path, c"fileSystemRepresentation"; Text);
        // Check the directory entry itself. Following a symlink here would
        // change which paths the picker accepts.
        let mut st: Stat = std::mem::zeroed();
        if name.is_null() || *name == 0 || lstat(name, &mut st) != 0 {
            Notice::Unreadable.show();
        } else if st.mode & S_IFMT != S_IFREG || !(520..=4096).contains(&st.size) {
            Notice::Invalid.show();
        } else if access(name, R_OK) != 0 {
            Notice::Unreadable.show();
        } else {
            match dm_amiibo_scan(name) {
                ..0 => Notice::Active.show(),
                0 => Notice::Invalid.show(),
                _ => {}
            }
        }
    }
}

// AppKit copies the completion block and can invoke it after the opening
// autorelease pool drains. Each heap copy owns the specific panel it opened.
#[repr(C)]
struct Completion {
    isa: Id,
    flags: i32,
    reserved: i32,
    invoke: unsafe extern "C" fn(*const Completion, isize),
    descriptor: *const Descriptor,
    panel: Id,
}

#[repr(C)]
struct Descriptor {
    reserved: usize,
    size: usize,
    copy: unsafe extern "C" fn(*mut Completion, *const Completion),
    dispose: unsafe extern "C" fn(*const Completion),
}

unsafe extern "C" fn copy(_: *mut Completion, source: *const Completion) {
    unsafe { objc_retain((*source).panel) };
}

unsafe extern "C" fn dispose(block: *const Completion) {
    unsafe { objc_release((*block).panel) };
}

unsafe extern "C" fn complete(block: *const Completion, response: isize) {
    unsafe {
        refocus();
        if response != MODAL_OK {
            return;
        }
        let url = send!((*block).panel, c"URL"; Id);
        if !url.is_null() && send!(url, c"isFileURL"; bool) {
            choose(send!(url, c"path"; Id));
        }
    }
}

pub(crate) unsafe fn open_panel() {
    static DESCRIPTOR: Descriptor = Descriptor {
        reserved: 0,
        size: size_of::<Completion>(),
        copy,
        dispose,
    };
    unsafe {
        let panel = send!(class(c"NSOpenPanel"), c"openPanel"; Id);
        let message = label(c"amiibo.panelMessage", c"Choose an amiibo dump (.bin)");
        send!(panel, c"setMessage:", Id => message; ());
        send!(panel, c"setPrompt:", Id => label(c"amiibo.panelPrompt", c"Load"); ());
        send!(panel, c"setAllowsMultipleSelection:", bool => false; ());
        send!(panel, c"setCanChooseDirectories:", bool => false; ());
        let dir = directory();
        if send!(dir, c"length"; usize) > 0 {
            let url = send!(class(c"NSURL"), c"fileURLWithPath:isDirectory:", Id => dir, bool => true; Id);
            send!(panel, c"setDirectoryURL:", Id => url; ());
        }
        let bin = send!(class(c"UTType"), c"typeWithFilenameExtension:", Id => ns(c"bin"); Id);
        let types = [bin, UTTypeData];
        let types = &types[usize::from(bin.is_null())..];
        let allowed = send!(class(c"NSArray"), c"arrayWithObjects:count:", *const Id => types.as_ptr(), usize => types.len(); Id);
        send!(panel, c"setAllowedContentTypes:", Id => allowed; ());
        let block = Completion {
            isa: (&raw const _NSConcreteStackBlock).cast_mut().cast(),
            flags: 1 << 25, // BLOCK_HAS_COPY_DISPOSE
            reserved: 0,
            invoke: complete,
            descriptor: &DESCRIPTOR,
            panel,
        };
        send!(panel, c"beginWithCompletionHandler:", *const Completion => &block; ());
    }
}
