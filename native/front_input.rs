// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! The main run loop owns keyboard, mouse and controller prompt state.
//! Controller slot changes can immediately call back into front_cp_poll,
//! so no borrow of the prompt or keys can span a controller operation.

use crate::{
    front::{self, Point, Rect, app, class, ns, win},
    front_home, front_view,
    kbd_mac::Front,
    mapping::{
        KeyState, feo_parse_keys, key_code_bindable, key_code_modifier, key_map_default,
        key_map_fn, key_modifier_down, key_state_buttons, key_state_clear, key_state_event,
        key_state_sticks,
    },
    metal_library::{Id, Owned, objc_msgSend, sel_registerName, send},
    touch::Touch,
};
use std::{
    cell::Cell,
    ffi::{CStr, c_char, c_void},
    ptr::{null, null_mut},
    sync::mpsc::{SyncSender, sync_channel},
};

type Text = *const c_char;
type Object = *const c_void;

unsafe extern "C" {
    fn getenv(name: Text) -> *mut c_char;
    fn atoi(s: Text) -> i32;
    fn dm_log(fmt: Text, ...);
    fn dm_input_set(buttons: u64, lx: i32, ly: i32, rx: i32, ry: i32);
    fn dm_pad_set_player(p: i32, buttons: u64, lx: i32, ly: i32, rx: i32, ry: i32);
    fn dm_touch_set(t: *const Touch, n: i32);
    fn dm_focus_set(state: i32);
    fn dm_focus_now() -> i32;
    fn dm_players_reported() -> i32;
    fn front_controllers_mouse(t: *const Touch);
    fn front_controllers_window(key: i32);
    fn front_controllers_miniaturized(mini: i32);
    fn front_controllers_modal(modal: i32);
    fn front_controllers_applet(on: i32);
    fn front_controllers_applet_buttons(a: *mut i32, b: *mut i32);
    fn front_controllers_waiting() -> i32;
    fn front_controllers_kbd_slot_of(owner: Object) -> i32;
    fn front_controllers_kbd_slot_join(owner: Object, name: Text) -> i32;
    fn front_controllers_kbd_slot_leave(owner: Object, p: i32);
    fn front_controllers_reassign();
    fn kbd_hid_active() -> i32;
    fn kbd_hid_start(front: *const Front) -> i32;
    fn kbd_hid_ab(a: *mut i32, b: *mut i32);
    fn kbd_hid_reread();
    fn kbd_hid_release();
    fn kbd_hid_release_keys(clear_mods: i32);
    fn kbd_hid_waiting() -> i32;
    fn kbd_hid_should_join(down: i32, held: u32) -> i32;
    fn NSPointInRect(point: Point, rect: Rect) -> bool;
    fn feo_hq_card_view(
        bounds: Rect,
        title: Id,
        note: Id,
        done: Id,
        cancel: Id,
        a_symbol: Id,
        b_symbol: Id,
        on: i32,
    ) -> Id;
    static _dispatch_main_q: u8;
    fn dispatch_async_f(queue: Id, ctx: Id, job: unsafe extern "C" fn(Id));
    fn objc_retain(value: Id) -> Id;
}

#[repr(u32)]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    Open,
    Settle,
}

#[derive(Clone, Copy, Default)]
struct Prompt {
    phase: Phase,
    min: i32,
    max: i32,
    joined: i32,
    a_up: bool,
    b_up: bool,
    confirm: bool,
    cancel: bool,
}

impl Prompt {
    // A or B held when the prompt opens or a player joins must come
    // up before it can confirm or cancel. Simultaneous presses cancel.
    fn step(&mut self, joined: i32, waiting: i32, a: bool, b: bool) -> Option<bool> {
        if self.phase != Phase::Open {
            if !a && !b {
                self.phase = Phase::Idle;
            }
            return None;
        }
        if self.joined != joined {
            self.joined = joined;
            self.a_up = false;
            self.b_up = false;
        }
        self.a_up |= !a;
        self.b_up |= !b;
        let confirm = std::mem::take(&mut self.confirm);
        let cancel = std::mem::take(&mut self.cancel);
        let ok = if cancel || (b && self.b_up) {
            false
        } else if joined >= self.min
            && (confirm || (a && self.a_up) || (self.max > 0 && joined >= self.max) || waiting == 0)
        {
            true
        } else {
            return None;
        };
        self.phase = Phase::Settle;
        Some(ok)
    }

