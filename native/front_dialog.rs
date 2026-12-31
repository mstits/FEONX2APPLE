// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! AppKit dialogs and fullscreen handoff. Only the main queue touches window
//! objects. The guest lends its strings and buffers until dispatch_sync returns.
use crate::{
    front::{
        Point, Rect, Size, app, class, fs_cancel, layer, ns, set_fs_exit_failed, set_fs_failed, win,
    },
    front_display::{G_FS_ENTERING, G_FS_EXITING, G_FS_STARTING, G_FULLSCREEN, G_HAS_WINDOW},
    front_input::{input_modal_begin, input_modal_end},
    front_view::{G_QUIT_WAITING, request_app_terminate},
    game_profile::{dm_game_app_title_id, dm_game_cur},
    metal_library::{Id, Owned, objc_msgSend, sel_registerName, send},
    touch::dm_touch_set,
};
use std::{
    cell::Cell,
    ffi::{CStr, CString, c_char},
    ptr::{null, null_mut},
    sync::atomic::Ordering::SeqCst,
};

type Text = *const c_char;
type Job = unsafe extern "C" fn(Id);
const NIL: Id = null_mut();
const FIRST: isize = 1000;
const CANCEL: i32 = -1;
const CREATE: i32 = -2;
const SKIP: i32 = -3;
const FULLSCREEN: usize = 1 << 14;
const AUXILIARY: usize = 1 << 8;
const MODAL_PANEL: isize = 8;
const THREE_SECONDS: i64 = 3_000_000_000;

unsafe extern "C" {
    fn dm_log(fmt: Text, ...);
    fn snprintf(out: *mut c_char, cap: usize, fmt: Text, ...) -> i32;
    fn exit(status: i32) -> !;
    fn abort() -> !;
    fn objc_retain(object: Id) -> Id;
    static _dispatch_main_q: u8;
    static _NSConcreteStackBlock: [Id; 32];
    static NSWindowDidExitFullScreenNotification: Id;
    static NSWindowDidEnterFullScreenNotification: Id;
    fn dispatch_async_f(q: Id, ctx: Id, job: Job);
    fn dispatch_sync_f(q: Id, ctx: Id, job: Job);
    fn dispatch_after_f(deadline: u64, q: Id, ctx: Id, job: Job);
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_semaphore_create(value: isize) -> Id;
    fn dispatch_semaphore_signal(sem: Id) -> isize;
    fn dispatch_semaphore_wait(sem: Id, deadline: u64) -> isize;
    fn dispatch_retain(object: Id);
    fn dispatch_release(object: Id);
}

fn main_queue() -> Id {
    (&raw const _dispatch_main_q).cast_mut().cast()
}

// No Send bound on raw C pointers. The caller guarantees that the synchronous
// block has exclusive access to its output until the main queue returns it.
unsafe fn on_main<F: FnMut() -> i32>(work: F) -> i32 {
    if layer().is_null() {
        return CANCEL;
    }
    unsafe extern "C" fn run<F: FnMut() -> i32>(ctx: Id) {
        unsafe {
            let (task, result) = &mut *ctx.cast::<(F, i32)>();
            *result = task();
        }
    }
    let mut context = (work, CANCEL);
    unsafe { dispatch_sync_f(main_queue(), (&raw mut context).cast(), run::<F>) };
    context.1
}

unsafe fn modal<T>(clear_touch: bool, work: impl FnOnce() -> T) -> T {
    unsafe {
        input_modal_begin();
        if clear_touch {
            dm_touch_set(null(), 0);
        }
        let result = work();
        input_modal_end();
        result
    }
}

fn frame(height: f64) -> Rect {
    Rect {
        origin: Point::default(),
        size: Size {
            width: 300.,
            height,
        },
    }
}

unsafe fn append(a: Id, b: Id) -> Id {
    unsafe { send!(a, c"stringByAppendingString:", Id => b; Id) }
}
unsafe fn string_or(value: Text, fallback: &CStr) -> Id {
    unsafe {
        if !value.is_null() {
            let s = ns(CStr::from_ptr(value));
            if !s.is_null() {
                return s;
            }
        }
        ns(fallback)
    }
}

