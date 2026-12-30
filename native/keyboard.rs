// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Modal and inline SDK keyboards. Keep guest strings in UTF-16 units and
//! pass complete UTF-8 scalars to the Mac front end.
use crate::force::{Entry, service};
use std::{
    ffi::{CStr, c_char, c_void},
    ptr,
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicI32, Ordering::Relaxed},
    },
};

type Ptr = *mut c_void;
type Arg = *const c_void;
type Text = *const c_char;
type Input = unsafe extern "C" fn(Text, Text, Text, Text, i32, i32, *mut c_char, i32) -> i32;
const CANCEL: u32 = 0x29f;
const MAX: usize = 500;
const INIT_BYTES: usize = (MAX + 1) * 3 + 1;

unsafe extern "C" {
    fn dm_sdk_major() -> i32;
    fn dm_sdk_swkbd_workbuf_offset() -> usize;
    fn dm_log(format: Text, ...);
    fn dm_applet_enter(name: Text);
    fn dm_applet_leave();
    fn front_metal_layer() -> Ptr;
    fn dm_input_hold(hold: i32);
    fn front_text_input(
        title: Text,
        sub: Text,
        guide: Text,
        initial: Text,
        min: i32,
        max: i32,
        out: *mut c_char,
        cap: i32,
    ) -> i32;
    fn guest_clock_freeze_for(reason: i32, on: i32);
    fn getenv(name: Text) -> *mut c_char;
    fn snprintf(out: *mut c_char, cap: usize, format: Text, ...) -> i32;
}

#[unsafe(no_mangle)]
static g_swkbd_name_panel: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
static g_swkbd_numeric_max: AtomicI32 = AtomicI32::new(-1);
// Optional callback installed by the host before keyboard use.
#[unsafe(no_mangle)]
static mut g_swkbd_unfilter: Option<unsafe extern "C" fn() -> i32> = None;

// The source fields may end at the first zero with uninitialized space after
// it. Read only the units consumed by the decoder, including at most one
// lookahead for a surrogate pair. Both strings can be unaligned guest memory.
#[unsafe(no_mangle)]
unsafe extern "C" fn swkbd_u16_to_u8(
    src: *const u16,
    units: usize,
    out: *mut c_char,
    cap: usize,
) -> usize {
    if cap == 0 || out.is_null() {
        return 0;
    }
    let mut n = 0;
    if !src.is_null() {
        let chars = (0..units)
            .map(|i| unsafe { src.add(i).read_unaligned() })
            .take_while(|&u| u != 0);
        for c in char::decode_utf16(chars) {
            let c = c.unwrap_or(char::REPLACEMENT_CHARACTER);
            if c.len_utf8() >= cap - n {
                break;
            }
            let mut bytes = [0; 4];
            let b = c.encode_utf8(&mut bytes);
            unsafe { ptr::copy_nonoverlapping(b.as_ptr(), out.add(n).cast(), b.len()) };
            n += b.len();
        }
    }
    unsafe { out.add(n).write(0) };
    n
}

#[unsafe(no_mangle)]
unsafe extern "C" fn swkbd_u8_to_u16(
    src: Text,
    max_units: usize,
    out: *mut u16,
    cap: usize,
) -> usize {
    if cap == 0 || out.is_null() {
        return 0;
    }
    let mut p = src.cast::<u8>();
    let mut n = 0;
    let limit = max_units.min(cap - 1);
    while !p.is_null() && n < limit {
        let b = unsafe { p.read() };
        if b == 0 {
            break;
        }
        // The pinned converter consumes the available continuation bytes of
        // a truncated script argument, leaving any next lead byte in place.
        let (extra, mask) = match b {
            0..=127 => (0, 127),
            128..=223 => (1, 31),
            224..=239 => (2, 15),
            _ => (3, 7),
        };
        let mut c = u32::from(b & mask);
        p = unsafe { p.add(1) };
        for _ in 0..extra {
            let next = unsafe { p.read() };
            if next & 0xc0 != 0x80 {
                break;
            }
            c = c << 6 | u32::from(next & 63);
            p = unsafe { p.add(1) };
        }
        if c >= 0x10000 {
            if limit - n < 2 {
                break;
            }
            c -= 0x10000;
            unsafe { out.add(n).write_unaligned((0xd800 | c >> 10) as u16) };
            n += 1;
            c = 0xdc00 | (c & 0x3ff);
        }
        unsafe { out.add(n).write_unaligned(c as u16) };
        n += 1;
    }
    unsafe { out.add(n).write_unaligned(0) };
    n
}