    // Expand raw bytes into the same 256-byte UTF-8 fields the controller
    // applet accepts. Invalid/truncated UTF-8 stays invalid for NSString.
    fn labels(&self, text: &[u8]) -> [[u8; 256]; 5] {
        const DEFAULTS: [&[u8]; 5] = [
            b"{min} players wanted",
            b"Press a button on each controller to join.",
            b"Players: {joined} of {min}",
            b"Done",
            b"Cancel",
        ];
        let values = [
            (b"{min}".as_slice(), self.min.to_string()),
            (b"{max}".as_slice(), self.max.to_string()),
            (b"{joined}".as_slice(), self.joined.to_string()),
        ];
        let mut lines = text.split(|&c| c == b'\n');
        DEFAULTS.map(|default| {
            let mut line = lines.next().filter(|s| !s.is_empty()).unwrap_or(default);
            let mut out = [0; 256];
            let mut pos = 0;
            while !line.is_empty() && pos < 255 {
                if let Some((key, value)) = values.iter().find(|(key, _)| line.starts_with(key)) {
                    let n = value.len().min(255 - pos);
                    out[pos..pos + n].copy_from_slice(&value.as_bytes()[..n]);
                    pos += n;
                    line = &line[key.len()..];
                } else {
                    out[pos] = line[0];
                    pos += 1;
                    line = &line[1..];
                }
            }
            out
        })
    }
}

#[derive(Clone, Copy)]
struct Input {
    background: bool,
    key: bool,
    mini: bool,
    modal: bool,
}

impl Input {
    fn keyboard(self) -> bool {
        self.key && !self.mini && !self.modal
    }
}

#[unsafe(no_mangle)]
pub(crate) static mut G_FOCUS_KEEP: i32 = 0;
static KEYBOARD_OWNER: u8 = 0;
// Main-thread storage. The HID callback table borrows the map for its
// lifetime. KeyState contains only integer fields, all zero when released.
static mut KEYS: [i8; 128] = [-1; 128];
static mut STATE: KeyState = unsafe { std::mem::zeroed() };

struct Card {
    view: Owned,
    joined: i32,
    enabled: bool,
}

thread_local! {
    static ROUTING: Cell<Input> = const { Cell::new(Input {
        background: false, key: true, mini: false, modal: false,
    }) };
    static ACTIVITY: Cell<Option<Owned>> = const { Cell::new(None) };
    static MERGE: Cell<bool> = const { Cell::new(false) };
    static SEPARATE: Cell<bool> = const { Cell::new(false) };
    static SLOT: Cell<i32> = const { Cell::new(-1) };
    static PROMPT: Cell<Prompt> = Cell::new(Prompt::default());
    static CARD: Cell<Option<Card>> = const { Cell::new(None) };
    static REPLY: Cell<Option<SyncSender<i32>>> = const { Cell::new(None) };
}

pub(crate) unsafe fn keyboard_enabled() -> bool {
    ROUTING.get().keyboard()
}

pub(crate) unsafe fn pad_enabled() -> bool {
    let state = ROUTING.get();
    (state.background || state.key) && !state.mini && !state.modal
}

