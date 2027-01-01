// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Keep the launcher's hidden pointer through activation. Local mouse events
//! reveal it, and a main-run-loop timer hides it over an idle game view.
use crate::{
    front::{Point, Rect, app, class},
    metal_library::{Id, objc_msgSend, sel_registerName, send},
};
use std::{
    cell::Cell,
    ffi::{CStr, c_char, c_void},
    ptr::null_mut,
    rc::Rc,
};

unsafe extern "C" {
    fn getenv(key: *const c_char) -> *mut c_char;
    fn atof(value: *const c_char) -> f64;
    fn CACurrentMediaTime() -> f64;
    fn NSPointInRect(point: Point, rect: Rect) -> bool;
    fn objc_retain(obj: Id) -> Id;
    fn objc_release(obj: Id);
    static _NSConcreteStackBlock: [Id; 32];
}

// Run on the main thread before AppKit takes the foreground.
pub(crate) unsafe fn prepare() -> (f64, bool) {
    unsafe {
        let delay = getenv(c"DM_CURSOR_HIDE".as_ptr());
        let idle = if delay.is_null() || *delay == 0 {
            3.0
        } else {
            atof(delay)
        };
        let start = getenv(c"DM_CURSOR_HIDDEN".as_ptr());
        let hidden = idle > 0.0 && !start.is_null() && CStr::from_ptr(start) == c"1";
        if hidden {
            send!(class(c"NSCursor"), c"hide"; ());
        }
        (idle, hidden)
    }
}

struct Cursor {
    idle: f64,
    last: Cell<f64>,
    hidden: Cell<bool>,
    // A newly opened game window can take several polls to become key.
    awaiting_entry: Cell<bool>,
}

impl Cursor {
    unsafe fn show(&self) {
        if self.hidden.replace(false) {
            unsafe { send!(class(c"NSCursor"), c"unhide"; ()) }
        }
    }
}

unsafe extern "C" fn activity(block: *const Block, event: Id) -> Id {
    unsafe {
        let cursor = &*(*block).cursor;
        cursor.last.set(CACurrentMediaTime());
        cursor.show();
    }
    event
}

unsafe extern "C" fn poll(block: *const Block, _: Id) {
    unsafe {
        let cursor = &*(*block).cursor;
        let win = (*block).win;
        let view = send!(win, c"contentView"; Id);
        let over = send!(win, c"isKeyWindow"; bool) && send!(app(), c"isActive"; bool) && {
            let point = send!(win, c"mouseLocationOutsideOfEventStream"; Point);
            let local =
                send!(view, c"convertPoint:fromView:", Point => point, Id => null_mut(); Point);
            NSPointInRect(local, send!(view, c"bounds"; Rect))
        };
        if over {
            cursor.awaiting_entry.set(false);
            if !cursor.hidden.get() && CACurrentMediaTime() - cursor.last.get() >= cursor.idle {
                cursor.hidden.set(true);
                send!(class(c"NSCursor"), c"hide"; ());
            }
        } else if !cursor.awaiting_entry.get() {
            cursor.show();
        }
    }
}

// The local monitor and timer are copied on the AppKit main thread. Both
// copies share one cursor state, and only the timer captures the window.
#[repr(C)]
struct Block {
    isa: *const c_void,
    flags: i32,
    reserved: i32,
    invoke: *const c_void,
    descriptor: *const Descriptor,
    cursor: *const Cursor,
    win: Id,
}

#[repr(C)]
struct Descriptor {
    reserved: usize,
    size: usize,
    copy: unsafe extern "C" fn(*mut Block, *const Block),
    dispose: unsafe extern "C" fn(*const Block),
}

unsafe extern "C" fn copy(_: *mut Block, src: *const Block) {
    unsafe {
        Rc::increment_strong_count((*src).cursor);
        objc_retain((*src).win);
    }
}

unsafe extern "C" fn dispose(block: *const Block) {
    unsafe {
        objc_release((*block).win);
        Rc::decrement_strong_count((*block).cursor);
    }
}

// Install after window setup, using the values returned by prepare().
pub(crate) unsafe fn install(win: Id, idle: f64, hidden: bool) {
    const BUTTON_DOWN: u64 = (1 << 1) | (1 << 3) | (1 << 25);
    const DRAG: u64 = (1 << 6) | (1 << 7) | (1 << 27);
    const MOVE: u64 = 1 << 5;
    const SCROLL: u64 = 1 << 22;
    static DESCRIPTOR: Descriptor = Descriptor {
        reserved: 0,
        size: size_of::<Block>(),
        copy,
        dispose,
    };
    if idle <= 0.0 || idle.is_nan() {
        return;
    }
    unsafe {
        send!(win, c"setAcceptsMouseMovedEvents:", bool => true; ());
        let cursor = Rc::into_raw(Rc::new(Cursor {
            idle,
            last: Cell::new(CACurrentMediaTime()),
            hidden: Cell::new(hidden),
            awaiting_entry: Cell::new(hidden),
        }));
        let monitor = Block {
            isa: (&raw const _NSConcreteStackBlock).cast(),
            flags: 1 << 25, // BLOCK_HAS_COPY_DISPOSE
            reserved: 0,
            invoke: activity as *const c_void,
            descriptor: &DESCRIPTOR,
            cursor,
            win: null_mut(),
        };
        send!(class(c"NSEvent"), c"addLocalMonitorForEventsMatchingMask:handler:",
            u64 => MOVE | DRAG | BUTTON_DOWN | SCROLL, *const Block => &monitor; Id);
        let timer = Block {
            invoke: poll as *const c_void,
            win,
            ..monitor
        };
        send!(class(c"NSTimer"), c"scheduledTimerWithTimeInterval:repeats:block:",
            f64 => 0.25, bool => true, *const Block => &timer; Id);
        // AppKit now owns the copied blocks. Drop the installation's reference.
        Rc::decrement_strong_count(cursor);
    }
}
