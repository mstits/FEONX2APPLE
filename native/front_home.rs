// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Main-thread Home button handling, launcher handoff and disconnect pause.
//! Gestures and disconnect tokens follow home_quit.h. Keep transitions free
//! of AppKit calls so a synchronous notification sees the new state.
use std::{
    cell::Cell,
    ffi::{CStr, CString, c_char},
    ptr::{null, null_mut},
};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    Holding,
    Prompt,
    Settle,
    Quit,
    Menu,
    Paused,
}
use Phase::*;

const HOLD: f64 = 2.0;
const RING: f64 = 0.3;
const TAP: f64 = 0.5;
const DISCONNECT: f64 = 3.0;

#[derive(Clone, Copy)]
enum Row {
    Resume,
    Console,
    Exit,
}

#[derive(Clone, Copy, Default)]
struct Buttons {
    home: bool,
    a: bool,
    b: bool,
    up: bool,
    down: bool,
}

#[derive(Clone, Copy, Default)]
struct Home {
    phase: Phase,
    since: f64,
    last: Buttons,
    a_up: bool,
    b_up: bool,
    selected: usize,
    menu: bool,
    launcher: bool,
    hold: bool,
}

impl Home {
    fn rows(self) -> &'static [Row] {
        if self.launcher {
            &[Row::Resume, Row::Console, Row::Exit]
        } else {
            &[Row::Resume, Row::Exit]
        }
    }

    fn step(&mut self, now: f64, buttons: Buttons) {
        let Buttons {
            home,
            a,
            b,
            up,
            down,
        } = buttons;
        let pressed = home && !self.last.home;
        let moved_up = up && !self.last.up;
        let moved_down = down && !self.last.down;
        self.last = buttons;
        match self.phase {
            Idle if pressed => {
                self.phase = Holding;
                self.since = now;
            }
            Holding if !home => {
                if self.menu && now - self.since < TAP {
                    self.phase = Menu;
                    self.selected = 0;
                    self.a_up = !a;
                    self.b_up = !b;
                } else {
                    self.phase = Idle;
                }
            }
            Holding if self.hold && now - self.since >= HOLD => {
                self.phase = Prompt;
                self.a_up = !a;
                self.b_up = !b;
            }
            Menu | Prompt => {
                self.a_up |= !a;
                self.b_up |= !b;
                // A cancel wins if both buttons were pressed together.
                if (b && self.b_up) || pressed {
                    self.phase = Settle;
                } else if a && self.a_up {
                    self.phase = if self.phase == Prompt {
                        Quit
                    } else {
                        match self.rows()[self.selected] {
                            Row::Resume => Settle,
                            Row::Console => Paused,
                            Row::Exit => {
                                self.a_up = false;
                                self.b_up = !b;
                                Prompt
                            }
                        }
                    };
                } else if self.phase == Menu {
                    if moved_up && !moved_down && self.selected > 0 {
                        self.selected -= 1;
                    } else if moved_down && !moved_up && self.selected + 1 < self.rows().len() {
                        self.selected += 1;
                    }
                }
            }
            Settle if !home && !a && !b => self.phase = Idle,
            _ => {}
        }
    }

    fn ring(self, now: f64) -> Option<f64> {
        let fill = (now - self.since - RING) / (HOLD - RING);
        (self.phase == Holding && self.hold && fill >= 0.).then(|| fill.min(1.))
    }

    fn cancel(&mut self) {
        self.phase = Idle;
        self.last.home = true;
    }
}

#[derive(Clone, Copy, Default)]
struct Disconnect {
    enabled: bool,
    had_pad: bool,
    pending: bool,
    paused: bool,
    generation: u64,
}

#[derive(PartialEq, Eq)]
enum Action {
    None,
    Arm(u64),
    Resume,
}

impl Disconnect {
    fn update(&mut self, count: i32) -> Action {
        if self.enabled {
            if count > 0 {
                self.had_pad = true;
                let paused = self.paused;
                self.clear();
                if paused {
                    return Action::Resume;
                }
            } else if self.had_pad && !self.pending && !self.paused {
                self.pending = true;
                self.generation = self.generation.wrapping_add(1);
                return Action::Arm(self.generation);
            }
        }
        Action::None
    }

    fn due(&mut self, token: u64, count: i32) -> bool {
        if !self.enabled || !self.pending || self.generation != token || self.paused {
            return false;
        }
        self.clear();
        self.paused = count <= 0;
        self.paused
    }

    fn clear(&mut self) {
        if self.pending || self.paused {
            self.generation = self.generation.wrapping_add(1);
        }
        self.pending = false;
        self.paused = false;
    }
}

use crate::{
    front::{Rect, app, class, modal, ns, win},
    front_input::{display_awake, focus_sync, input_sync, pad_enabled},
    front_view::{G_MOUSE_DOWN, request_app_terminate},
    metal_library::{Id, Owned, objc_msgSend, sel_registerName, send},
    profile::Game,
    touch::dm_touch_set,
};