fn scripted(text: &mut [c_char]) -> bool {
    let value = unsafe { getenv(c"DM_KBD".as_ptr()) };
    if value.is_null() {
        return false;
    }
    unsafe { snprintf(text.as_mut_ptr(), text.len(), c"%s".as_ptr(), value) };
    true
}

unsafe fn initial_text(arg: *const u8, dest: &mut [c_char; INIT_BYTES]) {
    let count = unsafe { arg.add(0x3c4).cast::<i32>().read_unaligned() };
    if count <= 0 {
        return;
    }
    let mut offset = unsafe { dm_sdk_swkbd_workbuf_offset() };
    if offset == 0 {
        // Unverified SDK boundaries must not probe a possibly shorter layout.
        offset = match unsafe { dm_sdk_major() } {
            1 => 0x3e0,
            3..=5 => 0x400,
            6..=16 => 0x4d0,
            18.. => 0x518,
            _ => {
                unsafe {
                    dm_log(c"[dm] [RED] swkbd: cannot determine ShowKeyboardArg work-buffer offset (SDK %d); skipping initial text".as_ptr(),dm_sdk_major())
                };
                return;
            }
        };
    }
    let work = unsafe { arg.add(offset).cast::<*const u8>().read_unaligned() };
    let start = unsafe { arg.add(0x3c0).cast::<i32>().read_unaligned() };
    if !work.is_null() && start >= 0 {
        unsafe {
            swkbd_u16_to_u8(
                work.add(start as usize).cast(),
                count as usize,
                dest.as_mut_ptr(),
                dest.len(),
            )
        };
    }
}

unsafe fn write_result(out: Ptr, arg: *const u8, text: Text, max: i32) {
    if out.is_null() {
        return;
    }
    // String carries the original byte capacity at +8, never the written size.
    let dst = unsafe { out.cast::<*mut u8>().read_unaligned() };
    let cap = unsafe { out.byte_add(8).cast::<usize>().read_unaligned() };
    if dst.is_null() || cap == 0 {
        return;
    }
    let utf8 = unsafe { arg.add(0x3bd).read() } != 0;
    let mut tmp = [0u16; 1003];
    let limit = if max > 0 { max as usize } else { 1002 };
    let n = unsafe { swkbd_u8_to_u16(text, limit, tmp.as_mut_ptr(), tmp.len()) };
    unsafe { dst.write_bytes(0, cap) };
    if utf8 {
        unsafe { swkbd_u16_to_u8(tmp.as_ptr(), n, dst.cast(), cap) };
    } else {
        // A one-byte buffer cannot even fit its terminator.
        let bytes = n.min((cap / 2).saturating_sub(1)) * 2;
        unsafe { ptr::copy_nonoverlapping(tmp.as_ptr().cast::<u8>(), dst, bytes) };
    }
}