pub(crate) unsafe fn front_text_lines(a: Text, b: Text) -> Id {
    unsafe {
        let mut x = string_or(a, c"");
        let y = string_or(b, c"");
        if send!(x, c"length"; usize) != 0 && send!(y, c"length"; usize) != 0 {
            x = append(x, ns(c"\n"));
        }
        append(x, y)
    }
}

// Attach a visible window's alert to the same Space. Ordering a new panel
// can reset both its origin and the fullscreen auxiliary bit.
unsafe fn place(panel: Id, over: Id) -> bool {
    unsafe {
        let screen = send!(over, c"screen"; Id);
        if screen.is_null() {
            return false;
        }
        let attach = send!(over, c"isKindOfClass:", Id => class(c"NSWindow"); bool)
            && send!(over, c"isVisible"; bool)
            && !send!(over, c"isMiniaturized"; bool);
        let vf = send!(screen, c"visibleFrame"; Rect);
        if !attach
            && vf == send!(send!(class(c"NSScreen"), c"mainScreen"; Id), c"visibleFrame"; Rect)
        {
            return false;
        }
        let size = send!(panel, c"frame"; Rect).size;
        let w = vf.size.width - size.width;
        let h = vf.size.height - size.height;
        let at = Point {
            x: vf.origin.x + (w.max(0.) / 2.).floor(),
            y: vf.origin.y + (if h > 0. { h * 0.75 } else { h }).floor(),
        };
        let auxiliary = || {
            let flags = send!(panel, c"collectionBehavior"; usize);
            send!(panel, c"setCollectionBehavior:", usize => flags | AUXILIARY; ());
        };
        auxiliary();
        send!(panel, c"setFrameOrigin:", Point => at; ());
        if attach {
            send!(over, c"addChildWindow:ordered:", Id => panel, isize => 1; ());
            auxiliary();
        } else {
            send!(panel, c"orderFront:", Id => NIL; ());
        }
        send!(panel, c"setFrameOrigin:", Point => at; ());
        attach
    }
}

pub(crate) unsafe fn modal_alert_run(alert: Id, over: Id) -> isize {
    unsafe {
        send!(alert, c"layout"; ());
        let panel = send!(alert, c"window"; Id);
        let attached = place(panel, over);
        if !over.is_null() {
            let level = (send!(over, c"level"; isize) + 1).max(MODAL_PANEL);
            if send!(panel, c"level"; isize) < level {
                send!(panel, c"setLevel:", isize => level; ());
            }
        }
        let result = send!(alert, c"runModal"; isize);
        if attached {
            send!(over, c"removeChildWindow:", Id => panel; ());
        }
        result
    }
}

unsafe fn alert(title: Id, info: Id, buttons: &[Id]) -> Owned {
    unsafe {
        let a = Owned(send!(class(c"NSAlert"), c"new"; Id));
        send!(a.0, c"setMessageText:", Id => title; ());
        send!(a.0, c"setInformativeText:", Id => info; ());
        for &label in buttons {
            send!(a.0, c"addButtonWithTitle:", Id => label; Id);
        }
        a
    }
}
unsafe fn with_accessory(a: Id, control: Id) -> isize {
    unsafe {
        send!(a, c"setAccessoryView:", Id => control; ());
        send!(send!(a, c"window"; Id), c"setInitialFirstResponder:", Id => control; ());
        modal_alert_run(a, win())
    }
}

#[repr(C)]
pub(crate) struct User {
    slot: i32,
    open: i32,
    nickname: [c_char; 33],
}
const _: () = assert!(size_of::<User>() == 44 && align_of::<User>() == 4);

unsafe fn add_item(list: Id, label: Id, slot: i32) {
    unsafe {
        send!(list, c"addItemWithTitle:", Id => label; ());
        send!(send!(list, c"lastItem"; Id), c"setTag:", isize => slot as isize; ());
    }
}