pub(crate) unsafe fn merged() -> bool {
    MERGE.get()
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn init_input(background: i32, key: i32, mini: i32) {
    ROUTING.set(Input {
        background: background != 0,
        key: key != 0,
        mini: mini != 0,
        modal: false,
    });
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn front_game_input() {
    unsafe {
        let window = win();
        if !send!(window, c"isKeyWindow"; bool) || !send!(app(), c"isActive"; bool) {
            return;
        }
        let view = send!(window, c"contentView"; Id);
        let point = send!(window, c"mouseLocationOutsideOfEventStream"; Point);
        let local = send!(view, c"convertPoint:fromView:", Point => point, Id => null_mut(); Point);
        if NSPointInRect(local, send!(view, c"bounds"; Rect)) {
            send!(class(c"NSCursor"), c"setHiddenUntilMouseMoves:", bool => true; ());
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn display_awake(on: i32) {
    const DISABLE_DISPLAY_IDLE_SLEEP: u64 = 1 << 40;
    unsafe {
        match (on != 0, ACTIVITY.take()) {
            (true, None) => {
                let process = send!(class(c"NSProcessInfo"), c"processInfo"; Id);
                let activity = send!(process, c"beginActivityWithOptions:reason:",
                    u64 => DISABLE_DISPLAY_IDLE_SLEEP, Id => ns(c"NxNative active game window"); Id);
                if !activity.is_null() {
                    ACTIVITY.set(Some(Owned(objc_retain(activity))));
                }
            }
            (false, Some(token)) => {
                let process = send!(class(c"NSProcessInfo"), c"processInfo"; Id);
                send!(process, c"endActivity:", Id => token.0; ());
            }
            (_, state) => ACTIVITY.set(state),
        }
    }
}

unsafe fn push() {
    unsafe {
        let held = STATE.held;
        let (mut lx, mut ly, mut rx, mut ry) = (0, 0, 0, 0);
        key_state_sticks(held, &mut lx, &mut ly, &mut rx, &mut ry);
        let buttons = key_state_buttons(held);
        if !SEPARATE.get() {
            dm_input_set(buttons, lx, ly, rx, ry);
        } else if SLOT.get() >= 0 {
            dm_pad_set_player(SLOT.get(), buttons, lx, ly, rx, ry);
        }
    }
}

unsafe fn release_keys() {
    unsafe {
        key_state_clear(&raw mut STATE);
        push();
        kbd_hid_release();
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn input_sync(key: i32, mini: i32, modal: i32) {
    let state = Input {
        background: ROUTING.get().background,
        key: key != 0,
        mini: mini != 0,
        modal: modal != 0,
    };
    let old = ROUTING.replace(state);
    unsafe {
        if old.keyboard() && !state.keyboard() {
            release_keys();
            let previous = front_view::G_MOUSE_DOWN;
            front_view::G_MOUSE_DOWN = 0;
            if previous >= 2 {
                dm_touch_set(null(), 0);
            }
            front_controllers_mouse(null());
        } else if !old.keyboard() && state.keyboard() {
            kbd_hid_reread();
        }
        front_controllers_window(key);
        front_controllers_miniaturized(mini);
        front_controllers_modal(modal);
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn focus_sync() {
    let state = ROUTING.get();
    unsafe {
        let current = dm_focus_now();
        let focus = if state.mini {
            3
        } else if front_home::hq_prompting() {
            2
        } else if state.key || G_FOCUS_KEEP != 0 || (state.modal && current == 1) {
            1
        } else {
            2
        };
        dm_focus_set(focus);
    }
}

pub(crate) unsafe fn input_modal_begin() {
    unsafe {
        send!(class(c"NSCursor"), c"setHiddenUntilMouseMoves:", bool => false; ());
        display_awake(0);
        front::set_modal(1);
        input_sync(
            send!(win(), c"isKeyWindow"; bool).into(),
            send!(win(), c"isMiniaturized"; bool).into(),
            1,
        );
        front_home::hq_close();
        front_controllers_mouse(null());
        front::sync_hold();
    }
}

pub(crate) unsafe fn input_modal_end() {
    unsafe {
        front::set_modal(0);
        let key = send!(win(), c"isKeyWindow"; bool).into();
        let mini = send!(win(), c"isMiniaturized"; bool).into();
        display_awake(key);
        input_sync(key, mini, 0);
        focus_sync();
        front::sync_hold();
    }
}

unsafe extern "C" fn bad_binding(entry: Text, len: usize) {
    use std::io::Write;
    let bytes = unsafe { std::slice::from_raw_parts(entry.cast::<u8>(), len.min(128)) };
    let mut stderr = std::io::stderr().lock();
    let _ = stderr.write_all(b"[dm] [RED] input map: '");
    let _ = stderr.write_all(bytes);
    let _ = stderr.write_all(b"' is not <name>=<value>, left out\n");
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn init_bindings(keys: Text) {
    unsafe {
        key_map_default(&raw mut KEYS);
        key_state_clear(&raw mut STATE);
        feo_parse_keys(&raw mut KEYS, keys, Some(bad_binding));
    }
}

unsafe fn join_keyboard() -> i32 {
    // Joining synchronously polls the prompt, before this slot is assigned.
    let slot = unsafe {
        front_controllers_kbd_slot_join((&raw const KEYBOARD_OWNER).cast(), c"keyboard".as_ptr())
    };
    SLOT.set(slot);
    slot
}

const SHIFT: u64 = 1 << 17;
const COMMAND: u64 = 1 << 20;
const FUNCTION: u64 = 1 << 23;

unsafe fn on_key(event: Id, down: i32) {
    unsafe {
        if !keyboard_enabled() {
            return;
        }
        let key = send!(event, c"keyCode"; u16);
        if front_home::dc_handle_key(key, down) != 0 || kbd_hid_active() != 0 {
            return;
        }
        let code = u32::from(key);
        let unassigned = SEPARATE.get() && SLOT.get() < 0;
        let phase = PROMPT.get().phase;
        if phase != Phase::Idle {
            if down != 0 && phase == Phase::Open {
                if !matches!(key, 36 | 53) && unassigned && key_map_fn(&raw const KEYS, code) >= 0 {
                    join_keyboard();
                    front_cp_poll();
                } else {
                    prompt_key(matches!(key, 36 | 38).into(), matches!(key, 53 | 40).into());
                }
            }
            return;
        }
        let shift = send!(event, c"modifierFlags"; u64) & SHIFT != 0;
        if key_state_event(&raw mut STATE, &raw const KEYS, code, down, shift.into()) == 0 {
            return;
        }
        if unassigned && (kbd_hid_should_join(down, STATE.held) == 0 || join_keyboard() < 0) {
            return;
        }
        if down != 0 {
            front_game_input();
        }
        push();
    }
}

unsafe fn fn_shortcut(event: Id) -> bool {
    unsafe {
        let chars = send!(event, c"charactersIgnoringModifiers"; Id);
        if send!(event, c"modifierFlags"; u64) & FUNCTION == 0
            || send!(chars, c"length"; usize) != 1
        {
            return false;
        }
        // Arrows carry the function modifier too. Only fn + a letter is
        // a Globe shortcut. Match AppKit's UTF-16 character classification.
        let letters = send!(class(c"NSCharacterSet"), c"letterCharacterSet"; Id);
        let ch = send!(chars, c"characterAtIndex:", usize => 0; u16);
        send!(letters, c"characterIsMember:", u16 => ch; bool)
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn key_event(event: Id) -> Id {
    const DOWN: usize = 10;
    const FLAGS_CHANGED: usize = 12;
    unsafe {
        if send!(event, c"window"; Id) != win() {
            return event;
        }
        let kind = send!(event, c"type"; usize);
        if kind == FLAGS_CHANGED {
            let code = u32::from(send!(event, c"keyCode"; u16));
            let flags = send!(event, c"modifierFlags"; u64);
            let down = key_modifier_down(code, flags);
            if key_code_modifier(code) != 0
                && key_code_bindable(code) != 0
                && (down == 0 || flags & COMMAND == 0)
            {
                on_key(event, down);
            }
            return event;
        }
        if kind == DOWN
            && (send!(event, c"modifierFlags"; u64) & COMMAND != 0 || fn_shortcut(event))
        {
            return event;
        }
        if !send!(event, c"isARepeat"; bool) {
            on_key(event, (kind == DOWN).into());
        }
        null_mut()
    }
}

extern "C" fn slot_of(owner: Object) -> i32 {
    unsafe { front_controllers_kbd_slot_of(owner) }
}
extern "C" fn join(owner: Object, name: Text) -> i32 {
    unsafe { front_controllers_kbd_slot_join(owner, name) }
}
extern "C" fn leave(owner: Object, p: i32) {
    unsafe { front_controllers_kbd_slot_leave(owner, p) }
}
extern "C" fn can_input() -> i32 {
    unsafe { keyboard_enabled().into() }
}
extern "C" fn prompt_phase() -> u32 {
    PROMPT.get().phase as u32
}
extern "C" fn poll() -> i32 {
    unsafe { front_cp_poll() }
}
extern "C" fn prompt_key(confirm: i32, cancel: i32) {
    let mut prompt = PROMPT.get();
    if cancel != 0 {
        prompt.cancel = true;
    } else if confirm != 0 {
        prompt.confirm = true;
    }
    PROMPT.set(prompt);
    poll();
}
extern "C" fn activity() {
    unsafe { front_game_input() }
}
extern "C" fn publish(p: i32, b: u64, lx: i32, ly: i32, rx: i32, ry: i32) {
    unsafe { dm_pad_set_player(p, b, lx, ly, rx, ry) }
}

pub(crate) unsafe fn pads_reassign() {
    if !MERGE.get() {
        unsafe {
            key_state_clear(&raw mut STATE);
            push();
            // Keep live Command/Shift state across the reassign shortcut.
            kbd_hid_release_keys(0);
            SLOT.set(-1);
            front_controllers_reassign();
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn kbd_player_start() {
    unsafe {
        let setting = getenv(c"DM_PAD_MERGE".as_ptr());
        let merge = !setting.is_null() && atoi(setting) != 0;
        MERGE.set(merge);
        let mode = getenv(c"DM_KBD_PLAYER".as_ptr());
        let mode = if merge || mode.is_null() {
            b"".as_slice()
        } else {
            CStr::from_ptr(mode).to_bytes()
        };
        let (own, separate, each) = (mode == b"own", mode == b"separate", mode == b"each");
        let independent = each
            && kbd_hid_start(&Front {
                slot_of,
                join,
                leave,
                can_input,
                prompt_phase,
                prompt_poll: poll,
                prompt_key,
                on_activity: activity,
                publish,
                keys: &raw const KEYS,
            }) != 0;
        SEPARATE.set(separate || (each && !independent));
        let description = if merge {
            c"every controller is player 1 (DM_PAD_MERGE)"
        } else if independent {
            c"each keyboard and each controller a player of its own (DM_KBD_PLAYER=each)"
        } else if SEPARATE.get() {
            c"all keyboards share one separate player, joining on first mapped key press (DM_KBD_PLAYER=separate)"
        } else if own {
            c"the keyboard is player 1, each controller a player of its own from player 2 on (DM_KBD_PLAYER=own)"
        } else {
            c"each controller is a player of its own, the keyboard plays with player 1"
        };
        dm_log(c"[dm] front end: %s".as_ptr(), description.as_ptr());
    }
}

unsafe fn buttons() -> (bool, bool) {
    let (mut a, mut b) = (0, 0);
    unsafe {
        front_controllers_applet_buttons(&mut a, &mut b);
        kbd_hid_ab(&mut a, &mut b);
    }
    (a != 0, b != 0)
}

unsafe fn waiting() -> i32 {
    if MERGE.get() {
        return 0;
    }
    let count = unsafe { front_controllers_waiting() + kbd_hid_waiting() };
    count + i32::from(SEPARATE.get() && SLOT.get() < 0)
}

unsafe fn symbols() -> (Id, Id) {
    unsafe {
        let controllers = send!(class(c"GCController"), c"controllers"; Id);
        for i in 0..send!(controllers, c"count"; usize) {
            let controller = send!(controllers, c"objectAtIndex:", usize => i; Id);
            let pad = send!(controller, c"extendedGamepad"; Id);
            if !pad.is_null() {
                let a = send!(pad, c"buttonA"; Id);
                let b = send!(pad, c"buttonB"; Id);
                return (
                    send!(a, c"sfSymbolsName"; Id),
                    send!(b, c"sfSymbolsName"; Id),
                );
            }
        }
        (null_mut(), null_mut())
    }
}

fn label(bytes: &[u8; 256]) -> Id {
    ns(CStr::from_bytes_until_nul(bytes).unwrap())
}

// A launcher line can end midway through a UTF-8 sequence at the field
// boundary. AppKit requires non-nil title and action label strings.
fn required_label(bytes: &[u8; 256]) -> Id {
    let value = label(bytes);
    if value.is_null() { ns(c"") } else { value }
}

unsafe fn show(prompt: Prompt) {
    let enabled = prompt.joined >= prompt.min;
    let previous = CARD.take();
    if previous
        .as_ref()
        .is_some_and(|card| card.joined == prompt.joined && card.enabled == enabled)
    {
        CARD.set(previous);
        return;
    }
    unsafe {
        let text = getenv(c"DM_CTRL_PROMPT_TEXT".as_ptr());
        let [title, hint, count, done, cancel] = prompt.labels(if text.is_null() {
            b""
        } else {
            CStr::from_ptr(text).to_bytes()
        });
        let mut note = label(&hint);
        let count = label(&count);
        if note.is_null() {
            note = count;
        } else if !count.is_null() {
            note = send!(note, c"stringByAppendingString:", Id => ns(c"\n"); Id);
            note = send!(note, c"stringByAppendingString:", Id => count; Id);
        }
        if note.is_null() {
            note = ns(c"");
        }
        let (a, b) = symbols();
        let parent = send!(win(), c"contentView"; Id);
        let bounds = send!(parent, c"bounds"; Rect);
        let view = feo_hq_card_view(
            bounds,
            required_label(&title),
            note,
            required_label(&done),
            required_label(&cancel),
            a,
            b,
            enabled.into(),
        );
        if let Some(card) = &previous {
            send!(card.view.0, c"removeFromSuperview"; ());
        }
        send!(parent, c"addSubview:", Id => view; ());
        if previous.is_none() {
            front_home::hq_fade(view, true);
        }
        if !view.is_null() {
            CARD.set(Some(Card {
                view: Owned(objc_retain(view)),
                joined: prompt.joined,
                enabled,
            }));
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn front_cp_poll() -> i32 {
    if PROMPT.get().phase == Phase::Idle {
        return 0;
    }
    unsafe {
        let joined = dm_players_reported();
        let (a, b) = buttons();
        let waiting = waiting();
        let mut prompt = PROMPT.get();
        let result = prompt.step(joined, waiting, a, b);
        PROMPT.set(prompt);
        if let Some(ok) = result {
            if let Some(card) = CARD.take() {
                front_home::hq_fade(card.view.0, false);
            }
            let what = if ok { c"done" } else { c"canceled" };
            dm_log(
                c"[dm] front end: controller prompt closed: %d players (%s)".as_ptr(),
                joined,
                what.as_ptr(),
            );
            if let Some(reply) = REPLY.take() {
                let _ = reply.send(ok.into());
            }
            // Without a held A or B the applet can hand input back immediately.
            prompt.step(joined, 0, a, b);
            PROMPT.set(prompt);
        } else if prompt.phase == Phase::Open {
            show(prompt);
        }
        if prompt.phase == Phase::Idle {
            front_controllers_applet(0);
            return 0;
        }
        1
    }
}

struct Request {
    min: i32,
    max: i32,
    reply: SyncSender<i32>,
}

unsafe extern "C" fn open_prompt(ctx: Id) {
    unsafe {
        let Request { min, max, reply } = *Box::from_raw(ctx.cast::<Request>());
        release_keys();
        front_controllers_mouse(null());
        front_controllers_applet(1);
        let (a, b) = buttons();
        let prompt = Prompt {
            phase: Phase::Open,
            min,
            max,
            joined: dm_players_reported(),
            a_up: !a,
            b_up: !b,
            ..Prompt::default()
        };
        REPLY.set(Some(reply));
        PROMPT.set(prompt);
        dm_log(c"[dm] front end: controller prompt open: %d to %d players wanted, %d in, %d controllers waiting to join".as_ptr(),
            min, max, prompt.joined, waiting());
        show(prompt);
        front_cp_poll();
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn front_ctrl_support(min: i32, max: i32) -> i32 {
    if front::layer().is_null() {
        return -1;
    }
    // The guest waits for its own result. A single buffered answer keeps
    // AppKit responsive even if the guest has not reached recv yet.
    let (reply, answer) = sync_channel(1);
    let request = Box::new(Request { min, max, reply });
    unsafe {
        dispatch_async_f(
            (&raw const _dispatch_main_q).cast_mut().cast(),
            Box::into_raw(request).cast(),
            open_prompt,
        );
    }
    answer.recv().unwrap_or(-1)
}