fn answer_log(result: i32, text: &[c_char], cancel: &'static CStr) -> (Text, Text, Text) {
    if result > 0 {
        (c"OK '".as_ptr(), text.as_ptr(), c"'".as_ptr())
    } else {
        (cancel.as_ptr(), c"".as_ptr(), c"".as_ptr())
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn swkbd_show(out: Ptr, arg: Arg, input: Option<Input>) -> u32 {
    let arg = arg.cast::<u8>();
    if arg.is_null() {
        return CANCEL;
    }
    let mut title = [0; 65 * 3 + 1];
    let mut sub = [0; 129 * 3 + 1];
    let mut guide = [0; 257 * 3 + 1];
    let mut init = [0; INIT_BYTES];
    let mut text = [0; 1002 * 3 + 1];
    unsafe {
        swkbd_u16_to_u8(arg.add(0x24).cast(), 65, title.as_mut_ptr(), title.len());
        swkbd_u16_to_u8(arg.add(0xa6).cast(), 129, sub.as_mut_ptr(), sub.len());
        swkbd_u16_to_u8(arg.add(0x1a8).cast(), 257, guide.as_mut_ptr(), guide.len());
        initial_text(arg, &mut init);
    }
    let max = unsafe { arg.add(0x3ac).cast::<i32>().read_unaligned() };
    let min = unsafe { arg.add(0x3b0).cast::<i32>().read_unaligned() };
    let r = if scripted(&mut text) {
        1
    } else if let Some(input) = input {
        unsafe {
            input(
                title.as_ptr(),
                sub.as_ptr(),
                guide.as_ptr(),
                init.as_ptr(),
                min.max(0),
                max.max(0),
                text.as_mut_ptr(),
                text.len() as i32,
            )
        }
    } else {
        -1
    };
    text[text.len() - 1] = 0;
    g_swkbd_numeric_max.store(-1, Relaxed);
    let (label, reply, end) = answer_log(
        r,
        &text,
        if r == 0 {
            c"cancel"
        } else {
            c"no window, treated as cancel"
        },
    );
    unsafe {
        dm_log(
            c"[dm] swkbd: title '%s' initial '%s' limit %d min %d → %s%s%s".as_ptr(),
            title.as_ptr(),
            init.as_ptr(),
            max,
            min,
            label,
            reply,
            end,
        )
    };
    if r <= 0 {
        return CANCEL;
    }
    if g_swkbd_name_panel.load(Relaxed) != 0
        && let Some(f) = unsafe { g_swkbd_unfilter }
        && unsafe { f() } != 0
    {
        unsafe {
            dm_log(c"[dm] swkbd: naming panel -- turned off the game's ASCII input filter on the returned string (Chinese names allowed, see hle_charname.c)".as_ptr())
        };
    }
    unsafe { write_result(out, arg, text.as_ptr(), max) };
    0
}

unsafe extern "C" fn box_input(
    title: Text,
    sub: Text,
    guide: Text,
    initial: Text,
    min: i32,
    max: i32,
    out: *mut c_char,
    cap: i32,
) -> i32 {
    let visible = !unsafe { front_metal_layer() }.is_null();
    if visible {
        unsafe { dm_input_hold(1) };
    }
    let result = unsafe { front_text_input(title, sub, guide, initial, min, max, out, cap) };
    if visible {
        unsafe { dm_input_hold(0) };
    }
    result
}

unsafe extern "C" fn show(out: Ptr, arg: Arg) -> u32 {
    unsafe {
        dm_applet_enter(c"software keyboard".as_ptr());
        let result = swkbd_show(out, arg, Some(box_input));
        dm_applet_leave();
        result
    }
}

// Inline keyboards answer Appear on the first Calc, then ask for text on
// the second. Callbacks may re-enter the service, including finalizing it.
type Signal = Option<unsafe extern "C" fn()>;
type Notify = Option<unsafe extern "C" fn(*const InputText)>;

#[repr(C)]
#[derive(Clone, Copy)]
struct InputText {
    text: [u16; 502],
    length: i32,
    dictionary_start: i32,
    dictionary_end: i32,
    cursor: i32,
}
const _: () = {
    assert!(std::mem::offset_of!(InputText, length) == 0x3ec);
    assert!(std::mem::offset_of!(InputText, cursor) == 0x3f8);
};
impl InputText {
    const EMPTY: Self = Self {
        text: [0; 502],
        length: 0,
        dictionary_start: 0,
        dictionary_end: 0,
        cursor: 0,
    };
}

#[derive(Clone, Copy)]
enum Request {
    Idle,
    Show,
    Ask,
}

struct Keyboard {
    key: usize,
    cancel: Signal,
    ready: Signal,
    released: Signal,
    finished: Signal,
    enter: Notify,
    changed: Notify,
    request: Request,
    ready_due: bool,
    released_due: bool,
    finished_due: bool,
    max: i32,
    state: i32,
    input: InputText,
}

impl Keyboard {
    const EMPTY: Self = Self {
        key: 0,
        cancel: None,
        ready: None,
        released: None,
        finished: None,
        enter: None,
        changed: None,
        request: Request::Idle,
        ready_due: false,
        released_due: false,
        finished_due: false,
        max: 0,
        state: 0,
        input: InputText::EMPTY,
    };

    fn next(&mut self) -> ([Signal; 3], Request) {
        let mut actions = [None; 3];
        if self.ready_due {
            if self.state == 0 {
                self.state = 1;
            }
            if self.ready.is_some() {
                self.ready_due = false;
                actions[0] = self.ready;
            }
        }
        if self.released_due && self.released.is_some() {
            self.released_due = false;
            actions[1] = self.released;
        }
        if self.finished_due {
            self.finished_due = false;
            actions[2] = self.finished;
        }
        let request = self.request;
        self.request = match request {
            Request::Show => Request::Ask,
            _ => Request::Idle,
        };
        (actions, request)
    }
}

static SLOTS: Mutex<[Keyboard; 4]> = Mutex::new([const { Keyboard::EMPTY }; 4]);
fn slots() -> MutexGuard<'static, [Keyboard; 4]> {
    SLOTS.lock().unwrap_or_else(|e| e.into_inner())
}
fn locate(table: &mut [Keyboard; 4], kb: Ptr) -> Option<usize> {
    let i = table
        .iter()
        .position(|s| s.key == kb.addr())
        .or_else(|| table.iter().position(|s| s.key == 0))?;
    table[i].key = kb.addr();
    Some(i)
}
fn edit(kb: Ptr, f: impl FnOnce(&mut Keyboard)) -> bool {
    let mut table = slots();
    let Some(i) = locate(&mut table, kb) else {
        return false;
    };
    f(&mut table[i]);
    true
}

extern "C" fn initialize(kb: Ptr, _: Ptr) -> u32 {
    let registered = edit(kb, |s| {
        s.ready_due = true;
        s.input = InputText::EMPTY;
    });
    let note = if registered {
        c""
    } else {
        c"[RED] registration table full"
    };
    unsafe {
        dm_log(c"[dm] swkbd: inline keyboard Initialize %p (the host starts no applet; Appear asks for the text the way ShowKeyboard does)%s".as_ptr(),kb,note.as_ptr())
    };
    1
}
extern "C" fn finalize(kb: Ptr) {
    for s in slots().iter_mut() {
        if s.key == kb.addr() {
            *s = Keyboard::EMPTY;
        }
    }
}

macro_rules! callback {
    ($name:ident, $field:ident, $kind:ty) => {
        extern "C" fn $name(kb: Ptr, f: $kind) {
            edit(kb, |s| s.$field = f);
        }
    };
}
callback!(set_cancel, cancel, Signal);
callback!(set_ready, ready, Signal);
callback!(set_released, released, Signal);
callback!(set_finished, finished, Signal);
callback!(set_enter, enter, Notify);
callback!(set_changed, changed, Notify);

unsafe extern "C" fn appear(kb: Ptr, arg: Arg) {
    let max = if arg.is_null() {
        0
    } else {
        unsafe { arg.byte_add(0x20).cast::<i32>().read_unaligned() }
    };
    edit(kb, |s| {
        s.request = Request::Show;
        s.state = 3;
        s.max = if (1..=MAX as i32).contains(&max) {
            max
        } else {
            0
        };
    });
    unsafe {
        dm_log(
            c"[dm] swkbd: inline keyboard Appear %p (at most %d characters)".as_ptr(),
            kb,
            max,
        )
    };
}
extern "C" fn disappear(kb: Ptr) {
    edit(kb, |s| {
        s.request = Request::Idle;
        s.finished_due = true;
        if s.state != 0 {
            s.state = 1;
        }
        s.input = InputText::EMPTY;
    });
}
unsafe extern "C" fn set_text(kb: Ptr, src: Arg) {
    edit(kb, |s| {
        s.input = InputText::EMPTY;
        if !src.is_null() {
            for i in 0..MAX {
                let unit = unsafe { src.cast::<u16>().add(i).read_unaligned() };
                if unit == 0 {
                    break;
                }
                s.input.text[i] = unit;
                s.input.length += 1;
            }
            s.input.cursor = s.input.length;
        }
    });
}
extern "C" fn unset_words(kb: Ptr) -> u32 {
    edit(kb, |s| s.released_due = true);
    0
}

fn inline_input(start: &InputText, max: i32, text: &mut [c_char]) -> i32 {
    if scripted(text) {
        return 1;
    }
    let mut initial = [0; INIT_BYTES];
    let empty = c"".as_ptr();
    // Only the inline prompt pauses the guest clock. A modal keyboard
    // already runs under the host applet's focus policy.
    unsafe {
        swkbd_u16_to_u8(
            start.text.as_ptr(),
            start.length as usize,
            initial.as_mut_ptr(),
            initial.len(),
        );
        guest_clock_freeze_for(2, 1);
        let result = box_input(
            empty,
            empty,
            empty,
            initial.as_ptr(),
            0,
            max,
            text.as_mut_ptr(),
            text.len() as i32,
        );
        guest_clock_freeze_for(2, 0);
        result
    }
}

extern "C" fn calc(kb: Ptr) -> i32 {
    let mut table = slots();
    let Some(i) = locate(&mut table, kb) else {
        return 0;
    };
    let s = &mut table[i];
    let (actions, request) = s.next();
    if matches!(request, Request::Idle) && actions.iter().all(Option::is_none) {
        return s.state;
    }
    dispatch(kb, i, table, actions, request)
}

// Calc runs every frame. Reserve the prompt buffers only when a transition
// or a callback is pending, and release the lock before entering guest code.
#[inline(never)]
fn dispatch(
    kb: Ptr,
    i: usize,
    mut table: MutexGuard<'static, [Keyboard; 4]>,
    actions: [Signal; 3],
    request: Request,
) -> i32 {
    let s = &mut table[i];
    let (cancel, changed, enter, max) = (s.cancel, s.changed, s.enter, s.max);
    // Keep the payload per invocation. Concurrent prompts and nested Calc
    // calls must not overwrite an argument while guest code is reading it.
    let input = match request {
        Request::Ask => Some(std::mem::replace(&mut s.input, InputText::EMPTY)),
        Request::Show if changed.is_some() => Some(s.input),
        _ => None,
    };
    drop(table);

    for action in actions.into_iter().flatten() {
        unsafe { action() };
    }
    if !matches!(request, Request::Ask) {
        if let (Some(echo), Some(msg)) = (changed, input.as_ref()) {
            unsafe {
                dm_log(c"[dm] swkbd: inline keyboard %p answers Appear (changed-string, %d characters)".as_ptr(),kb,msg.length);
                echo(msg);
            }
        }
        let table = slots();
        return if table[i].key == kb.addr() {
            table[i].state
        } else {
            0
        };
    }
    let mut text = [0; 502 * 3 + 1];
    let result = if let (Some(_), Some(start)) = (enter, input.as_ref()) {
        inline_input(start, max, &mut text)
    } else {
        0
    };
    text[text.len() - 1] = 0;
    let reason = if enter.is_some() {
        c"cancel"
    } else {
        c"no enter callback, cancel"
    };
    let (label, reply, end) = answer_log(result, &text, reason);
    unsafe {
        dm_log(
            c"[dm] swkbd: inline keyboard %p → %s%s%s".as_ptr(),
            kb,
            label,
            reply,
            end,
        )
    };
    {
        let mut table = slots();
        if table[i].key == kb.addr() {
            table[i].state = 1;
        }
    }
    if let Some(enter) = enter
        && result > 0
    {
        let mut msg = InputText::EMPTY;
        let limit = if max > 0 { max as usize } else { MAX };
        unsafe {
            msg.length =
                swkbd_u8_to_u16(text.as_ptr(), limit, msg.text.as_mut_ptr(), msg.text.len()) as i32;
            msg.cursor = msg.length;
            if let Some(changed) = changed {
                changed(&msg);
            }
            enter(&msg);
        }
    } else if let Some(cancel) = cancel {
        unsafe { cancel() };
    }
    1
}

extern "C" fn moved(_: Ptr, _: Ptr) {}
extern "C" fn accept(_: Ptr, _: Arg) -> u32 {
    0
}
extern "C" fn unset_dict(_: Ptr) -> u32 {
    0
}
extern "C" fn ignore_integer(_: Ptr, _: i32) {}
extern "C" fn ignore_flag(_: Ptr, _: u32) {}
extern "C" fn ignore_float(_: Ptr, _: f32) {}
extern "C" fn ignore_vector(_: Ptr, _: f32, _: f32) {}
extern "C" fn touch_hit(_: Ptr, _: i32, _: i32) -> u32 {
    0
}
extern "C" fn height(_: Ptr) -> i32 {
    400
}
extern "C" fn image(_: Ptr, _: Ptr, _: usize) -> u32 {
    0
}
unsafe extern "C" fn size(_: Arg, w: *mut i32, h: *mut i32) {
    if !w.is_null() {
        unsafe { w.write_unaligned(1280) };
    }
    if !h.is_null() {
        unsafe { h.write_unaligned(720) };
    }
}

#[unsafe(link_section = "__DATA,swforce")]
#[unsafe(no_mangle)]
static feo_keyboard_services: [Entry;31] = [
service!(c"_ZN2nn5swkbd12ShowKeyboardEPNS0_6StringERKNS0_15ShowKeyboardArgE",c"software keyboard applet → host native input box (DM_KBD gives the text directly)",show(Ptr,Arg) -> u32),
service!(c"_ZN2nn5swkbd14InlineKeyboard10InitializeEPv",c"inline keyboard: no applet started (the host has no applet proxy), reports success",initialize(Ptr,Ptr) -> u32),
service!(c"_ZN2nn5swkbd14InlineKeyboard8FinalizeEv",c"inline keyboard: no applet started, nothing to close",finalize(Ptr)),
service!(c"_ZN2nn5swkbd14InlineKeyboardD1Ev",c"inline keyboard destructor: no applet started, only clears the registration",finalize(Ptr)),
service!(c"_ZN2nn5swkbd14InlineKeyboard24SetDecidedCancelCallbackEPFvvE",c"inline keyboard: records the cancel callback",set_cancel(Ptr,Signal)),
service!(c"_ZN2nn5swkbd14InlineKeyboard22SetMovedCursorCallbackEPFvPKNS0_14MovedCursorArgEE",c"inline keyboard: callbacks are recorded, never called (the keyboard never confirms / edits text / moves the cursor)",moved(Ptr,Ptr)),
service!(c"_ZN2nn5swkbd14InlineKeyboard23SetDecidedEnterCallbackEPFvPKNS0_15DecidedEnterArgEE",c"inline keyboard: records the enter callback",set_enter(Ptr,Notify)),
service!(c"_ZN2nn5swkbd14InlineKeyboard24SetChangedStringCallbackEPFvPKNS0_16ChangedStringArgEE",c"inline keyboard: records the changed-string callback",set_changed(Ptr,Notify)),
service!(c"_ZN2nn5swkbd14InlineKeyboard27SetFinishedKeyboardCallbackEPFvvE",c"inline keyboard: records the finished callback, called on the next Calc after Disappear",set_finished(Ptr,Signal)),
service!(c"_ZN2nn5swkbd14InlineKeyboard6AppearERKNS0_9AppearArgE",c"inline keyboard appears: Calc reports it shown before asking for the text",appear(Ptr,Arg)),
service!(c"_ZN2nn5swkbd14InlineKeyboard9DisappearEv",c"inline keyboard hidden: the finished callback follows on the next Calc",disappear(Ptr)),
service!(c"_ZN2nn5swkbd14InlineKeyboard4CalcEv",c"inline keyboard per-frame update: a pending Appear gets the text and the game's callbacks; returns the keyboard state",calc(Ptr) -> i32),
service!(c"_ZN2nn5swkbd14InlineKeyboard29SetFinishedInitializeCallbackEPFvvE",c"inline keyboard: records the finished-initialize callback, called on the next Calc after Initialize",set_ready(Ptr,Signal)),
service!(c"_ZN2nn5swkbd14InlineKeyboard31SetReleasedUserWordInfoCallbackEPFvvE",c"inline keyboard: records the released-user-words callback, called on the next Calc after UnsetUserWordInfo",set_released(Ptr,Signal)),
service!(c"_ZN2nn5swkbd14InlineKeyboard15SetUserWordInfoERKNS0_12UserWordInfoE",c"inline keyboard user words (sent through applet storage): the host keeps none",accept(Ptr,Arg) -> u32),
service!(c"_ZN2nn5swkbd14InlineKeyboard17UnsetUserWordInfoEv",c"inline keyboard user words released: the released callback follows on the next Calc",unset_words(Ptr) -> u32),
service!(c"_ZN2nn5swkbd14InlineKeyboard25SetCustomizedDictionariesERKNS0_23CustomizedDictionarySetE",c"inline keyboard dictionaries (applet storage): the host keeps none",accept(Ptr,Arg) -> u32),
service!(c"_ZN2nn5swkbd14InlineKeyboard27UnsetCustomizedDictionariesEv",c"inline keyboard dictionaries: none kept",unset_dict(Ptr) -> u32),
service!(c"_ZN2nn5swkbd14InlineKeyboard13SetWindowModeENS1_10WindowModeE",c"inline keyboard appearance setting (the host does not show the keyboard, ignored)",ignore_integer(Ptr,i32)),
service!(c"_ZN2nn5swkbd14InlineKeyboard14SetFooterAlphaEf",c"inline keyboard appearance setting (the host does not show the keyboard, ignored)",ignore_float(Ptr,f32)),
service!(c"_ZN2nn5swkbd14InlineKeyboard14SetKeytopAlphaEf",c"inline keyboard appearance setting (the host does not show the keyboard, ignored)",ignore_float(Ptr,f32)),
service!(c"_ZN2nn5swkbd14InlineKeyboard14SetKeytopScaleEf",c"inline keyboard appearance setting (the host does not show the keyboard, ignored)",ignore_float(Ptr,f32)),
service!(c"_ZN2nn5swkbd14InlineKeyboard18SetKeytopTranslateEff",c"inline keyboard appearance setting (the host does not show the keyboard, ignored)",ignore_vector(Ptr,f32,f32)),
service!(c"_ZN2nn5swkbd14InlineKeyboard15SetTouchEnabledEb",c"inline keyboard appearance setting (the host does not show the keyboard, ignored)",ignore_flag(Ptr,u32)),
service!(c"_ZN2nn5swkbd14InlineKeyboard26SetHardwareKeyboardEnabledEb",c"inline keyboard appearance setting (the host does not show the keyboard, ignored)",ignore_flag(Ptr,u32)),
service!(c"_ZN2nn5swkbd14InlineKeyboard26IsUsedTouchPointByKeyboardEii",c"inline keyboard touch hit test: the keyboard is never shown",touch_hit(Ptr,i32,i32) -> u32),
service!(c"_ZN2nn5swkbd14InlineKeyboard12GetMaxHeightEv",c"inline keyboard height on screen: 400 of the 720 lines (the keyboard is never shown)",height(Ptr) -> i32),
service!(c"_ZN2nn5swkbd14InlineKeyboard12SetInputTextERKNS0_9InputTextE",c"inline keyboard: set text (not shown); Appear's changed-string answer and input box initial text hold it",set_text(Ptr,Arg)),
service!(c"_ZN2nn5swkbd14InlineKeyboard12SetCursorPosEi",c"inline keyboard: set cursor (the host does not show it, ignored)",ignore_integer(Ptr,i32)),
service!(c"_ZN2nn5swkbd14InlineKeyboard8GetImageEPvm",c"inline keyboard image: none (returns false)",image(Ptr,Ptr,usize) -> u32),
service!(c"_ZNK2nn5swkbd14InlineKeyboard13GetWindowSizeEPiS2_",c"inline keyboard window size: 1280 × 720 as on hardware (no picture is ever delivered)",size(Arg,*mut i32,*mut i32)),
];