/// # Safety
/// Called off the main thread. The array contains `count` initialized users
/// with terminated nicknames and stays live through synchronous dispatch.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn front_user_select(
    users: *const User,
    count: i32,
    create: i32,
    skip: i32,
) -> i32 {
    unsafe {
        on_main(|| {
            modal(false, || {
                let title = ns(if count == 0 {
                    c"Add a user"
                } else {
                    c"Choose a user"
                });
                let first = ns(if count == 0 { c"Add user" } else { c"Select" });
                let buttons = [first, ns(c"Cancel"), ns(c"Skip")];
                let a = alert(
                    title,
                    ns(c"Choose who will play. Each user keeps separate progress."),
                    &buttons[..if skip != 0 { 3 } else { 2 }],
                );
                let popup = send!(class(c"NSPopUpButton"), c"alloc"; Id);
                let list = Owned(
                    send!(popup, c"initWithFrame:pullsDown:", Rect => frame(28.), bool => false; Id),
                );
                let mut default = None;
                for i in 0..count {
                    let user = &*users.add(i as usize);
                    let name = string_or(user.nickname.as_ptr(), c"");
                    let suffix = if user.open != 0 {
                        " - in use"
                    } else {
                        default.get_or_insert(i);
                        ""
                    };
                    let label = CString::new(format!(" (user {}){suffix}", user.slot + 1)).unwrap();
                    add_item(list.0, append(name, ns(&label)), user.slot);
                }
                if create != 0 {
                    add_item(list.0, ns(c"Add user"), CREATE);
                    default.get_or_insert(count);
                }
                if let Some(index) = default.or((count > 0).then_some(0)).filter(|&i| i >= 0) {
                    send!(list.0, c"selectItemAtIndex:", isize => index as isize; ());
                }
                let select = send!(send!(a.0, c"buttons"; Id), c"firstObject"; Id);
                send!(select, c"setEnabled:", bool => send!(list.0, c"numberOfItems"; isize) > 0; ());
                let response = with_accessory(a.0, list.0);
                if response == FIRST {
                    let selected = send!(list.0, c"selectedItem"; Id);
                    if !selected.is_null() {
                        return send!(selected, c"tag"; isize) as i32;
                    }
                }
                if response == FIRST + 2 && skip != 0 {
                    SKIP
                } else {
                    CANCEL
                }
            })
        })
    }
}

/// # Safety
/// Called off the main thread. Each non-null input is a C string. The output
/// must hold `cap` bytes and remain exclusively writable through this call.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn front_text_input(
    title: Text,
    sub: Text,
    guide: Text,
    initial: Text,
    min: i32,
    _max: i32,
    out: *mut c_char,
    cap: i32,
) -> i32 {
    unsafe {
        // Hold a +1 reference until the caller has copied the result, even if
        // the queue drains an autorelease pool as soon as our task returns.
        let mut accepted = Owned(NIL);
        let result = on_main(|| {
            modal(true, || {
                let title = if title.is_null() || *title == 0 {
                    ns(c"Input")
                } else {
                    ns(CStr::from_ptr(title))
                };
                let mut info = front_text_lines(sub, guide);
                let initial = if initial.is_null() {
                    ns(c"")
                } else {
                    ns(CStr::from_ptr(initial))
                };
                let mut value = Owned(objc_retain(initial));
                loop {
                    let a = alert(title, info, &[ns(c"OK"), ns(c"Cancel")]);
                    let field = send!(class(c"NSTextField"), c"alloc"; Id);
                    let field = Owned(send!(field, c"initWithFrame:", Rect => frame(24.); Id));
                    send!(field.0, c"setStringValue:", Id => value.0; ());
                    if !guide.is_null() && *guide != 0 {
                        send!(field.0, c"setPlaceholderString:", Id => ns(CStr::from_ptr(guide)); ());
                    }
                    if with_accessory(a.0, field.0) != FIRST {
                        return 0;
                    }
                    value = Owned(objc_retain(send!(field.0, c"stringValue"; Id)));
                    // NSString counts UTF-16 code units. The keyboard service
                    // handles the maximum length once, after the dialog closes.
                    if send!(value.0, c"length"; usize) >= min.max(0) as usize {
                        accepted = value;
                        return 1;
                    }
                    let hint =
                        CString::new(format!("\nAt least {min} characters are needed here."))
                            .unwrap();
                    info = append(info, ns(&hint));
                }
            })
        });
        if result == 1 && cap > 0 {
            snprintf(
                out,
                cap as usize,
                c"%s".as_ptr(),
                send!(accepted.0, c"UTF8String"; Text),
            );
        }
        result
    }
}