type Text = *const c_char;
const NIL: Id = null_mut();

unsafe extern "C" {
    fn dm_game_cur() -> *const Game;
    fn dm_mac_l10n_apply_hq_texts(env: Text, out: *mut [c_char; 256], game: Text);
    fn dm_log(format: Text, ...);
    fn dm_focus_set(state: i32);
    fn dm_audio_suspend(on: i32);
    fn dm_gfx_suspend(on: i32);
    fn front_controllers_quit_prompt(on: i32);
    fn front_controllers_connected_count() -> i32;
    fn front_controllers_quit_buttons(
        home: *mut i32,
        a: *mut i32,
        b: *mut i32,
        can: *mut i32,
    ) -> Id;
    fn front_controllers_menu_dirs(up: *mut i32, down: *mut i32);
    fn feo_hq_menu_view_click(
        bounds: Rect,
        title: Id,
        labels: Id,
        selected: isize,
        symbol: Id,
        click: *const Block,
    ) -> Id;
    fn feo_hq_card_view(
        bounds: Rect,
        title: Id,
        note: Id,
        quit: Id,
        cancel: Id,
        a: Id,
        b: Id,
        primary: i32,
    ) -> Id;
    fn feo_hq_hold_view(bounds: Rect, label: Id, ring: *mut Id) -> Id;
    fn feo_hq_hold_set(ring: Id, fill: f64);

    fn getenv(key: Text) -> *mut c_char;
    fn getpid() -> i32;
    fn objc_retain(object: Id) -> Id;
    fn objc_release(object: Id);
    fn CACurrentMediaTime() -> f64;
    static _NSConcreteStackBlock: [Id; 32];
    static _dispatch_main_q: u8;
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_after_f(when: u64, queue: Id, context: Id, callback: unsafe extern "C" fn(Id));
    static NSWindowDidExitFullScreenNotification: Id;
    static NSApplicationDidBecomeActiveNotification: Id;
    static NSApplicationDidUnhideNotification: Id;
}

macro_rules! log {
    ($fmt:literal $(, $arg:expr)* $(,)?) => { dm_log($fmt.as_ptr() $(, $arg)*) };
}

// AppKit copies stack blocks for notifications, timers and animation callbacks.
// The copy owns the captured NSView until the last callback releases it.
#[repr(C)]
struct Descriptor {
    reserved: usize,
    size: usize,
    copy: unsafe extern "C" fn(*mut Block, *const Block),
    dispose: unsafe extern "C" fn(*const Block),
}
#[repr(C)]
struct Block {
    isa: Id,
    flags: i32,
    reserved: i32,
    invoke: *const std::ffi::c_void,
    descriptor: *const Descriptor,
    view: Id,
    visible: bool,
    duration: f64,
}
impl Block {
    fn new(invoke: *const std::ffi::c_void) -> Self {
        unsafe extern "C" fn copy(_: *mut Block, src: *const Block) {
            unsafe {
                objc_retain((*src).view);
            }
        }
        unsafe extern "C" fn dispose(block: *const Block) {
            unsafe { objc_release((*block).view) }
        }
        static DESCRIPTOR: Descriptor = Descriptor {
            reserved: 0,
            size: size_of::<Block>(),
            copy,
            dispose,
        };
        Self {
            isa: (&raw const _NSConcreteStackBlock).cast_mut().cast(),
            flags: 1 << 25, // BLOCK_HAS_COPY_DISPOSE
            reserved: 0,
            invoke,
            descriptor: &DESCRIPTOR,
            view: NIL,
            visible: false,
            duration: 0.,
        }
    }
}

