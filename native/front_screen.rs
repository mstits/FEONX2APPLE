// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Place the startup window on the display requested by DM_SCREEN.
use crate::{
    front::{Point, Rect, class, ns},
    metal_library::{Id, Owned, objc_msgSend, sel_registerName, send},
};
use std::ffi::{CStr, c_char};

type Text = *const c_char;

// The C interface to the shared display ID, index and name policy in present.rs.
#[repr(C)]
struct Screen {
    id: u32,
    name: Text,
}

unsafe extern "C" {
    fn front_mac_pick_screen(query: Text, screens: *const Screen, count: i32) -> i32;
    fn getenv(name: Text) -> *mut c_char;
    fn dm_log(format: Text, ...);
    fn objc_retain(object: Id) -> Id;
}

unsafe fn screen_at(all: Id, i: usize) -> Id {
    unsafe { send!(all, c"objectAtIndexedSubscript:", usize => i; Id) }
}

unsafe fn unmatched(query: Text, all: Id, screens: &[Screen]) {
    unsafe {
        // appendFormat: is variadic on arm64. Pass localized names as objects
        // so Foundation preserves non-ASCII text in the list of displays.
        let append: unsafe extern "C" fn(Id, Id, Id, ...) =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let available = Owned(send!(class(c"NSMutableString"), c"new"; Id));
        let selector = sel_registerName(c"appendFormat:".as_ptr());
        let format = ns(c"%s#%d '%@' (id %u)");
        for (i, screen) in screens.iter().enumerate() {
            let name = send!(screen_at(all, i), c"localizedName"; Id);
            let separator = if i == 0 { c"" } else { c", " };
            append(
                available.0,
                selector,
                format,
                separator.as_ptr(),
                i as i32,
                name,
                screen.id,
            );
        }
        let list = if send!(available.0, c"length"; usize) == 0 {
            c"none".as_ptr()
        } else {
            send!(available.0, c"UTF8String"; Text)
        };
        dm_log(
            c"[dm] front end: DM_SCREEN=%s names no screen (available: %s); macOS places the window".as_ptr(),
            query,
            list,
        );
    }
}

// Main thread, after centering and before ordering the window to the front.
// The window and its DmGameView are owned by the AppKit bootstrap.
pub(crate) unsafe fn place(win: Id, view: Id) {
    unsafe {
        let query = getenv(c"DM_SCREEN".as_ptr());
        if query.is_null() || *query == 0 {
            return;
        }
        let query = CStr::from_ptr(query).to_owned();
        let all = Owned(objc_retain(send!(class(c"NSScreen"), c"screens"; Id)));
        let count = send!(all.0, c"count"; usize) as i32;
        let mut screens = Vec::new();
        if count <= 0 || screens.try_reserve_exact(count as usize).is_err() {
            unmatched(query.as_ptr(), all.0, &[]);
            return;
        }
        let key = ns(c"NSScreenNumber");
        for i in 0..count as usize {
            let screen = screen_at(all.0, i);
            let description = send!(screen, c"deviceDescription"; Id);
            let number = send!(description, c"objectForKeyedSubscript:", Id => key; Id);
            let id = send!(number, c"unsignedIntValue"; u32);
            let name = send!(screen, c"localizedName"; Id);
            screens.push(Screen {
                id,
                name: send!(name, c"UTF8String"; Text),
            });
        }
        let index = front_mac_pick_screen(query.as_ptr(), screens.as_ptr(), count);
        let Some(selected) = screens.get(index as usize) else {
            unmatched(query.as_ptr(), all.0, &screens);
            return;
        };
        // A move can trigger callbacks. Preserve the selected name and the
        // visible-frame snapshot, then read the backing scale after refitting.
        let name = if selected.name.is_null() {
            c""
        } else {
            CStr::from_ptr(selected.name)
        }
        .to_owned();
        let visible = send!(screen_at(all.0, index as usize), c"visibleFrame"; Rect);
        let size = send!(win, c"frame"; Rect).size;
        let origin = Point {
            x: (visible.origin.x + visible.size.width * 0.5 - size.width * 0.5).floor(),
            y: (visible.origin.y + visible.size.height * 0.5 - size.height * 0.5).floor(),
        };
        send!(win, c"setFrameOrigin:", Point => origin; ());
        send!(view, c"fitDrawable"; ());
        let scale = send!(win, c"backingScaleFactor"; f64);
        dm_log(
            c"[dm] front end: window on screen '%s' (id %u, #%d) at scale %.2g (DM_SCREEN)"
                .as_ptr(),
            name.as_ptr(),
            selected.id,
            index,
            scale,
        );
    }
}