/// # Safety
/// Called off the main thread. Non-null inputs are terminated C strings
/// that remain readable until this call returns.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn front_message(title: Text, text: Text) -> i32 {
    if G_QUIT_WAITING.load(SeqCst) != 0 {
        return CANCEL;
    }
    unsafe {
        on_main(|| {
            let response = modal(true, || {
                let quit = append(ns(c"Quit "), string_or((*dm_game_cur()).name, c"Game"));
                let a = alert(
                    string_or(title, c""),
                    string_or(text, c""),
                    &[ns(c"OK"), quit],
                );
                send!(a.0, c"setAlertStyle:", usize => 0; ());
                modal_alert_run(a.0, win())
            });
            if response == FIRST + 1 {
                dm_log(c"[dm] front end: quit from the error dialog".as_ptr());
                request_app_terminate();
            }
            1
        })
    }
}

// NSNotificationCenter copies this stack block. Only the callback pointer
// is captured. All observers of the game's window run on the main thread.
#[repr(C)]
struct ObserverBlock {
    isa: Id,
    flags: i32,
    reserved: i32,
    invoke: unsafe extern "C" fn(Id, Id),
    descriptor: *const [usize; 2],
}
unsafe fn center() -> Id {
    unsafe { send!(class(c"NSNotificationCenter"), c"defaultCenter"; Id) }
}
unsafe fn observe(name: Id, queue: Id, invoke: unsafe extern "C" fn(Id, Id)) -> Id {
    static DESC: [usize; 2] = [0, size_of::<ObserverBlock>()];
    let block = ObserverBlock {
        isa: (&raw const _NSConcreteStackBlock).cast_mut().cast(),
        flags: 0,
        reserved: 0,
        invoke,
        descriptor: &DESC,
    };
    unsafe {
        send!(center(), c"addObserverForName:object:queue:usingBlock:", Id => name, Id => win(),
            Id => queue, *const ObserverBlock => &block; Id)
    }
}