pub(crate) unsafe fn fade(view: Id, visible: bool, duration: f64) {
    unsafe extern "C" fn animate(block: *const Block, context: Id) {
        unsafe {
            send!(context,c"setDuration:", f64 => (*block).duration; ());
            let animator = send!((*block).view, c"animator"; Id);
            send!(animator, c"setAlphaValue:", f64 => if (*block).visible {1.} else {0.}; ());
        }
    }
    unsafe extern "C" fn complete(block: *const Block) {
        unsafe {
            if !(*block).visible {
                send!((*block).view, c"removeFromSuperview"; ());
            }
        }
    }
    if view.is_null() {
        return;
    }
    unsafe {
        if visible {
            send!(view, c"setAlphaValue:", f64 => 0.; ());
        }
        let group = Block {
            view,
            visible,
            duration,
            ..Block::new(animate as _)
        };
        let done = Block {
            view,
            visible,
            ..Block::new(complete as _)
        };
        send!(class(c"NSAnimationContext"), c"runAnimationGroup:completionHandler:",
            *const Block => &group, *const Block => &done; ());
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn hq_fade(view: Id, visible: bool) {
    unsafe { fade(view, visible, 0.18) }
}

// These slots hold +1 references. The old view can be detached or animated
// while its replacement takes over the slot, including during a callback.
unsafe fn replace(slot: *mut Id, value: Id) {
    unsafe {
        let old = slot.replace(objc_retain(value));
        objc_release(old);
    }
}

thread_local! {
    static HOME: Cell<Home> = Cell::default();
    static DC: Cell<Disconnect> = Cell::default();
}
static mut SUSPENDED: bool = false;
static mut BUSY: bool = false;
static mut TIMER: Id = NIL;
static mut HOLD_VIEW: Id = NIL;
static mut HOLD_RING: Id = NIL;
static mut MENU_VIEW: Id = NIL;
static mut MENU_SELECTION: usize = usize::MAX;
static mut PROMPT_VIEW: Id = NIL;
static mut TEXT: [[c_char; 256]; 8] = [[0; 256]; 8];

pub(crate) unsafe fn hq_prompting() -> bool {
    HOME.get().phase == Prompt
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dc_paused() -> bool {
    DC.get().paused
}

fn clear_disconnect() {
    let mut dc = DC.get();
    dc.clear();
    DC.set(dc);
}

fn env_is(name: &CStr, value: &CStr) -> bool {
    unsafe {
        let ptr = getenv(name.as_ptr());
        !ptr.is_null() && CStr::from_ptr(ptr) == value
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn hq_start() {
    let h = Home {
        hold: !env_is(c"DM_HOME_QUIT", c"0"),
        menu: !env_is(c"DM_HOME_MENU", c"0"),
        launcher: env_is(c"DM_HOME_MENU_LAUNCHER", c"1"),
        ..Home::default()
    };
    let dc = Disconnect {
        enabled: !env_is(c"DM_DISCONNECT_PAUSE", c"0"),
        ..Disconnect::default()
    };
    HOME.set(h);
    DC.set(dc);
    unsafe {
        let game = (*dm_game_cur()).name;
        let env = getenv(c"DM_HOME_QUIT_TEXT".as_ptr());
        let lines = if env.is_null() {
            &[][..]
        } else {
            CStr::from_ptr(env).to_bytes()
        };
        let mut labels = [[0; 256]; 8];
        let mut fields = lines.split(|&b| b == b'\n');
        for (i, row) in labels.iter_mut().enumerate() {
            let mut field = fields.next().unwrap_or_default();
            if i == 7 && field.is_empty() && !game.is_null() {
                field = CStr::from_ptr(game).to_bytes();
            }
            std::ptr::copy_nonoverlapping(
                field.as_ptr(),
                row.as_mut_ptr().cast(),
                field.len().min(255),
            );
        }
        // Localization fills missing or blank rows 0..7, leaving the eighth
        // (the Home menu title) as supplied above.
        dm_mac_l10n_apply_hq_texts(env, labels.as_mut_ptr(), game);
        TEXT = labels;
        log!(
            c"[dm] front end: hold the Home button to quit %s",
            if h.hold {
                c"is on"
            } else {
                c"is off (DM_HOME_QUIT=0)"
            }
            .as_ptr()
        );
        log!(
            c"[dm] front end: a short press of Home opens the Home menu %s%s",
            if h.menu {
                c"(on)"
            } else {
                c"is off (DM_HOME_MENU=0)"
            }
            .as_ptr(),
            if !h.menu {
                c""
            } else if h.launcher {
                c", with Back to console mode (DM_HOME_MENU_LAUNCHER=1)"
            } else {
                c", without Back to console mode"
            }
            .as_ptr()
        );
        log!(
            c"[dm] front end: auto-pause on controller disconnect %s",
            if dc.enabled {
                c"is on (3 s)"
            } else {
                c"is off (DM_DISCONNECT_PAUSE=0)"
            }
            .as_ptr()
        );
    }
}

unsafe fn text(index: usize) -> Id {
    // A fixed-width row can truncate a multibyte character. AppKit rejects
    // malformed UTF-8 and NSArray cannot hold a nil label.
    let label = unsafe { ns(CStr::from_ptr((&raw const TEXT[index]).cast())) };
    if label.is_null() { ns(c"") } else { label }
}

unsafe fn gamepad(holder: Id) -> Id {
    unsafe {
        let pad = send!(holder, c"extendedGamepad"; Id);
        if !pad.is_null() {
            return pad;
        }
        let pads = send!(class(c"GCController"), c"controllers"; Id);
        for i in 0..send!(pads, c"count"; usize) {
            let controller = send!(pads, c"objectAtIndex:", usize => i; Id);
            let pad = send!(controller, c"extendedGamepad"; Id);
            if !pad.is_null() {
                return pad;
            }
        }
        NIL
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn hq_log_setting() {
    static mut LOGGED: bool = false;
    unsafe {
        // Weak availability by class lookup on systems before macOS 27.
        let manager = class(c"GCControllerHomeButtonSettingsManager");
        if LOGGED || manager.is_null() || gamepad(NIL).is_null() {
            return;
        }
        LOGGED = true;
        let manager = Owned(send!(manager, c"new"; Id));
        let (mut by, mut error) = (0isize, NIL);
        let action = send!(manager.0, c"readControllerHomeButtonInAppAction:withError:",
            *mut isize => &mut by, *mut Id => &mut error; isize);
        let name = match action {
            0 => c"system",
            1 => c"app",
            2.. => c"off",
            _ => c"unavailable",
        };
        let message = if error.is_null() {
            c"".as_ptr()
        } else {
            send!(send!(error,c"localizedDescription";Id),c"UTF8String";Text)
        };
        log!(
            c"[dm] front end: Home button in apps: %s (%s)%s%s",
            name.as_ptr(),
            if by == 1 {
                c"set by the player"
            } else {
                c"the system's default"
            }
            .as_ptr(),
            if error.is_null() { c"" } else { c", " }.as_ptr(),
            message
        );
    }
}

unsafe fn tick() {
    unsafe extern "C" fn timer(_: *const Block, _: Id) {
        unsafe { front_home_poll() }
    }
    unsafe {
        let h = HOME.get();
        let want = (h.hold || h.menu || dc_paused() || h.phase == Settle)
            && matches!(h.phase, Holding | Prompt | Menu | Settle);
        if want && TIMER.is_null() {
            let block = Block::new(timer as _);
            let timer = send!(class(c"NSTimer"), c"scheduledTimerWithTimeInterval:repeats:block:",
                f64 => 1./60., bool => true, *const Block => &block; Id);
            replace(&raw mut TIMER, timer);
        } else if !want && !TIMER.is_null() {
            send!(TIMER, c"invalidate"; ());
            replace(&raw mut TIMER, NIL);
        }
    }
}

unsafe fn hide_hold() {
    unsafe {
        send!(HOLD_VIEW, c"removeFromSuperview"; ());
        replace(&raw mut HOLD_VIEW, NIL);
        replace(&raw mut HOLD_RING, NIL);
    }
}

unsafe fn hide_prompt() {
    unsafe {
        hq_fade(PROMPT_VIEW, false);
        replace(&raw mut PROMPT_VIEW, NIL);
    }
}

unsafe fn hide_menu() {
    unsafe {
        hq_fade(MENU_VIEW, false);
        replace(&raw mut MENU_VIEW, NIL);
        MENU_SELECTION = usize::MAX;
    }
}

unsafe fn select_phase(next: Phase) {
    unsafe {
        let mut h = HOME.get();
        let was = h.phase;
        h.phase = next;
        if next == Menu {
            h.selected = 0;
        }
        if matches!(next, Menu | Prompt) {
            h.a_up = true;
            h.b_up = true;
        }
        HOME.set(h);
        changed(was, next, NIL);
        if next != Quit {
            tick();
        }
        if next == Settle {
            front_home_poll();
        }
    }
}

unsafe extern "C" fn choose(_: *const Block, idx: isize) {
    let h = HOME.get();
    if h.phase != Menu {
        return;
    }
    unsafe {
        match h.rows().get(idx as usize) {
            Some(Row::Resume) if dc_paused() => dc_resume_now(c"Resume clicked"),
            Some(Row::Resume) => select_phase(Settle),
            Some(Row::Console) => select_phase(Paused),
            Some(Row::Exit) => select_phase(Prompt),
            None => {}
        }
    }
}

unsafe fn a_symbol(pad: Id) -> Id {
    unsafe { send!(send!(pad, c"buttonA"; Id), c"sfSymbolsName"; Id) }
}

unsafe fn show_menu(holder: Id) {
    unsafe {
        let h = HOME.get();
        if !MENU_VIEW.is_null() && MENU_SELECTION == h.selected {
            return;
        }
        let labels = send!(class(c"NSMutableArray"), c"array"; Id);
        for row in h.rows() {
            let label = text(match row {
                Row::Resume => 5,
                Row::Console => 6,
                Row::Exit => 3,
            });
            send!(labels, c"addObject:", Id => label; ());
        }
        let content = send!(win(),c"contentView"; Id);
        let view = feo_hq_menu_view_click(
            send!(content,c"bounds"; Rect),
            text(7),
            labels,
            h.selected as isize,
            a_symbol(gamepad(holder)),
            &Block::new(choose as _),
        );
        send!(content,c"addSubview:", Id => view; ());
        if MENU_VIEW.is_null() {
            hq_fade(view, true);
        } else {
            send!(MENU_VIEW,c"removeFromSuperview"; ());
        }
        replace(&raw mut MENU_VIEW, view);
        MENU_SELECTION = h.selected;
    }
}

unsafe fn changed(was: Phase, now: Phase, holder: Id) {
    unsafe {
        if was == Holding {
            hide_hold();
        }
        match now {
            Prompt => {
                if was == Menu {
                    hide_menu();
                }
                front_controllers_quit_prompt(1);
                if G_MOUSE_DOWN != 0 {
                    G_MOUSE_DOWN = 0;
                    dm_touch_set(null(), 0);
                }
                focus_sync();
                let content = send!(win(),c"contentView"; Id);
                let pad = send!(holder, c"extendedGamepad"; Id);
                let a = a_symbol(if pad.is_null() { gamepad(NIL) } else { pad });
                let b = send!(send!(pad,c"buttonB"; Id), c"sfSymbolsName"; Id);
                let view = feo_hq_card_view(
                    send!(content, c"bounds"; Rect),
                    text(1),
                    text(2),
                    text(3),
                    text(4),
                    a,
                    b,
                    1,
                );
                replace(&raw mut PROMPT_VIEW, view);
                send!(content,c"addSubview:", Id => view; ());
                hq_fade(view, true);
                log!(
                    c"[dm] front end: %s, quit prompt open",
                    if was == Menu {
                        c"Quit chosen in the Home menu"
                    } else {
                        c"Home held"
                    }
                    .as_ptr()
                );
            }
            Menu => {
                front_controllers_quit_prompt(1);
                dm_focus_set(2);
                show_menu(holder);
                log!(c"[dm] front end: Home pressed, Home menu open");
            }
            Settle | Quit => {
                if dc_paused() || SUSPENDED {
                    clear_disconnect();
                    dc_suspend_set(false);
                }
                if now == Quit {
                    log!(c"[dm] front end: quit from the Home button prompt");
                    request_app_terminate();
                } else {
                    hide_prompt();
                    hide_menu();
                    focus_sync();
                    log!(
                        c"[dm] front end: %s closed, the game goes on",
                        if was == Menu {
                            c"Home menu"
                        } else {
                            c"quit prompt"
                        }
                        .as_ptr()
                    );
                }
            }
            Idle if was == Settle => front_controllers_quit_prompt(0),
            Paused => {
                hide_menu();
                bg_enter();
            }
            _ => {}
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn front_home_poll() {
    unsafe {
        let h = HOME.get();
        if !(h.hold || h.menu || dc_paused() || h.phase == Settle)
            || win().is_null()
            || !pad_enabled()
            || BUSY
        {
            return;
        }
        BUSY = true;
        let (mut home, mut a, mut b, mut can, mut up, mut down) = (0, 0, 0, 0, 0, 0);
        // A registry callback may remove the pad while the gesture is being
        // handled. Keep its +0 controller live until the last glyph lookup.
        let holder = Owned(objc_retain(front_controllers_quit_buttons(
            &mut home, &mut a, &mut b, &mut can,
        )));
        let mut h = HOME.get();
        let was = h.phase;
        if can == 0 && matches!(was, Prompt | Settle) {
            h.cancel();
            HOME.set(h);
            if was == Prompt {
                hide_prompt();
                focus_sync();
                log!(c"[dm] front end: quit prompt closed, no controller is left to answer it");
            }
            front_controllers_quit_prompt(0);
            // With both Home gestures disabled the next poll exits before
            // tick(). Retire the disconnect timer as we return to Idle.
            if !h.hold && !h.menu {
                tick();
            }
            BUSY = false;
            return;
        }
        front_controllers_menu_dirs(&mut up, &mut down);
        let now = CACurrentMediaTime();
        h.step(
            now,
            Buttons {
                home: home != 0,
                a: a != 0,
                b: b != 0,
                up: up != 0,
                down: down != 0,
            },
        );
        HOME.set(h);
        if h.phase != was {
            changed(was, h.phase, holder.0);
        } else if h.phase == Menu {
            show_menu(holder.0);
        }
        if let Some(fill) = HOME.get().ring(now) {
            if HOLD_VIEW.is_null() {
                let content = send!(win(), c"contentView"; Id);
                let mut ring = NIL;
                let view = feo_hq_hold_view(send!(content,c"bounds"; Rect), text(0), &mut ring);
                replace(&raw mut HOLD_VIEW, view);
                replace(&raw mut HOLD_RING, ring);
                send!(content, c"addSubview:", Id => view; ());
                hq_fade(view, true);
            }
            feo_hq_hold_set(HOLD_RING, fill);
        }
        tick();
        BUSY = false;
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn hq_close() {
    unsafe {
        let mut h = HOME.get();
        let was = h.phase;
        if matches!(was, Idle | Quit | Paused) || dc_paused() {
            return;
        }
        if was == Prompt {
            log!(c"[dm] front end: quit prompt closed, the window lost the focus");
        } else if was == Menu {
            log!(c"[dm] front end: Home menu closed, the window lost the focus");
        }
        h.cancel();
        HOME.set(h);
        hide_hold();
        hide_prompt();
        hide_menu();
        tick();
        if matches!(was, Prompt | Menu) {
            focus_sync();
        }
        front_controllers_quit_prompt(0);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Background {
    Playing,
    Leaving,
    Hidden,
}

static mut BG: Background = Background::Playing;
static mut WAS_FULL: bool = false;
static mut EXITING: bool = false;
static mut WANT_FULL: bool = false;
static mut GENERATION: u64 = 0;
static mut EXIT_OBSERVER: Id = NIL;
const GUARD_NS: i64 = 3_000_000_000;

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bg_active() -> bool {
    unsafe { BG != Background::Playing }
}

// Only the main queue executes these jobs. Each callback owns its captures.
fn after<F: FnOnce() + 'static>(ns: i64, callback: F) {
    unsafe extern "C" fn run<F: FnOnce()>(context: Id) {
        let callback = unsafe { Box::from_raw(context.cast::<F>()) };
        callback();
    }
    let ptr = Box::into_raw(Box::new(callback)).cast();
    unsafe {
        dispatch_after_f(
            dispatch_time(0, ns),
            (&raw const _dispatch_main_q).cast_mut().cast(),
            ptr,
            run::<F>,
        );
    }
}

fn notification(what: &str) -> Id {
    let name = CString::new(format!("org.nxnative.{what}.{}", unsafe { getpid() })).unwrap();
    ns(&name)
}

unsafe fn post(what: &str) {
    unsafe {
        let center = send!(class(c"NSDistributedNotificationCenter"), c"defaultCenter"; Id);
        send!(center,c"postNotificationName:object:userInfo:deliverImmediately:",
            Id => notification(what), Id => NIL, Id => NIL, bool => true; ());
    }
}

unsafe fn observe(
    center: Id,
    name: Id,
    object: Id,
    handler: unsafe extern "C" fn(*const Block, Id),
) -> Id {
    unsafe {
        let queue = send!(class(c"NSOperationQueue"), c"mainQueue"; Id);
        send!(center,c"addObserverForName:object:queue:usingBlock:",Id => name,
            Id => object, Id => queue, *const Block => &Block::new(handler as _); Id)
    }
}

unsafe fn clear_exit_observer() {
    unsafe {
        if !EXIT_OBSERVER.is_null() {
            let center = send!(class(c"NSNotificationCenter"), c"defaultCenter"; Id);
            send!(center,c"removeObserver:", Id => EXIT_OBSERVER; ());
            replace(&raw mut EXIT_OBSERVER, NIL);
        }
    }
}

unsafe fn full(window: Id) -> bool {
    unsafe { send!(window, c"styleMask"; usize) & (1 << 14) != 0 }
}

unsafe fn schedule_fullscreen(window: Id, generation: u64) {
    unsafe {
        let window = Owned(objc_retain(window));
        after(250_000_000, move || {
            if bg_active() || GENERATION != generation || EXITING {
                return;
            }
            WANT_FULL = false;
            if !full(window.0) {
                log!(c"[dm] front end: background: back to full screen");
                send!(window.0, c"toggleFullScreen:", Id => NIL; ());
            }
        });
    }
}

unsafe fn hide(generation: u64) {
    unsafe {
        if BG != Background::Leaving || GENERATION != generation {
            return;
        }
        let bid = getenv(c"DM_LAUNCHER_BUNDLE_ID".as_ptr());
        if !bid.is_null() && *bid != 0 {
            let bundle = ns(CStr::from_ptr(bid));
            let running = class(c"NSRunningApplication");
            let apps =
                send!(running, c"runningApplicationsWithBundleIdentifier:", Id => bundle; Id);
            let launcher = send!(apps, c"firstObject"; Id);
            if !launcher.is_null() {
                send!(app(), c"yieldActivationToApplication:", Id => launcher; ());
                let current = send!(running, c"currentApplication"; Id);
                let ok = send!(launcher, c"activateFromApplication:options:", Id => current, usize => 1; bool);
                log!(
                    c"[dm] front end: background: launcher %s %s",
                    bid,
                    if ok {
                        c"activated"
                    } else {
                        c"did not take the activation"
                    }
                    .as_ptr()
                );
            } else {
                let workspace = send!(class(c"NSWorkspace"), c"sharedWorkspace"; Id);
                let url =
                    send!(workspace,c"URLForApplicationWithBundleIdentifier:", Id => bundle; Id);
                log!(
                    c"[dm] front end: background: launcher %s is not running, %s",
                    bid,
                    if url.is_null() {
                        c"and not installed"
                    } else {
                        c"opening it"
                    }
                    .as_ptr()
                );
                if !url.is_null() {
                    let config = send!(class(c"NSWorkspaceOpenConfiguration"),c"configuration"; Id);
                    send!(workspace, c"openApplicationAtURL:configuration:completionHandler:",
                        Id => url, Id => config, Id => NIL; ());
                }
            }
        } else {
            log!(c"[dm] front end: background: no DM_LAUNCHER_BUNDLE_ID, macOS shows the app behind the game");
        }
        send!(app(), c"hide:", Id => NIL; ());
        BG = Background::Hidden;
        log!(c"[dm] front end: background: game hidden");
        log!(c"[dm] front end: paused in the background");
        post("paused");
    }
}

unsafe fn bg_enter() {
    unsafe extern "C" fn exited(_: *const Block, note: Id) {
        unsafe {
            clear_exit_observer();
            EXITING = false;
            if BG == Background::Leaving {
                hide(GENERATION);
            } else if !bg_active() && WANT_FULL {
                schedule_fullscreen(send!(note, c"object"; Id), GENERATION);
            }
        }
    }
    unsafe {
        if bg_active() {
            return;
        }
        let window = win();
        GENERATION = GENERATION.wrapping_add(1);
        let generation = GENERATION;
        let in_fs = full(window);
        BG = Background::Leaving;
        WAS_FULL = in_fs || WANT_FULL;
        WANT_FULL = false;
        log!(c"[dm] front end: Home menu: back to console mode, pausing the game");
        let suspended = SUSPENDED;
        SUSPENDED = false;
        clear_disconnect();
        hq_close();
        send!(class(c"NSCursor"), c"setHiddenUntilMouseMoves:", bool => false; ());
        display_awake(0);
        input_sync(0, 1, modal());
        dm_focus_set(3);
        if !suspended {
            dm_audio_suspend(1);
            dm_gfx_suspend(1);
        }
        log!(c"[dm] front end: background: input released, focus 3, audio and graphics suspended");
        if !in_fs && !EXITING {
            clear_exit_observer();
            hide(generation);
            return;
        }
        log!(c"[dm] front end: background: leaving full screen first");
        let already_exiting = EXITING;
        EXITING = true;
        clear_exit_observer();
        let center = send!(class(c"NSNotificationCenter"), c"defaultCenter"; Id);
        let observer = observe(
            center,
            NSWindowDidExitFullScreenNotification,
            window,
            exited,
        );
        replace(&raw mut EXIT_OBSERVER, observer);
        after(GUARD_NS, move || {
            if BG == Background::Leaving && GENERATION == generation {
                clear_exit_observer();
                EXITING = false;
                hide(generation);
            }
        });
        if !already_exiting {
            send!(window, c"toggleFullScreen:", Id => NIL; ());
        }
    }
}

unsafe fn bg_resume(why: &CStr) {
    unsafe {
        if !bg_active() {
            return;
        }
        let window = win();
        GENERATION = GENERATION.wrapping_add(1);
        let generation = GENERATION;
        let restore = WAS_FULL;
        BG = Background::Playing;
        WANT_FULL = restore;
        log!(c"[dm] front end: background: resuming (%s)", why.as_ptr());
        if send!(app(), c"isHidden"; bool) {
            send!(app(), c"unhide:", Id => NIL; ());
        }
        dm_gfx_suspend(0);
        dm_audio_suspend(0);
        dm_focus_set(2);
        let mut h = HOME.get();
        if h.phase == Paused {
            h.phase = Settle;
            h.last.home = true;
            HOME.set(h);
        }
        tick();
        send!(window, c"makeKeyAndOrderFront:", Id => NIL; ());
        if !send!(app(), c"isActive"; bool) {
            send!(app(), c"activate"; ());
        }
        if send!(window, c"isKeyWindow"; bool) && send!(app(), c"isActive"; bool) {
            if modal() == 0 {
                display_awake(1);
            }
            input_sync(1, send!(window,c"isMiniaturized";bool) as i32, modal());
            dm_focus_set(1);
            front_home_poll();
        } else {
            input_sync(
                send!(window,c"isKeyWindow";bool) as i32,
                send!(window,c"isMiniaturized";bool) as i32,
                modal(),
            );
        }
        if restore {
            if EXITING {
                // Re-enter only after AppKit finishes leaving the old Space.
                // The guard also handles a refused fullscreen transition.
                let window = Owned(objc_retain(window));
                after(GUARD_NS, move || {
                    if bg_active() || GENERATION != generation || !EXITING {
                        return;
                    }
                    clear_exit_observer();
                    EXITING = false;
                    if WANT_FULL && !full(window.0) {
                        schedule_fullscreen(window.0, generation);
                    } else {
                        WANT_FULL = false;
                    }
                });
            } else if !full(window) {
                schedule_fullscreen(window, generation);
            } else {
                WANT_FULL = false;
            }
        }
        log!(c"[dm] front end: resumed");
        post("resumed");
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bg_start() {
    unsafe extern "C" fn active(_: *const Block, _: Id) {
        unsafe {
            if BG == Background::Hidden {
                bg_resume(c"the game is active again");
            }
        }
    }
    unsafe extern "C" fn shown(_: *const Block, _: Id) {
        unsafe {
            if BG == Background::Hidden {
                bg_resume(c"the game is shown again");
            }
        }
    }
    unsafe extern "C" fn resume(_: *const Block, _: Id) {
        unsafe {
            if bg_active() {
                bg_resume(c"the launcher asked");
                return;
            }
            log!(c"[dm] front end: the launcher asked to resume, the game is not paused: bringing it to the front");
            if send!(app(), c"isHidden"; bool) {
                send!(app(), c"unhide:", Id => NIL; ());
            }
            send!(win(), c"makeKeyAndOrderFront:", Id => NIL; ());
            send!(app(), c"activate"; ());
        }
    }
    unsafe extern "C" fn quit(_: *const Block, _: Id) {
        unsafe {
            let paused = bg_active() || SUSPENDED;
            log!(
                c"[dm] front end: quit asked by the launcher%s",
                if paused {
                    c" (paused: audio and graphics resumed for the exit)"
                } else {
                    c""
                }
                .as_ptr()
            );
            if paused {
                SUSPENDED = false;
                clear_disconnect();
                dm_gfx_suspend(0);
                dm_audio_suspend(0);
            }
            request_app_terminate();
        }
    }
    unsafe {
        let center = send!(class(c"NSNotificationCenter"), c"defaultCenter"; Id);
        observe(
            center,
            NSApplicationDidBecomeActiveNotification,
            app(),
            active,
        );
        observe(center, NSApplicationDidUnhideNotification, app(), shown);
        let distributed = send!(class(c"NSDistributedNotificationCenter"), c"defaultCenter"; Id);
        observe(distributed, notification("resume"), NIL, resume);
        observe(distributed, notification("quit"), NIL, quit);
        let pid = getpid();
        log!(
            c"[dm] front end: launcher requests: org.nxnative.resume.%d and org.nxnative.quit.%d",
            pid,
            pid
        );
    }
}

unsafe fn dc_suspend_set(on: bool) {
    unsafe {
        if on == SUSPENDED {
            return;
        }
        SUSPENDED = on;
        if bg_active() || send!(win(), c"isMiniaturized"; bool) {
            return;
        }
        if on {
            dm_audio_suspend(1);
            dm_gfx_suspend(1);
        } else {
            dm_gfx_suspend(0);
            dm_audio_suspend(0);
        }
    }
}

unsafe fn dc_resume_now(why: &CStr) {
    unsafe {
        if !dc_paused() && !SUSPENDED {
            return;
        }
        clear_disconnect();
        dc_suspend_set(false);
        log!(
            c"[dm] front end: controller disconnect pause ended (%s)",
            why.as_ptr()
        );
        let mut h = HOME.get();
        if h.phase == Menu {
            if send!(win(), c"isKeyWindow"; bool) && send!(app(), c"isActive"; bool) {
                select_phase(Settle);
            } else {
                h.phase = Idle;
                HOME.set(h);
                hide_menu();
                tick();
                front_controllers_quit_prompt(0);
                if !bg_active() && !send!(win(),c"isMiniaturized"; bool) {
                    dm_focus_set(2);
                }
            }
        } else if !bg_active() && !send!(win(),c"isMiniaturized"; bool) {
            if h.phase == Prompt {
                dm_focus_set(2);
            } else if send!(win(), c"isKeyWindow"; bool) && send!(app(), c"isActive"; bool) {
                dm_focus_set(1);
            }
        }
    }
}

pub(crate) unsafe fn dc_handle_key(key: u16, down: i32) -> i32 {
    unsafe {
        if hq_prompting() {
            if down != 0 {
                match key {
                    53 => select_phase(Settle),
                    36 => select_phase(Quit),
                    _ => {}
                }
            }
            return 1;
        }
        if !dc_paused() {
            return 0;
        }
        if down != 0 && matches!(key, 53 | 36 | 49) {
            dc_resume_now(c"keyboard resume");
        }
        1
    }
}

unsafe fn disconnect_due(token: u64) {
    unsafe {
        if win().is_null()
            || bg_active()
            || send!(win(),c"isMiniaturized"; bool)
            || matches!(HOME.get().phase, Quit | Paused)
        {
            let mut dc = DC.get();
            if dc.pending && dc.generation == token {
                dc.clear();
                DC.set(dc);
            }
            return;
        }
        let count = front_controllers_connected_count();
        let mut dc = DC.get();
        let pause = dc.due(token, count);
        DC.set(dc);
        if pause {
            log!(
                c"[dm] front end: all controllers disconnected for %.0f s, pausing the game",
                DISCONNECT
            );
            if !matches!(HOME.get().phase, Menu | Prompt) {
                select_phase(Menu);
            }
            dm_focus_set(3);
            dc_suspend_set(true);
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dc_count_changed(count: i32) {
    let mut dc = DC.get();
    let action = dc.update(count);
    DC.set(dc);
    unsafe {
        match action {
            Action::Arm(token) => after((DISCONNECT * 1e9) as i64, move || disconnect_due(token)),
            Action::Resume => dc_resume_now(c"controller reconnected"),
            Action::None => {}
        }
    }
}