thread_local! {
    static TOLD: Cell<bool> = const { Cell::new(false) };
    static SWITCH: Cell<Option<Switch>> = const { Cell::new(None) };
}
unsafe extern "C" fn tell(_: Id) {
    if TOLD.replace(true) {
        return;
    }
    unsafe {
        let title = append(
            ns(c"The GPU stopped running "),
            string_or((*dm_game_cur()).name, c"Game"),
        );
        let info = append(
            ns(c"After a GPU error, macOS stopped running the game's GPU work, so nothing more can be drawn and the game quits. The log has the details. \
                Please report it on GitHub with python3 scripts/bug_report.py "),
            string_or(dm_game_app_title_id(), c""),
        );
        let a = alert(
            title,
            append(info, ns(c", which collects the log.")),
            &[ns(c"Quit")],
        );
        send!(a.0, c"setAlertStyle:", usize => 2; ());
        send!(app(), c"activateIgnoringOtherApps:", bool => true; ());
        modal_alert_run(a.0, win());
        exit(70)
    }
}
unsafe extern "C" fn gpu_exited(_: Id, _: Id) {
    unsafe { tell(NIL) }
}
unsafe extern "C" fn gpu_notice(_: Id) {
    unsafe {
        if send!(win(), c"styleMask"; usize) & FULLSCREEN == 0 {
            tell(NIL);
            return;
        }
        // The notification center owns its observer until process exit.
        let queue = send!(class(c"NSOperationQueue"), c"mainQueue"; Id);
        observe(NSWindowDidExitFullScreenNotification, queue, gpu_exited);
        dispatch_after_f(dispatch_time(0, THREE_SECONDS), main_queue(), NIL, tell);
        send!(win(), c"toggleFullScreen:", Id => NIL; ());
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn front_gpu_lost() {
    unsafe {
        if layer().is_null() {
            dm_log(c"[dm] FATAL GPU access revoked: macOS runs none of this process's GPU work any more".as_ptr());
            abort();
        }
        dm_log(c"[dm] front end: the GPU no longer runs the game's work; telling the player and quitting".as_ptr());
        dispatch_async_f(main_queue(), NIL, gpu_notice);
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn front_fullscreen_handoff() -> i32 {
    if G_HAS_WINDOW.load(SeqCst) == 0 {
        return -1;
    }
    if G_FS_EXITING.load(SeqCst) != 0 {
        return 0;
    }
    (G_FULLSCREEN.load(SeqCst) != 0
        || G_FS_ENTERING.load(SeqCst) != 0
        || G_FS_STARTING.load(SeqCst) != 0)
        .into()
}

// The lifecycle drain selects one handoff. The main queue owns its observer
// tokens and one semaphore reference. The waiting thread holds the other
// reference until success or until the timeout cleanup runs on the queue.
struct Switch {
    done: Id,
    exited: Owned,
    entered: Option<Owned>,
}

unsafe fn finish(reason: Option<&CStr>) {
    let Some(state) = SWITCH.take() else {
        return;
    };
    unsafe {
        let nc = center();
        send!(nc, c"removeObserver:", Id => state.exited.0; ());
        if let Some(entered) = state.entered {
            send!(nc, c"removeObserver:", Id => entered.0; ());
        }
        set_fs_exit_failed(None);
        set_fs_failed(None);
        if let Some(why) = reason {
            dm_log(
                c"[dm] front end: %s before program switch".as_ptr(),
                why.as_ptr(),
            );
            dispatch_semaphore_signal(state.done);
        }
        dispatch_release(state.done);
    }
}
unsafe extern "C" fn exited(_: Id, _: Id) {
    unsafe { finish(Some(c"left fullscreen")) }
}
unsafe extern "C" fn exit_failed() {
    unsafe { finish(Some(c"fullscreen exit was refused")) }
}
unsafe extern "C" fn entry_failed() {
    unsafe { finish(Some(c"fullscreen entry was refused")) }
}
unsafe extern "C" fn entered(_: Id, _: Id) {
    let Some(mut state) = SWITCH.take() else {
        return;
    };
    let token = state.entered.take();
    SWITCH.set(Some(state));
    if let Some(token) = token {
        unsafe {
            send!(center(), c"removeObserver:", Id => token.0; ());
            set_fs_failed(None);
            send!(win(), c"toggleFullScreen:", Id => NIL; ());
        }
    }
}
unsafe extern "C" fn begin_switch(done: Id) {
    unsafe {
        fs_cancel();
        let window = win();
        let fullscreen = !window.is_null()
            && (send!(window, c"styleMask"; usize) & FULLSCREEN != 0
                || G_FULLSCREEN.load(SeqCst) != 0);
        let entering = G_FS_ENTERING.load(SeqCst) != 0;
        let exiting = G_FS_EXITING.load(SeqCst) != 0;
        if !fullscreen && !entering && !exiting {
            dispatch_semaphore_signal(done);
            dispatch_release(done);
            return;
        }
        let exit = observe(NSWindowDidExitFullScreenNotification, NIL, exited);
        let mut state = Switch {
            done,
            exited: Owned(objc_retain(exit)),
            entered: None,
        };
        set_fs_exit_failed(Some(exit_failed));
        if exiting {
            dm_log(c"[dm] front end: waiting for fullscreen exit before program switch".as_ptr());
        } else if entering {
            dm_log(
                c"[dm] front end: waiting for fullscreen entry to leave before program switch"
                    .as_ptr(),
            );
            set_fs_failed(Some(entry_failed));
            let enter = observe(NSWindowDidEnterFullScreenNotification, NIL, entered);
            state.entered = Some(Owned(objc_retain(enter)));
        } else {
            dm_log(c"[dm] front end: leaving fullscreen before program switch".as_ptr());
        }
        SWITCH.set(Some(state));
        if !entering && !exiting {
            send!(window, c"toggleFullScreen:", Id => NIL; ());
        }
    }
}

unsafe extern "C" fn timeout(done: Id) {
    let active = SWITCH.take();
    let pending = active.as_ref().is_some_and(|s| s.done == done);
    SWITCH.set(active);
    unsafe {
        if pending {
            finish(None);
        }
        dispatch_release(done);
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn front_before_exec() {
    unsafe {
        if G_HAS_WINDOW.load(SeqCst) == 0 || send!(class(c"NSThread"), c"isMainThread"; bool) {
            return;
        }
        let done = dispatch_semaphore_create(0);
        dispatch_retain(done);
        dispatch_async_f(main_queue(), done, begin_switch);
        if dispatch_semaphore_wait(done, dispatch_time(0, THREE_SECONDS)) == 0 {
            dispatch_release(done);
        } else {
            dm_log(c"[dm] [RED] front end: fullscreen did not exit within 3 s before program switch; continuing".as_ptr());
            dispatch_async_f(main_queue(), done, timeout);
        }
    }
}
