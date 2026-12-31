// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Controller input and SDK registrations, ported from hle_hid.c. A player
//! owns its sources. An npad is the seat a game sees, possibly a split half.
//! Seat swaps therefore move input, motion, LEDs and vibration together.
use crate::force::{Entry, service};
use std::{
    ffi::{c_char, c_void},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU32, AtomicU64, Ordering::SeqCst},
    },
};
#[path = "hid_extra.rs"]
mod extra;
#[path = "hid_motion.rs"]
mod motion;
#[path = "hid_scripts.rs"]
mod scripts;

unsafe extern "C" {
    fn dm_log(fmt: *const c_char, ...);
    fn now_ns() -> u64;
    fn guest_ns() -> u64;
    fn dm_opmode() -> i32;
    fn dm_haptics_clear(player: i32);
    fn hle_bind_system_event(event: *mut c_void, auto: i32);
    fn hle_signal_bound_system_event(event: *mut c_void) -> i32;
    fn hle_signal_system_event(event: *mut c_void);
    fn dm_applet_enter(name: *const c_char);
    fn dm_applet_leave();
    fn front_ctrl_support(min: i32, max: i32) -> i32;
}

const DM_PLAYERS: usize = 8;
const DM_STICK_MAX: i32 = 32767;
const NPAD_NO1: u32 = 0;
const NPAD_HANDHELD: u32 = 0x20;
const STYLE_FULLKEY: u32 = 1;
const STYLE_HANDHELD: u32 = 2;
const STYLE_JOYDUAL: u32 = 4;
const STYLE_JOYLEFT: u32 = 8;
const STYLE_JOYRIGHT: u32 = 16;
const STYLE_JOYDUAL2: u32 = 1 << 12;
const STYLE_JOYLEFT2: u32 = 1 << 13;
const STYLE_JOYRIGHT2: u32 = 1 << 14;
const SINGLES: u32 = STYLE_JOYLEFT | STYLE_JOYRIGHT;
const SINGLES_ALL: u32 = SINGLES | STYLE_JOYLEFT2 | STYLE_JOYRIGHT2;
const OFF_RAILS: u32 = STYLE_FULLKEY | STYLE_JOYDUAL | STYLE_JOYDUAL2 | SINGLES_ALL;

const DM_BTN_A: u64 = 1;
const DM_BTN_B: u64 = 1 << 1;
const DM_BTN_X: u64 = 1 << 2;
const DM_BTN_Y: u64 = 1 << 3;
const DM_BTN_LS: u64 = 1 << 4;
const DM_BTN_RS: u64 = 1 << 5;
const DM_BTN_L: u64 = 1 << 6;
const DM_BTN_R: u64 = 1 << 7;
const DM_BTN_ZL: u64 = 1 << 8;
const DM_BTN_ZR: u64 = 1 << 9;
const DM_BTN_PLUS: u64 = 1 << 10;
const DM_BTN_MINUS: u64 = 1 << 11;
const DM_BTN_LEFT: u64 = 1 << 12;
const DM_BTN_UP: u64 = 1 << 13;
const DM_BTN_RIGHT: u64 = 1 << 14;
const DM_BTN_DOWN: u64 = 1 << 15;
const DM_BTN_LSL: u64 = 1 << 24;
const DM_BTN_LSR: u64 = 1 << 25;
const DM_BTN_RSL: u64 = 1 << 26;
const DM_BTN_RSR: u64 = 1 << 27;
const DM_BTN_SHAKE: u64 = 1 << 63;
const BTN_BITS: u64 = 0x0f00_ffff;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct NpadState {
    sampling: i64,
    buttons: u64,
    axes: [i32; 4],
    attributes: u32,
    reserved: u32,
}
const _: () = assert!(size_of::<NpadState>() == 0x28);

static SAMPLING: AtomicI64 = AtomicI64::new(1 << 16);
fn next_sample() -> i64 {
    SAMPLING.fetch_add(1, SeqCst).wrapping_add(1)
}
#[unsafe(no_mangle)]
extern "C" fn dm_input_samples() -> u64 {
    SAMPLING.load(SeqCst) as u64
}

fn pick(a: i32, b: i32) -> i32 {
    if a.unsigned_abs() >= b.unsigned_abs() {
        a
    } else {
        b
    }
}
fn combine(axes: &mut [i32], other: &[i32]) {
    for (a, &b) in axes.iter_mut().zip(other) {
        *a = pick(*a, b)
    }
}
static HOLD: AtomicI32 = AtomicI32::new(0);
static HOLD_TYPE: AtomicI32 = AtomicI32::new(0);
static PEEK: AtomicU64 = AtomicU64::new(0);

// The top half of the button word masks keys held when an applet left.
// Keep them there until the same source reports a release. Independent
// latches deliver even an entire press/release between two reads.
struct Source {
    buttons: AtomicU64,
    latch: AtomicU64,
    axes: AtomicU64,
}
impl Source {
    const fn new() -> Self {
        Self {
            buttons: AtomicU64::new(0),
            latch: AtomicU64::new(0),
            axes: AtomicU64::new(0),
        }
    }
    fn store(&self, buttons: u64, axes: [i32; 4], peek: bool) {
        let wait = |old: u64| (old >> 32) & BTN_BITS & buttons;
        let old = self
            .buttons
            .try_update(SeqCst, SeqCst, |old| {
                Some((buttons & !wait(old)) | (wait(old) << 32))
            })
            .unwrap();
        let pressed = buttons & !wait(old) & !old;
        self.latch.fetch_or(pressed, SeqCst);
        if peek {
            PEEK.fetch_or(pressed, SeqCst);
        }
        let mut word = 0;
        for (i, v) in axes.into_iter().enumerate() {
            word |= (v as u16 as u64) << (16 * i);
        }
        self.axes.store(word, SeqCst);
    }
    fn wait(&self) {
        self.buttons
            .try_update(SeqCst, SeqCst, |old| {
                Some((old & !BTN_BITS) | ((old & BTN_BITS) << 32))
            })
            .unwrap();
        self.latch.store(0, SeqCst);
    }
    fn clear(&self) {
        self.buttons.store(0, SeqCst);
        self.latch.store(0, SeqCst);
        self.axes.store(0, SeqCst);
    }
    fn axes(&self) -> [i32; 4] {
        let v = self.axes.load(SeqCst);
        std::array::from_fn(|i| (v >> (16 * i)) as i16 as i32)
    }
    fn take(&self) -> u64 {
        self.buttons.load(SeqCst) | self.latch.swap(0, SeqCst)
    }
}
static KEYBOARD: Source = Source::new();
static SCRIPT: [Source; DM_PLAYERS] = [const { Source::new() }; DM_PLAYERS];
static PAD: [Source; DM_PLAYERS] = [const { Source::new() }; DM_PLAYERS];
static JOY: [[Source; 2]; DM_PLAYERS] = [const { [const { Source::new() }; 2] }; DM_PLAYERS];
fn joy_buttons(p: usize, side: usize) -> u64 {
    JOY[p][side].buttons.load(SeqCst)
}

const SHAKE_HZ: f64 = 6.;
const SHAKE_CYCLE: u64 = (1e9 / SHAKE_HZ) as u64;
static SHAKE_T0: [AtomicU64; DM_PLAYERS] = [const { AtomicU64::new(0) }; DM_PLAYERS];
static SHAKE_END: [AtomicU64; DM_PLAYERS] = [const { AtomicU64::new(0) }; DM_PLAYERS];
static SHAKING: [AtomicBool; DM_PLAYERS] = [const { AtomicBool::new(false) }; DM_PLAYERS];
fn shake_note(p: usize) {
    let b = PAD[p].buttons.load(SeqCst)
        | SCRIPT[p].buttons.load(SeqCst)
        | if p == 0 {
            KEYBOARD.buttons.load(SeqCst)
        } else {
            0
        };
    let on = b & DM_BTN_SHAKE != 0;
    if SHAKING[p].swap(on, SeqCst) == on {
        return;
    }
    let now = unsafe { guest_ns() };
    let end = if on {
        if now >= SHAKE_END[p].load(SeqCst) {
            SHAKE_T0[p].store(now, SeqCst);
        }
        u64::MAX
    } else {
        // Finish a whole cycle even for a tap.
        let start = SHAKE_T0[p].load(SeqCst);
        let cycles = now.wrapping_sub(start) / SHAKE_CYCLE + 1;
        start.wrapping_add(cycles.wrapping_mul(SHAKE_CYCLE))
    };
    SHAKE_END[p].store(end, SeqCst);
}
#[unsafe(no_mangle)]
extern "C" fn dm_input_set(b: u64, lx: i32, ly: i32, rx: i32, ry: i32) {
    KEYBOARD.store(b, [lx, ly, rx, ry], true);
    shake_note(0);
}
#[unsafe(no_mangle)]
extern "C" fn dm_pad_set_player(p: i32, b: u64, lx: i32, ly: i32, rx: i32, ry: i32) {
    if let Some(pad) = PAD.get(p as usize) {
        pad.store(b, [lx, ly, rx, ry], true);
        shake_note(p as usize);
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_pad_set(b: u64, lx: i32, ly: i32, rx: i32, ry: i32) {
    dm_pad_set_player(0, b, lx, ly, rx, ry)
}
fn script_set_player(p: i32, b: u64, lx: i32, ly: i32, rx: i32, ry: i32) {
    if let Some(path) = SCRIPT.get(p as usize) {
        path.store(b, [lx, ly, rx, ry], true);
        shake_note(p as usize);
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_input_hold(on: i32) {
    if on != 0 {
        HOLD.fetch_add(1, SeqCst);
        return;
    }
    if HOLD.load(SeqCst) <= 0 {
        return;
    }
    KEYBOARD.wait();
    for p in 0..DM_PLAYERS {
        SCRIPT[p].wait();
        PAD[p].wait();
        for j in &JOY[p] {
            j.wait();
        }
    }
    let _ = HOLD.try_update(SeqCst, SeqCst, |h| (h > 0).then(|| h - 1));
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_input_peek(buttons: *mut u64, axes: *mut i32) {
    let mut b = KEYBOARD.buttons.load(SeqCst) | PEEK.swap(0, SeqCst);
    let mut a = KEYBOARD.axes();
    for p in 0..DM_PLAYERS {
        b |= SCRIPT[p].buttons.load(SeqCst) | PAD[p].buttons.load(SeqCst);
        let mut more = SCRIPT[p].axes();
        combine(&mut more, &PAD[p].axes());
        combine(&mut a, &more);
    }
    // SAFETY: dm_input.h requires writable buttons and four output axes.
    unsafe {
        axes.cast::<[i32; 4]>().write_unaligned(a);
        buttons.write_unaligned(b & 0xffff);
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheats_keys() -> u64 {
    let mut b = KEYBOARD.buttons.load(SeqCst);
    let mut a = [0; 4];
    for p in 0..DM_PLAYERS {
        b |= PAD[p].buttons.load(SeqCst) | SCRIPT[p].buttons.load(SeqCst);
        let mut more = PAD[p].axes();
        combine(&mut more, &SCRIPT[p].axes());
        combine(&mut a, &more);
    }
    combine(&mut a, &KEYBOARD.axes());
    (b & 0xffff) | stick_dirs(a)
}
fn stick_motion_axes() -> [i32; 2] {
    let mut axes = KEYBOARD.axes();
    combine(&mut axes, &SCRIPT[0].axes());
    let mask = pad_sources(0);
    for (p, pad) in PAD.iter().enumerate() {
        if mask >> p & 1 != 0 {
            combine(&mut axes, &pad.axes());
        }
    }
    if HOLD.load(SeqCst) != 0 {
        [0; 2]
    } else {
        [axes[2], axes[3]]
    }
}

// One nibble per npad. The low word is a permutation of the eight players,
// the high word holds 8|player when the seat carries a second half instead.
const SEATS_HOME: u64 = 0x7654_3210;
const SEATS_ALL: u64 = 0xf_0000_000f;
static SEATS: AtomicU64 = AtomicU64::new(SEATS_HOME);
static RAILS_OFF: AtomicBool = AtomicBool::new(false);
static PLAYERS: AtomicU32 = AtomicU32::new(1);
static IDS: AtomicU32 = AtomicU32::new(0x3ff);
static BENCHED: AtomicU32 = AtomicU32::new(0);
static BENCH_ONE: AtomicBool = AtomicBool::new(false);
static STYLES: AtomicU32 = AtomicU32::new(u32::MAX);
fn on_rails() -> bool {
    unsafe { dm_opmode() == 0 && !RAILS_OFF.load(SeqCst) }
}
#[unsafe(no_mangle)]
extern "C" fn hle_hid_connected_npad() -> u32 {
    if on_rails() { NPAD_HANDHELD } else { NPAD_NO1 }
}
fn seat(s: u64, id: u32) -> i32 {
    ((s >> (4 * id)) & 7) as i32
}
fn seat_player(id: u32) -> i32 {
    seat(SEATS.load(SeqCst), id)
}
fn seat_find(s: u64, p: i32) -> u32 {
    (0..8).find(|&i| seat(s, i) == p).unwrap_or(p as u32)
}
fn player_seat(p: i32) -> u32 {
    seat_find(SEATS.load(SeqCst), p)
}
fn trade(s: u64, a: u32, b: u32, mask: u64) -> u64 {
    let d = ((s >> (4 * a)) ^ (s >> (4 * b))) & mask;
    s ^ (d << (4 * a)) ^ (d << (4 * b))
}
fn move_seats(f: impl Fn(u64) -> u64) -> bool {
    SEATS
        .try_update(SeqCst, SeqCst, |s| {
            let next = f(s);
            (next != s).then_some(next)
        })
        .is_ok()
}
fn seats_home() -> bool {
    move_seats(|s| trade(s, 0, seat_find(s, 0), SEATS_ALL))
}
#[unsafe(no_mangle)]
extern "C" fn dm_player_npad(p: i32) -> u32 {
    if p <= 0 && on_rails() {
        NPAD_HANDHELD
    } else {
        player_seat(p.max(0))
    }
}
fn id_bit(id: u32) -> u32 {
    match id {
        0..=7 => 1 << id,
        NPAD_HANDHELD => 1 << 8,
        0x10 => 1 << 9,
        _ => 0,
    }
}
fn npad_id_slot(id: u32) -> i32 {
    match id {
        0..=7 => id as i32,
        0x10 => 8,
        NPAD_HANDHELD => 9,
        _ => -1,
    }
}
fn reported(p: i32) -> bool {
    let supported = IDS.load(SeqCst) & id_bit(player_seat(p)) != 0;
    if p == 0 {
        seat_player(0) == 0 || supported
    } else {
        PLAYERS.load(SeqCst) >> p & 1 != 0 && supported && BENCHED.load(SeqCst) >> p & 1 == 0
    }
}
fn unsupported_players() -> u32 {
    (1..8)
        .filter(|&p| PLAYERS.load(SeqCst) >> p & 1 != 0 && !reported(p))
        .fold(0, |mask, p| mask | (1 << p))
}
fn one_player() -> bool {
    IDS.load(SeqCst) & 0xfe == 0
}
fn merged_players() -> u32 {
    if one_player() {
        unsupported_players()
    } else if BENCH_ONE.load(SeqCst) {
        BENCHED.load(SeqCst) & PLAYERS.load(SeqCst)
    } else {
        0
    }
}
fn pad_sources(p: i32) -> u32 {
    match p {
        0 => 1 | merged_players(),
        1..=7 => 1 << p,
        _ => 0,
    }
}
fn player_of(id: u32) -> i32 {
    if id == NPAD_HANDHELD {
        return if on_rails() { 0 } else { -1 };
    }
    if id >= 8 || id == 0 && on_rails() {
        return -1;
    }
    let p = seat_player(id);
    if reported(p) { p } else { -1 }
}
const KIND_NONE: u32 = 0;
const KIND_PAD: u32 = 1;
const KIND_DUAL: u32 = 2;
const KIND_LEFT: u32 = 3;
const KIND_RIGHT: u32 = 4;
#[derive(Clone, Copy)]
struct NpadRef {
    pad: i32,
    kind: u32,
    half: bool,
}
static JOY_SIDES: [AtomicU32; 8] = [const { AtomicU32::new(0) }; 8];
static JOY_TWO: [AtomicBool; 8] = [const { AtomicBool::new(false) }; 8];
static JOY_COLOR: [[[AtomicU32; 3]; 2]; 8] =
    [const { [const { [const { AtomicU32::new(0) }; 3] }; 2] }; 8];
static JOY_PAIRED: [AtomicU32; 8] = [const { AtomicU32::new(0) }; 8];
static JOY_REPORTED: [AtomicU32; 8] = [const { AtomicU32::new(0) }; 8];
static JOY_REJOIN: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
static LR_ASSIGN: AtomicBool = AtomicBool::new(false);
static SPLIT: AtomicU32 = AtomicU32::new(0);
static SINGLE: AtomicU32 = AtomicU32::new(0);
static KEEP: [AtomicU32; 8] = [const { AtomicU32::new(0) }; 8];
fn joy_supported(p: i32) -> u32 {
    let s = STYLES.load(SeqCst);
    if JOY_TWO[p as usize].load(SeqCst) {
        s | (s >> 10 & (STYLE_JOYDUAL | SINGLES))
    } else {
        s
    }
}
fn joy_active(p: i32) -> bool {
    (0..8).contains(&p) && JOY_SIDES[p as usize].load(SeqCst) != 0 && !(p == 0 && on_rails())
}
fn joy_split(p: i32) -> bool {
    if JOY_SIDES[p as usize].load(SeqCst) != 3 || SPLIT.load(SeqCst) >> p & 1 == 0 {
        return false;
    }
    let s = joy_supported(p);
    s & SINGLES == SINGLES || s & STYLE_JOYDUAL != 0
}
fn half(s: u64, id: u32) -> i32 {
    ((s >> (32 + 4 * id)) & 15) as i32
}
fn split_npad(p: i32) -> i32 {
    let s = SEATS.load(SeqCst);
    (0..8)
        .find(|&id| half(s, id) == (8 | p))
        .filter(|&id| IDS.load(SeqCst) & id_bit(id) != 0)
        .map_or(-1, |id| id as i32)
}
fn half_on(s: u64, id: u32) -> i32 {
    let h = half(s, id);
    let p = h & 7;
    if h & 8 != 0 && joy_active(p) && joy_split(p) {
        p
    } else {
        -1
    }
}
fn single_style(sides: u32) -> u32 {
    if sides == 1 {
        STYLE_JOYLEFT
    } else {
        STYLE_JOYRIGHT
    }
}
fn npad_resolve(id: u32) -> NpadRef {
    let p = player_of(id);
    if p >= 0 {
        let mut kind = KIND_PAD;
        if joy_active(p) {
            let sides = JOY_SIDES[p as usize].load(SeqCst);
            let sup = joy_supported(p);
            if sides == 3 {
                if joy_split(p) {
                    kind = if KEEP[p as usize].load(SeqCst) == 2 {
                        KIND_RIGHT
                    } else {
                        KIND_LEFT
                    };
                } else if sup & STYLE_JOYDUAL != 0 {
                    kind = KIND_DUAL;
                }
            } else if sup & (single_style(sides) | STYLE_JOYDUAL) != 0 {
                kind = if sides == 1 { KIND_LEFT } else { KIND_RIGHT };
            }
        }
        return NpadRef {
            pad: p,
            kind,
            half: false,
        };
    }
    if id < 8 && !(id == 0 && on_rails()) && IDS.load(SeqCst) & id_bit(id) != 0 {
        let pad = half_on(SEATS.load(SeqCst), id);
        if pad >= 0 {
            let kind = if KEEP[pad as usize].load(SeqCst) == 2 {
                KIND_LEFT
            } else {
                KIND_RIGHT
            };
            return NpadRef {
                pad,
                kind,
                half: true,
            };
        }
    }
    NpadRef {
        pad: -1,
        kind: KIND_NONE,
        half: false,
    }
}
fn single_bit(r: NpadRef, id: u32) -> u32 {
    1 << if r.half { 8 + r.pad } else { seat_player(id) }
}
fn pad_style(id: u32) -> u32 {
    if id == NPAD_HANDHELD {
        return STYLE_HANDHELD;
    }
    let s = STYLES.load(SeqCst);
    [STYLE_FULLKEY, STYLE_JOYDUAL, STYLE_JOYRIGHT, STYLE_JOYLEFT]
        .into_iter()
        .find(|&b| s & b != 0)
        .unwrap_or(STYLE_FULLKEY)
}
fn single_joy_style(style: u32) -> bool {
    matches!(style, STYLE_JOYLEFT | STYLE_JOYRIGHT)
}
fn kind_style(r: NpadRef, id: u32) -> u32 {
    let style = match r.kind {
        KIND_PAD => return pad_style(id),
        KIND_DUAL => STYLE_JOYDUAL,
        KIND_LEFT | KIND_RIGHT => {
            let sup = joy_supported(r.pad);
            let side = if r.kind == KIND_LEFT {
                STYLE_JOYLEFT
            } else {
                STYLE_JOYRIGHT
            };
            let single = id < 8 && SINGLE.load(SeqCst) & single_bit(r, id) != 0;
            if sup & side != 0 && (single || sup & STYLE_JOYDUAL == 0) {
                side
            } else {
                STYLE_JOYDUAL
            }
        }
        _ => return 0,
    };
    if JOY_TWO[r.pad as usize].load(SeqCst) {
        style | ((style << 10) & STYLES.load(SeqCst))
    } else {
        style
    }
}
fn style_of(id: u32) -> u32 {
    kind_style(npad_resolve(id), id)
}

// Seat changes and event publication share one lock with vibration. Reads
// use atomics and don't block on the UI while the controller prompt is up.
struct StyleState {
    seated: u32,
    readers: [u32; 3],
    events: [usize; 9],
    told: [u32; 9],
    rumble: [u32; 2],
}
static STYLE_LOCK: Mutex<StyleState> = Mutex::new(StyleState {
    seated: 1,
    readers: [1; 3],
    events: [0; 9],
    told: [0; 9],
    rumble: [0; 2],
});
fn free_seat(s: u64, here: u32, among: u32) -> Option<u32> {
    (0..8).find(|&id| among >> id & 1 != 0 && here >> seat(s, id) & 1 == 0 && half_on(s, id) < 0)
}
impl StyleState {
    fn settle(&mut self, players: u32, bench: u32, home: u32) -> bool {
        let sup = IDS.load(SeqCst) & 255;
        let now = (players & !bench) | 1;
        let moved = move_seats(|mut s| {
            let mut here = now & self.seated;
            for p in 1..8 {
                if now >> p & 1 == 0 {
                    continue;
                }
                let at = seat_find(s, p);
                let joins = here >> p & 1 == 0;
                let wanted = if joins { u32::MAX } else { home & sup };
                let mut to = free_seat(s, here, wanted & (1 << p));
                if to.is_none() && (joins || (at != p as u32 && sup >> at & 1 == 0)) {
                    to = free_seat(s, here, sup);
                }
                if to.is_none() && joins {
                    to = free_seat(s, here, 255);
                }
                if let Some(id) = to {
                    s = trade(s, at, id, 15);
                }
                here |= 1 << p;
            }
            // A split half keeps its seat across unrelated connects and
            // disconnects. Relocate it only if a pad or style change forces it.
            for p in 0..8 {
                if !joy_active(p) || !joy_split(p) {
                    continue;
                }
                let at = (0..8).rev().find(|&id| half_on(s, id) == p);
                let taken = at.is_some_and(|id| here >> seat(s, id) & 1 != 0);
                if !taken && at.is_some_and(|id| sup >> id & 1 != 0) {
                    continue;
                }
                let to = free_seat(s, here, sup);
                if let Some(id) = at.filter(|_| taken || to.is_some()) {
                    s &= !(15 << (32 + 4 * id));
                }
                if let Some(id) = to {
                    let shift = 32 + 4 * id;
                    s = (s & !(15 << shift)) | ((8 | p as u64) << shift);
                }
            }
            s
        });
        self.seated = now;
        moved
    }
    fn sync(&mut self, home: u32) -> bool {
        self.settle(PLAYERS.load(SeqCst), BENCHED.load(SeqCst), home)
    }
}
fn seats_sync(home: u32) -> bool {
    STYLE_LOCK.lock().unwrap().sync(home)
}
fn bench_clear(mask: u32) {
    let mut state = STYLE_LOCK.lock().unwrap();
    let b = BENCHED.load(SeqCst);
    if b & mask != 0 {
        state.settle(PLAYERS.load(SeqCst), b & !mask, 0);
        BENCHED.fetch_and(!mask, SeqCst);
    }
}
fn styles_sync() {
    let mut state = STYLE_LOCK.lock().unwrap();
    state.sync(0);
    let mut readers = [0; 3];
    let mut rumble = [0; 2];
    let mut changed = 0u32;
    for (i, told) in state.told.iter_mut().enumerate() {
        let id = if i < 8 { i as u32 } else { NPAD_HANDHELD };
        let r = npad_resolve(id);
        let style = kind_style(r, id);
        let src = pad_sources(r.pad);
        for p in 0..8 {
            if src >> p & 1 == 0 {
                continue;
            }
            let who = ((r.pad + 1) as u32) << (4 * p);
            readers[0] |= who;
            if p != r.pad || r.kind != KIND_RIGHT {
                readers[1] |= who;
            }
            if p != r.pad || r.kind != KIND_LEFT {
                readers[2] |= who;
            }
        }
        if r.kind == KIND_PAD && single_joy_style(style) {
            rumble[usize::from(style == STYLE_JOYRIGHT)] |= src;
        }
        if style != *told {
            *told = style;
            changed |= 1 << i;
        }
    }
    // Discard presses of the old reader before signaling a style event.
    for p in 0..8 {
        for (i, path) in [&PAD[p], &JOY[p][0], &JOY[p][1]].into_iter().enumerate() {
            if (readers[i] ^ state.readers[i]) >> (4 * p) & 15 != 0 {
                path.latch.store(0, SeqCst);
            }
        }
    }
    state.readers = readers;
    let reset = (rumble[0] ^ state.rumble[0]) | (rumble[1] ^ state.rumble[1]);
    state.rumble = rumble;
    for p in 0..8 {
        if reset >> p & 1 != 0 {
            unsafe { dm_haptics_clear(p) }
        }
    }
    for (i, &event) in state.events.iter().enumerate() {
        if changed >> i & 1 != 0 && event != 0 {
            unsafe {
                hle_signal_bound_system_event(event as *mut c_void);
            }
        }
    }
}
fn seats_check() {
    if player_seat(0) != 0
        && !on_rails()
        && (npad_resolve(0).kind == KIND_NONE || !reported(0))
        && seats_home()
    {
        unsafe {
            dm_log(
                c"[dm] hid: No1 or player 1's swapped seat was left empty: player 1 back on No1"
                    .as_ptr(),
            );
        }
        styles_sync();
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_hid_opmode_changed() {
    RAILS_OFF.store(false, SeqCst);
    if unsafe { dm_opmode() } == 0 {
        seats_home();
    }
    styles_sync();
}
fn rails_set(off: bool) {
    if off && unsafe { dm_opmode() } != 0 || RAILS_OFF.swap(off, SeqCst) == off {
        return;
    }
    if !off {
        seats_home();
    }
    let what = if off {
        c"off the console: on No1"
    } else {
        c"back on the console: on Handheld"
    };
    unsafe {
        dm_log(
            c"[dm] hid: player 1's controller %s".as_ptr(),
            what.as_ptr(),
        );
    }
    styles_sync();
}
fn no1_supported() -> bool {
    STYLES.load(SeqCst) & OFF_RAILS != 0 && IDS.load(SeqCst) & 1 != 0
}
fn npad_swap(a: u32, b: u32) {
    if a >= 8 || b >= 8 || a == b || on_rails() {
        return;
    }
    move_seats(|s| trade(s, a, b, SEATS_ALL));
    unsafe {
        dm_log(
            c"[dm] hid: swap npads %u and %u: seat %u on No%u, seat %u on No%u".as_ptr(),
            a,
            b,
            seat_player(a) + 1,
            a + 1,
            seat_player(b) + 1,
            b + 1,
        );
    }
    styles_sync();
}
fn split_end(p: i32) {
    SPLIT.fetch_and(!(1 << p), SeqCst);
    move_seats(|mut s| {
        for id in 0..8 {
            if half(s, id) == (8 | p) {
                s &= !(15 << (32 + 4 * id));
            }
        }
        s
    });
}
#[unsafe(no_mangle)]
extern "C" fn dm_joy_npad(p: i32, side: i32) -> u32 {
    if joy_active(p) && joy_split(p) && side != i32::from(KEEP[p as usize].load(SeqCst) == 2) {
        let q = split_npad(p);
        if q >= 0 {
            return q as u32;
        }
    }
    dm_player_npad(p)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_joy_colors(p: i32, side: i32, rgb: *const u8) {
    let Some(colors) = JOY_COLOR.get(p as usize).and_then(|s| s.get(side as usize)) else {
        return;
    };
    for (i, c) in colors.iter().enumerate() {
        let color = if rgb.is_null() {
            0
        } else {
            // SAFETY: dm_input.h supplies nine bytes of RGB triplets.
            let [r, g, b] = unsafe { rgb.cast::<[u8; 3]>().add(i).read() };
            u32::from_le_bytes([r, g, b, 1])
        };
        c.store(color, SeqCst);
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_joy_attach(p: i32, flags: u32) {
    let i = p as usize;
    if i >= 8 {
        return;
    }
    let sides = flags & 3;
    JOY_TWO[i].store(flags & 4 != 0 && sides != 0, SeqCst);
    for s in 0..2 {
        if sides >> s & 1 == 0 {
            unsafe { dm_joy_colors(p, s, std::ptr::null()) }
        }
    }
    let was_split = sides != 3 && joy_split(p);
    if sides != 3 {
        JOY_REJOIN[i].store(0, SeqCst);
        split_end(p);
        SINGLE.fetch_and(!(0x100 << p), SeqCst);
    }
    if sides == 3 || sides == 0 || flags & 8 != 0 {
        JOY_PAIRED[i].store(u32::from(sides == 3), SeqCst);
    }
    JOY_REPORTED[i].fetch_and(sides, SeqCst);
    let prev = JOY_SIDES[i].swap(sides, SeqCst);
    for (side, path) in JOY[i].iter().enumerate() {
        if (prev & !sides) >> side & 1 != 0 {
            path.clear();
        }
    }
    if prev != sides {
        if matches!(sides, 1 | 2) && joy_supported(p) & single_style(sides) != 0 {
            SINGLE.fetch_or(1 << p, SeqCst);
        } else {
            SINGLE.fetch_and(!(1 << p), SeqCst);
        }
    }
    if was_split {
        seats_check();
    }
    styles_sync();
}
#[unsafe(no_mangle)]
extern "C" fn dm_joy_set(p: i32, side: i32, b: u64, x: i32, y: i32) {
    let i = p as usize;
    let Some(path) = JOY.get(i).and_then(|s| s.get(side as usize)) else {
        return;
    };
    path.store(b, [x, y, 0, 0], false);
    let left = joy_buttons(i, 0);
    let right = joy_buttons(i, 1);
    let timer = &JOY_REJOIN[i];
    if !joy_active(p)
        || !joy_split(p)
        || left & (DM_BTN_L | DM_BTN_LSL | DM_BTN_LSR) != DM_BTN_L
        || right & (DM_BTN_R | DM_BTN_RSL | DM_BTN_RSR) != DM_BTN_R
    {
        timer.store(0, SeqCst);
        return;
    }
    let immediate = LR_ASSIGN.load(SeqCst) && joy_supported(p) & STYLE_JOYDUAL != 0;
    if immediate {
        timer.store(0, SeqCst);
    } else {
        let now = unsafe { now_ns() }.max(1);
        let since = timer.load(SeqCst);
        if since == 0 {
            let _ = timer.compare_exchange(0, now, SeqCst, SeqCst);
            return;
        }
        if now.saturating_sub(since) < 3_000_000_000
            || timer.compare_exchange(since, 0, SeqCst, SeqCst).is_err()
        {
            return;
        }
    }
    if joy_assign(player_seat(p), false, 0) {
        let message = if immediate {
            c"[dm] hid: player %d's Joy-Cons: L and R in LR assignment mode, the pair is one controller again"
        } else {
            c"[dm] hid: player %d's Joy-Cons: L and R held, the pair the game split is one controller again"
        };
        unsafe {
            dm_log(message.as_ptr(), p + 1);
        }
        seats_check();
    }
}
fn note_merged() {
    static LAST: AtomicU32 = AtomicU32::new(0);
    let mask = unsupported_players();
    let one = one_player();
    let bench = BENCHED.load(SeqCst) & mask;
    let limited = BENCH_ONE.load(SeqCst);
    let key = mask | (bench << 8) | ((limited as u32) << 30) | ((one as u32) << 31);
    if LAST.swap(key, SeqCst) == key {
        return;
    }
    for p in 1..8 {
        if mask >> p & 1 == 0 {
            continue;
        }
        let id = player_seat(p);
        let from_applet = bench >> p & 1 != 0 && IDS.load(SeqCst) & id_bit(id) != 0;
        if from_applet {
            let action = if one || limited {
                c"feeds player 1"
            } else {
                c"is not used"
            };
            let message=c"[dm] hid: player %d's controller %s: the controller applet left it out (more players than the game asked for)";
            unsafe {
                dm_log(message.as_ptr(), p + 1, action.as_ptr());
            }
        } else {
            let message = if one {
                c"[dm] hid: player %d's controller feeds player 1: the game supports one player (no npad %u)"
            } else {
                c"[dm] hid: player %d's controller is not used: the game supports no npad %u"
            };
            unsafe {
                dm_log(message.as_ptr(), p + 1, id);
            }
        }
    }
}
static SCRIPT_PLAYERS: AtomicU32 = AtomicU32::new(0);
static FRONT_PLAYERS: AtomicU32 = AtomicU32::new(1);
#[unsafe(no_mangle)]
extern "C" fn dm_pad_script_player(p: i32) {
    if !(1..8).contains(&p) || SCRIPT_PLAYERS.fetch_or(1 << p, SeqCst) >> p & 1 != 0 {
        return;
    }
    unsafe {
        dm_log(
            c"[dm] DM_KEYS/DM_CTL: player %d's scripted controller connected".as_ptr(),
            p + 1,
        );
    }
    dm_pad_players(FRONT_PLAYERS.load(SeqCst));
}
#[unsafe(no_mangle)]
extern "C" fn dm_pad_players(mask: u32) {
    FRONT_PLAYERS.store(mask, SeqCst);
    let mask = (mask | 1 | SCRIPT_PLAYERS.load(SeqCst)) & 255;
    let old = {
        let mut state = STYLE_LOCK.lock().unwrap();
        state.settle(mask, BENCHED.load(SeqCst) & mask, 0);
        let old = PLAYERS.swap(mask, SeqCst);
        BENCHED.fetch_and(mask, SeqCst);
        old
    };
    for p in 1..8 {
        if (old & !mask) >> p & 1 != 0 {
            dm_pad_set_player(p, 0, 0, 0, 0, 0);
            SINGLE.fetch_and(!(1 << p), SeqCst);
            SHAKE_END[p as usize].store(0, SeqCst);
        } else if (mask & !old) >> p & 1 != 0 && player_seat(p) != p as u32 {
            unsafe {
                dm_log(
                    c"[dm] hid: player %d's controller is on No%u: No%d is taken".as_ptr(),
                    p + 1,
                    player_seat(p) + 1,
                    p + 1,
                );
            }
        }
    }
    if old & !mask != 0 {
        seats_check();
    }
    styles_sync();
    note_merged();
}

fn stick_circle(a: &mut [i32; 4]) {
    for pair in a.as_chunks_mut::<2>().0 {
        let m = f64::from(pair[0]).hypot(f64::from(pair[1]));
        if m > f64::from(DM_STICK_MAX) {
            for x in pair {
                *x = (f64::from(*x * DM_STICK_MAX) / m).round_ties_even() as i32;
            }
        }
    }
}
fn stick_dirs([x, y, u, v]: [i32; 4]) -> u64 {
    let mut b = 0;
    for (i, value) in [-x, y, x, -y, -u, v, u, -v].into_iter().enumerate() {
        if value > 0x4000 {
            b |= 1 << (16 + i);
        }
    }
    b
}
const FACE: [u64; 4] = [DM_BTN_A, DM_BTN_B, DM_BTN_X, DM_BTN_Y];
const ROTATED: [[u64; 4]; 2] = [
    [DM_BTN_DOWN, DM_BTN_LEFT, DM_BTN_RIGHT, DM_BTN_UP],
    [DM_BTN_X, DM_BTN_A, DM_BTN_Y, DM_BTN_B],
];
fn single_joy_fold(style: u32, b: u64, a: &mut [i32; 4]) -> u64 {
    const PAIRS: [[u64; 2]; 10] = [
        [DM_BTN_RIGHT, DM_BTN_A],
        [DM_BTN_DOWN, DM_BTN_B],
        [DM_BTN_UP, DM_BTN_X],
        [DM_BTN_LEFT, DM_BTN_Y],
        [DM_BTN_LS, DM_BTN_RS],
        [DM_BTN_L, DM_BTN_R],
        [DM_BTN_ZL, DM_BTN_ZR],
        [DM_BTN_MINUS, DM_BTN_PLUS],
        [DM_BTN_LSL, DM_BTN_RSL],
        [DM_BTN_LSR, DM_BTN_RSR],
    ];
    let side = usize::from(style == STYLE_JOYRIGHT);
    let horizontal = HOLD_TYPE.load(SeqCst) == 1;
    let mut folded = 0;
    for (i, pair) in PAIRS.iter().enumerate() {
        if b & (pair[0] | pair[1]) == 0 {
            continue;
        }
        folded |= if !horizontal {
            pair[side]
        } else {
            match i {
                0..=3 => ROTATED[side][i],
                5 => 0,
                _ => pair[side],
            }
        };
    }
    if horizontal {
        if b & DM_BTN_L != 0 {
            folded |= PAIRS[8][side];
        }
        if b & DM_BTN_R != 0 {
            folded |= PAIRS[9][side];
        }
    }
    let sq = |v: i32| i64::from(v).pow(2);
    let i = if sq(a[2]) + sq(a[3]) > sq(a[0]) + sq(a[1]) {
        2
    } else {
        0
    };
    let [x, y] = [a[i], a[i + 1]];
    *a = match (side, horizontal) {
        (0, false) => [x, y, 0, 0],
        (0, true) => [y, -x, 0, 0],
        (_, false) => [0, 0, x, y],
        (_, true) => [0, 0, -y, x],
    };
    folded
}
fn sideways(b: u64, side: usize) -> u64 {
    let mut result = b
        & (DM_BTN_L | DM_BTN_R | DM_BTN_ZL | DM_BTN_ZR | DM_BTN_PLUS | DM_BTN_MINUS | DM_BTN_SHAKE);
    for (src, dst) in ROTATED[side].into_iter().zip(FACE).chain([
        (DM_BTN_LSL | DM_BTN_RSL, DM_BTN_L),
        (DM_BTN_LSR | DM_BTN_RSR, DM_BTN_R),
        (DM_BTN_LS | DM_BTN_RS, DM_BTN_LS),
    ]) {
        if b & src != 0 {
            result |= dst;
        }
    }
    result
}
fn fill_slot(p: usize, a: &mut [i32; 4], shown: u32) -> u64 {
    let mut b = PAD[p].take();
    if !joy_active(p as i32) {
        combine(a, &PAD[p].axes());
        return b;
    }
    b &= DM_BTN_SHAKE;
    let sides = JOY_SIDES[p].load(SeqCst);
    if sides == 3 {
        for (side, joy) in JOY[p].iter().enumerate() {
            b |= joy.take();
            combine(&mut a[2 * side..], &joy.axes()[..2]);
        }
        return b;
    }
    let side = usize::from(sides == 2);
    let joy = &JOY[p][side];
    let buttons = joy.take();
    let [x, y, ..] = joy.axes();
    if !single_joy_style(shown) && HOLD_TYPE.load(SeqCst) == 1 {
        combine(a, &if side == 0 { [-y, x] } else { [y, -x] });
        b | sideways(buttons, side)
    } else {
        combine(a, &[x, y]);
        b | buttons
    }
}
fn fill(id: u32, style: u32) -> NpadState {
    let mut s = NpadState {
        sampling: next_sample(),
        ..Default::default()
    };
    let r = npad_resolve(id);
    let shown = kind_style(r, id);
    if shown & style == 0 || r.pad < 0 {
        return s;
    }
    let pl = r.pad as usize;
    let sources = pad_sources(r.pad);
    let held = HOLD.load(SeqCst) != 0;
    let a = &mut s.axes;
    let mut b = 0;
    const LEFT: u32 = 4;
    const RIGHT: u32 = 16;
    s.attributes = 1;
    if r.kind >= KIND_DUAL {
        if r.kind != KIND_RIGHT {
            b |= JOY[pl][0].take();
            a[..2].copy_from_slice(&JOY[pl][0].axes()[..2]);
            s.attributes |= LEFT;
        }
        if r.kind != KIND_LEFT {
            b |= JOY[pl][1].take();
            a[2..].copy_from_slice(&JOY[pl][1].axes()[..2]);
            s.attributes |= RIGHT;
        }
        // The front end also publishes a merged copy. Discard its edges.
        if pl == 0 {
            KEYBOARD.latch.store(0, SeqCst);
        }
        SCRIPT[pl].latch.store(0, SeqCst);
        for (p, pad) in PAD.iter().enumerate() {
            if sources >> p & 1 != 0 {
                pad.latch.store(0, SeqCst);
            }
        }
        b &= BTN_BITS;
    } else {
        scripts::keys_sync();
        if pl == 0 {
            b = KEYBOARD.take();
            *a = KEYBOARD.axes();
        }
        for (p, pair) in JOY.iter().enumerate() {
            if sources >> p & 1 == 0 {
                continue;
            }
            for j in pair {
                j.latch.store(0, SeqCst);
            }
            b |= fill_slot(p, a, shown);
        }
        scripts::rec_read(pl, b, *a);
        b |= SCRIPT[pl].take();
        combine(a, &SCRIPT[pl].axes());
        if pl == 0 && motion::dm_stick_motion_enabled() != 0 {
            a[2..].fill(0);
        }
        if single_joy_style(shown) {
            b = single_joy_fold(shown, b, a);
            s.attributes |= if shown == STYLE_JOYRIGHT { RIGHT } else { LEFT };
        } else {
            b &= 0xffff;
            s.attributes |= LEFT | RIGHT;
        }
        if id == NPAD_HANDHELD {
            s.attributes |= 2 | 8 | 32;
        }
    }
    if held {
        b = 0;
        *a = [0; 4];
    }
    stick_circle(a);
    s.buttons = b | stick_dirs(*a);
    s
}

// SDK pointer arguments are borrowed for the call. State histories repeat the
// sample with consecutive counters, newest first, including a disconnected pad.
macro_rules! state_handlers {
    ($one:ident,$many:ident,$style:ident) => {
        unsafe extern "C" fn $one(out: *mut NpadState, id: *const u32) {
            unsafe {
                out.write_unaligned(fill(id.read_unaligned(), $style));
            }
        }
        unsafe extern "C" fn $many(out: *mut NpadState, n: i32, id: *const u32) -> i32 {
            if n <= 0 {
                return 0;
            }
            let mut value = fill(unsafe { id.read_unaligned() }, $style);
            for i in 0..n {
                unsafe {
                    out.add(i as usize).write_unaligned(value);
                }
                value.sampling = value.sampling.wrapping_sub(1);
            }
            n
        }
    };
}
state_handlers!(state_full_key, states_full_key, STYLE_FULLKEY);
state_handlers!(state_handheld, states_handheld, STYLE_HANDHELD);
state_handlers!(state_joy_dual, states_joy_dual, STYLE_JOYDUAL);
state_handlers!(state_joy_left, states_joy_left, STYLE_JOYLEFT);
state_handlers!(state_joy_right, states_joy_right, STYLE_JOYRIGHT);
unsafe extern "C" fn set_ids(ids: *const u32, n: u64) {
    let mut m = 0;
    if !ids.is_null() {
        for i in 0..n {
            m |= id_bit(unsafe { ids.add(i as usize).read_unaligned() });
        }
    }
    if IDS.swap(m, SeqCst) == m {
        return;
    }
    bench_clear(u32::MAX);
    for p in 0..8 {
        unsafe {
            dm_haptics_clear(p);
        }
    }
    unsafe {
        dm_log(
            c"[dm] hid supported controller ids %#x (bit n: No n+1, bit 8 Handheld, bit 9 Other)"
                .as_ptr(),
            m,
        );
    }
    if !no1_supported() {
        rails_set(false);
    }
    seats_check();
    styles_sync();
    note_merged();
}
// Widening the supported style mask must preserve the mode of a single
// Joy-Con that was already being reported as one half of a dual pair.
extern "C" fn set_styles(styles: u32) {
    if STYLES.swap(styles, SeqCst) == styles {
        return;
    }
    unsafe {
        dm_log(c"[dm] hid supported controller styles %#x".as_ptr(), styles);
    }
    for p in 0..8 {
        if !joy_active(p) {
            continue;
        }
        let sup = joy_supported(p);
        let sides = JOY_SIDES[p as usize].load(SeqCst);
        if sides == 3 {
            if !joy_split(p) {
                continue;
            }
            if sup & SINGLES != SINGLES {
                SINGLE.fetch_and(!(0x101 << p), SeqCst);
            } else if sup & STYLE_JOYDUAL == 0 {
                SINGLE.fetch_or(0x101 << p, SeqCst);
            }
        } else if sup & STYLE_JOYDUAL == 0 {
            SINGLE.fetch_or(1 << p, SeqCst);
        } else if sup & single_style(sides) == 0 {
            SINGLE.fetch_and(!(1 << p), SeqCst);
        }
    }
    if !no1_supported() {
        rails_set(false);
    }
    styles_sync();
}
fn joy_assign(id: u32, single: bool, keep: u32) -> bool {
    if id >= 8 {
        return false;
    }
    let seat = seat_player(id);
    let r = npad_resolve(id);
    let bit = single_bit(r, id);
    let p = r.pad;
    let paired = joy_active(p) && JOY_SIDES[p as usize].load(SeqCst) == 3;
    let changed = if single {
        if paired && SPLIT.load(SeqCst) >> p & 1 == 0 {
            KEEP[p as usize].store(keep, SeqCst);
            SPLIT.fetch_or(1 << p, SeqCst);
            SINGLE.fetch_or(0x101 << p, SeqCst);
            true
        } else {
            if !paired && p == seat {
                KEEP[p as usize].store(keep, SeqCst);
            }
            SINGLE.fetch_or(bit, SeqCst) & bit == 0
        }
    } else if joy_active(p) && SPLIT.load(SeqCst) >> p & 1 != 0 {
        split_end(p);
        KEEP[p as usize].store(0, SeqCst);
        SINGLE.fetch_and(!(0x101 << p), SeqCst);
        true
    } else {
        if p == seat {
            KEEP[p as usize].store(0, SeqCst);
        }
        SINGLE.fetch_and(!bit, SeqCst) & bit != 0
    };
    if changed {
        let mode = if single { c"single" } else { c"dual" };
        let side = match keep {
            1 => c" (left)",
            2 => c" (right)",
            _ => c"",
        };
        unsafe {
            dm_log(
                c"[dm] hid: npad %u: %s Joy-Con assignment%s".as_ptr(),
                id,
                mode.as_ptr(),
                side.as_ptr(),
            );
        }
        styles_sync();
    }
    changed
}
fn joy_assignment(id: u32) -> bool {
    if id >= 8 {
        return false;
    }
    let r = npad_resolve(id);
    kind_style(r, id) & SINGLES_ALL != 0 || SINGLE.load(SeqCst) & single_bit(r, id) != 0
}
#[unsafe(no_mangle)]
extern "C" fn dm_players_reported() -> i32 {
    (0..8)
        .filter(|&p| reported(p))
        .map(|p| 1 + i32::from(joy_active(p) && joy_split(p) && split_npad(p) >= 0))
        .sum()
}
fn restore_singles() -> bool {
    let mut changed = false;
    for p in 0..8 {
        if !joy_active(p) {
            continue;
        }
        let sides = JOY_SIDES[p as usize].load(SeqCst);
        let sup = joy_supported(p);
        let bits = if sides != 3 && sup & single_style(sides) != 0 {
            1 << p
        } else if sides == 3 && joy_split(p) && sup & SINGLES == SINGLES {
            0x101 << p
        } else {
            continue;
        };
        changed |= SINGLE.fetch_or(bits, SeqCst) & bits != bits;
    }
    changed
}
fn limit_players(max: i32, mut count: i32, bench_was: u32) -> i32 {
    // The highest numbered players leave first. With a one-player limit
    // their controllers still drive player 1.
    for p in (1..8).rev() {
        if max <= 0 || count <= max {
            break;
        }
        if reported(p) {
            BENCHED.fetch_or(1 << p, SeqCst);
            count = dm_players_reported();
        }
    }
    for p in (0..8).rev() {
        if max <= 0 || count <= max {
            break;
        }
        if reported(p) && joy_active(p) && joy_split(p) && joy_supported(p) & STYLE_JOYDUAL != 0 {
            joy_assign(player_seat(p), false, 0);
            count = dm_players_reported();
        }
    }
    seats_check();
    for q in 1..8 {
        if BENCHED.load(SeqCst) >> q & 1 == 0 {
            continue;
        }
        if let Some(p) = (q + 1..8).rev().find(|&p| reported(p)) {
            let mut state = STYLE_LOCK.lock().unwrap();
            let b = (BENCHED.load(SeqCst) | (1 << p)) & !(1 << q);
            state.settle(PLAYERS.load(SeqCst), b, 0);
            BENCHED.store(b, SeqCst);
        }
    }
    let one = BENCH_ONE.swap(max == 1, SeqCst);
    if BENCHED.load(SeqCst) != bench_was || one != (max == 1) {
        styles_sync();
        note_merged();
    }
    if max > 0 { count.min(max) } else { count }
}
unsafe extern "C" fn show_ctrl(info: *mut i32, arg: *const i8) -> u32 {
    unsafe {
        dm_applet_enter(c"controller support".as_ptr());
    }
    let mut count = dm_players_reported();
    let rails_was = RAILS_OFF.load(SeqCst);
    let bench_was = BENCHED.load(SeqCst);
    let players_was = PLAYERS.load(SeqCst);
    let requested = !arg.is_null();
    // ControllerSupportArg starts with two signed counts and the single
    // mode flag at byte 5. Do not read padding or version-dependent fields.
    let (min, max, allow_handheld) = if requested {
        unsafe { (i32::from(*arg), i32::from(*arg.add(1)), *arg.add(5) != 0) }
    } else {
        (0, 0, false)
    };
    let rails_want_off = || unsafe {
        dm_opmode() == 0
            && !(allow_handheld && STYLES.load(SeqCst) & STYLE_HANDHELD != 0)
            && no1_supported()
    };
    let off = if requested && unsafe { dm_opmode() } == 0 {
        rails_want_off()
    } else {
        rails_was
    };
    for p in 1..8 {
        if !requested || max > 0 && count >= max {
            break;
        }
        if BENCHED.load(SeqCst) >> p & 1 != 0 {
            bench_clear(1 << p);
            count = dm_players_reported();
        }
    }
    // Roll back temporary splits and detached rails when the user cancels.
    let detached = count < min
        && off
        && !rails_was
        && unsafe { dm_opmode() } == 0
        && JOY_SIDES[0].load(SeqCst) == 3;
    if detached {
        rails_set(true);
        count = dm_players_reported();
    }
    let mut split = 0u32;
    for p in 0..8 {
        if count >= min {
            break;
        }
        if reported(p)
            && joy_active(p)
            && JOY_SIDES[p as usize].load(SeqCst) == 3
            && SPLIT.load(SeqCst) >> p & 1 == 0
        {
            joy_assign(player_seat(p), true, 0);
            if joy_split(p) && split_npad(p) >= 0 {
                split |= 1 << p;
                count += 1;
            } else {
                joy_assign(player_seat(p), false, 0);
            }
        }
    }
    let mut canceled = false;
    if count < min {
        let scripted = ["DM_KEYS", "DM_CTL"]
            .iter()
            .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()));
        let result = if scripted {
            -1
        } else {
            unsafe { front_ctrl_support(min, max) }
        };
        if result < 0 {
            let message=c"[dm] hid controller applet: %d to %d players wanted, %d connected: too few, closed as the player would (canceled)";
            unsafe {
                dm_log(message.as_ptr(), min, max, count);
            }
        } else {
            let before = count;
            count = dm_players_reported();
            let what = if result > 0 && min <= count {
                c"OK"
            } else {
                c"canceled"
            };
            let message=c"[dm] hid controller applet: %d to %d players wanted, %d connected: the prompt waited, %d now (%s)";
            unsafe {
                dm_log(message.as_ptr(), min, max, before, count, what.as_ptr());
            }
        }
        canceled = result <= 0 || count < min;
        if canceled {
            for p in 0..8 {
                if split >> p & 1 != 0 {
                    joy_assign(player_seat(p), false, 0);
                }
            }
            if split != 0 && seats_sync(PLAYERS.load(SeqCst) & !players_was) {
                styles_sync();
            }
            if detached && unsafe { dm_opmode() } == 0 {
                rails_set(rails_was);
            }
            count = dm_players_reported();
        }
    } else if requested {
        unsafe {
            dm_log(
                c"[dm] hid controller applet: %d to %d players wanted, %d connected".as_ptr(),
                min,
                max,
                count,
            );
        }
    }
    if !canceled {
        if requested && unsafe { dm_opmode() } == 0 {
            rails_set(rails_want_off());
            count = dm_players_reported();
        }
        let mut refresh = restore_singles();
        if max == 1 {
            refresh |= seats_home();
        }
        if seats_sync(u32::MAX) {
            refresh = true;
            count = dm_players_reported();
        }
        if refresh {
            styles_sync();
        }
    }
    if requested {
        count = limit_players(max, count, bench_was);
    } else {
        seats_check();
    }
    if !info.is_null() {
        unsafe {
            info.cast::<[i32; 2]>()
                .write_unaligned([count, hle_hid_connected_npad() as i32]);
        }
    }
    for id in 0..8 {
        let style = style_of(id);
        if style != 0 {
            let mode = if joy_assignment(id) {
                c"single"
            } else {
                c"dual"
            };
            unsafe {
                dm_log(
                    c"[dm] hid controller applet: No%u: seat %d, style %#x, %s assignment".as_ptr(),
                    id + 1,
                    seat_player(id) + 1,
                    style,
                    mode.as_ptr(),
                );
            }
        }
    }
    unsafe {
        dm_applet_leave();
    }
    if canceled { 202 | (3101 << 9) } else { 0 }
}
unsafe extern "C" fn show_ctrl0(arg: *const i8) -> u32 {
    unsafe { show_ctrl(std::ptr::null_mut(), arg) }
}
extern "C" fn strap() -> u32 {
    unsafe {
        dm_applet_enter(c"controller strap guide".as_ptr());
        dm_applet_leave();
    }
    0
}
extern "C" fn strap_arg(_: *const c_void) -> u32 {
    strap()
}
extern "C" fn fw_upd(_: *const c_void) -> u32 {
    unsafe {
        dm_applet_enter(c"controller firmware update".as_ptr());
        dm_applet_leave();
    }
    0
}
unsafe extern "C" fn joy_dual(id: *const u32) {
    joy_assign(unsafe { id.read_unaligned() }, false, 0);
    seats_check();
}
unsafe extern "C" fn joy_single(id: *const u32) {
    joy_assign(unsafe { id.read_unaligned() }, true, 0);
}
unsafe extern "C" fn joy_single_t(id: *const u32, t: i32) {
    joy_assign(
        unsafe { id.read_unaligned() },
        true,
        if t == 1 { 2 } else { 1 },
    );
}
unsafe extern "C" fn joy_single_out(out: *mut u32, id: *const u32, t: i32) -> i32 {
    unsafe {
        joy_single_t(id, t);
    }
    let id = unsafe { id.read_unaligned() };
    let p = if id < 8 { npad_resolve(id).pad } else { -1 };
    let q = if joy_active(p) && joy_split(p) {
        split_npad(p)
    } else {
        -1
    };
    if !out.is_null() {
        unsafe {
            out.write_unaligned(if q >= 0 { q as u32 } else { id });
        }
    }
    i32::from(q >= 0)
}
unsafe extern "C" fn get_joy_assign(id: *const u32) -> i32 {
    i32::from(joy_assignment(unsafe { id.read_unaligned() }))
}
unsafe extern "C" fn swap(a: *const u32, b: *const u32) {
    if !a.is_null() && !b.is_null() {
        unsafe {
            npad_swap(a.read_unaligned(), b.read_unaligned());
        }
    }
}
unsafe extern "C" fn merge(a: *const u32, b: *const u32) -> u32 {
    if a.is_null() || b.is_null() {
        return 0;
    }
    let (a, b) = unsafe { (a.read_unaligned(), b.read_unaligned()) };
    for p in 0..8 {
        if !joy_active(p) || !joy_split(p) {
            continue;
        }
        let q = split_npad(p);
        let at = player_seat(p);
        if q >= 0 && ((a == at && b == q as u32) || (b == at && a == q as u32)) {
            unsafe {
                dm_log(c"[dm] hid: merge npads %u and %u: player %d's Joy-Cons are one controller again (npad %u)".as_ptr(),a,b,p+1,a);
            }
            joy_assign(at, false, 0);
            if at != a {
                npad_swap(a, b);
            }
            return 0;
        }
    }
    let missing_a = npad_resolve(a).kind == KIND_NONE;
    if missing_a || npad_resolve(b).kind == KIND_NONE {
        let message = c"[dm] hid: merge npads %u and %u: no controller on npad %#x";
        unsafe {
            dm_log(message.as_ptr(), a, b, if missing_a { a } else { b });
        }
        0x58cca
    } else {
        let message=c"[dm] hid: merge npads %u and %u: not the two halves of one split pair here: left as they are";
        unsafe {
            dm_log(message.as_ptr(), a, b);
        }
        0
    }
}
unsafe extern "C" fn bind_style_ev(id: *const u32, event: *mut c_void, clear: i32) {
    unsafe {
        hle_bind_system_event(event, clear);
    }
    let id = unsafe { id.read_unaligned() };
    let style = if id < 8 || id == NPAD_HANDHELD {
        // Re-read the style after binding, under the publisher's lock.
        let mut state = STYLE_LOCK.lock().unwrap();
        let slot = id.min(8) as usize;
        state.events[slot] = event as usize;
        state.told[slot] = style_of(id);
        state.told[slot]
    } else {
        style_of(id)
    };
    if style != 0 {
        unsafe {
            hle_signal_system_event(event);
        }
    }
}
unsafe extern "C" fn led(id: *const u32) -> u8 {
    [1, 3, 7, 15, 9, 5, 13, 6]
        .get(unsafe { id.read_unaligned() } as usize)
        .copied()
        .unwrap_or(1)
}
unsafe extern "C" fn color(c: *mut u32, _: *const u32) -> u32 {
    unsafe {
        c.cast::<[u32; 2]>()
            .write_unaligned([0xff828282, 0xff0f0f0f]);
    }
    0
}
unsafe extern "C" fn color2(l: *mut u32, r: *mut u32, id: *const u32) -> u32 {
    unsafe {
        color(l, id);
        color(r, id)
    }
}
unsafe fn write_icon(out: *mut c_void, p: i32, matched: bool, side: usize) {
    if out.is_null() {
        return;
    }
    let mut colors = if matched {
        [0xff323232, 0xffaaaaaa, [0xffe6e19b, 0xff5f8cff][side]]
    } else {
        [0xff828282, 0xff0f0f0f, 0xffffffff]
    };
    if matched {
        for (c, slot) in colors.iter_mut().zip(&JOY_COLOR[p as usize][side]) {
            let own = slot.load(SeqCst);
            if own != 0 {
                *c = own | 0xff000000;
            }
        }
    }
    unsafe {
        out.cast::<[u32; 3]>().write_unaligned(colors);
    }
}
unsafe fn icon_decoration(one: *mut c_void, l: *mut c_void, r: *mut c_void, id: u32) -> u32 {
    if npad_id_slot(id) < 0 {
        unsafe {
            dm_log(
                c"[dm] [RED] hid GetNpadJoyIconDecorationColor: %#x is no npad id".as_ptr(),
                id,
            );
        }
        return 0x58aca;
    }
    let pad = npad_resolve(id);
    let style = kind_style(pad, id);
    let allowed = if one.is_null() {
        STYLE_HANDHELD | STYLE_JOYDUAL | STYLE_JOYDUAL2
    } else {
        SINGLES_ALL
    };
    let matched = pad.kind != KIND_PAD
        && joy_active(pad.pad)
        && JOY_TWO[pad.pad as usize].load(SeqCst)
        && style & allowed != 0;
    unsafe {
        write_icon(
            one,
            pad.pad,
            matched,
            usize::from(style & (STYLE_JOYRIGHT | STYLE_JOYRIGHT2) != 0),
        );
        write_icon(l, pad.pad, matched, 0);
        write_icon(r, pad.pad, matched, 1);
    }
    if matched { 0 } else { 0x4b6ca }
}
unsafe extern "C" fn icon_color(out: *mut c_void, id: *const u32) -> u32 {
    unsafe {
        icon_decoration(
            out,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            id.read_unaligned(),
        )
    }
}
unsafe extern "C" fn icon_colors(l: *mut c_void, r: *mut c_void, id: *const u32) -> u32 {
    unsafe { icon_decoration(std::ptr::null_mut(), l, r, id.read_unaligned()) }
}
extern "C" fn lr_start() {
    if !LR_ASSIGN.swap(true, SeqCst) {
        unsafe {
            dm_log(c"[dm] hid: L/R assignment mode on".as_ptr());
        }
    }
}
extern "C" fn lr_stop() {
    if LR_ASSIGN.swap(false, SeqCst) {
        unsafe {
            dm_log(c"[dm] hid: L/R assignment mode off".as_ptr());
        }
    }
}
static COMM: AtomicI32 = AtomicI32::new(0);
static HANDHELD_MODE: AtomicI32 = AtomicI32::new(0);
unsafe extern "C" fn get_style(id: *const u32) -> u32 {
    style_of(unsafe { id.read_unaligned() })
}
extern "C" fn get_styles() -> u32 {
    STYLES.load(SeqCst)
}
extern "C" fn set_comm(t: i32) {
    COMM.store(t, SeqCst);
}
extern "C" fn get_comm() -> i32 {
    COMM.load(SeqCst)
}
extern "C" fn set_hh(t: i32) {
    HANDHELD_MODE.store(t, SeqCst);
}
extern "C" fn get_hh() -> i32 {
    HANDHELD_MODE.load(SeqCst)
}
extern "C" fn hold_type(t: i32) {
    if HOLD_TYPE.swap(t, SeqCst) != t {
        unsafe {
            dm_log(c"[dm] hid Joy-Con hold type %d".as_ptr(), t);
        }
    }
}
extern "C" fn get_hold() -> i32 {
    HOLD_TYPE.load(SeqCst)
}
extern "C" fn init_npad() {}
extern "C" fn disconnect(_: *const u32) {}
extern "C" fn get_bus_handle(_: *mut c_void, _: *const u32, _: u32) -> bool {
    false
}

#[unsafe(no_mangle)]
extern "C" fn dm_hid_touch_teardown() {
    HOLD.store(0, SeqCst);
    for pair in &JOY {
        for path in pair {
            path.clear();
        }
    }
    RAILS_OFF.store(false, SeqCst);
    SEATS.store(SEATS_HOME, SeqCst);
    HOLD_TYPE.store(0, SeqCst);
    STYLE_LOCK.lock().unwrap().rumble = [0; 2];
    extra::reset_touch();
    LR_ASSIGN.store(false, SeqCst);
    SINGLE.store(0, SeqCst);
    SPLIT.store(0, SeqCst);
    for p in 0..8 {
        KEEP[p].store(0, SeqCst);
        JOY_REJOIN[p].store(0, SeqCst);
    }
    motion::reset_motion();
}
#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
static feo_hid_services: [Entry; 43] = [
    service!(c"_ZN2nn6hidbus12GetBusHandleEPNS0_9BusHandleERKjNS0_7BusTypeE", c"no external controller bus handle is available", get_bus_handle(*mut c_void, *const u32, u32) -> bool),
    service!(c"_ZN2nn3hid14InitializeNpadEv", c"connect to the hid service; the host takes input from the front-end state", init_npad()),
    service!(c"_ZN2nn3hid22SetSupportedNpadIdTypeEPKjm", c"supported controller ids; the host records them and reports further players only on supported ids", set_ids(*const u32, u64)),
    service!(c"_ZN2nn3hid24SetSupportedNpadStyleSetENS_4util10BitFlagSetILi32ENS0_12NpadStyleTagEEE", c"supported controller styles; the host records them and picks the reported style from them", set_styles(u32)),
    service!(c"_ZN2nn3hid15GetNpadStyleSetERKj", c"controller style query; follows DM_OPMODE", get_style(*const u32) -> u32),
    service!(c"_ZN2nn3hid13GetNpadStatesEPNS0_16NpadFullKeyStateEiRKj", c"full-key controller states", states_full_key(*mut NpadState, i32, *const u32) -> i32),
    service!(c"_ZN2nn3hid13GetNpadStatesEPNS0_17NpadHandheldStateEiRKj", c"handheld controller states", states_handheld(*mut NpadState, i32, *const u32) -> i32),
    service!(c"_ZN2nn3hid13GetNpadStatesEPNS0_16NpadJoyDualStateEiRKj", c"dual Joy-Con states (not connected on the host)", states_joy_dual(*mut NpadState, i32, *const u32) -> i32),
    service!(c"_ZN2nn3hid13GetNpadStatesEPNS0_16NpadJoyLeftStateEiRKj", c"left Joy-Con states (not connected on the host)", states_joy_left(*mut NpadState, i32, *const u32) -> i32),
    service!(c"_ZN2nn3hid13GetNpadStatesEPNS0_17NpadJoyRightStateEiRKj", c"right Joy-Con states (not connected on the host)", states_joy_right(*mut NpadState, i32, *const u32) -> i32),
    service!(c"_ZN2nn3hid14DisconnectNpadERKj", c"disconnect a controller; ignored by the host", disconnect(*const u32)),
    service!(c"_ZN2nn3hid18SetNpadJoyHoldTypeENS0_15NpadJoyHoldTypeE", c"Joy-Con hold orientation used by the single Joy-Con fallback", hold_type(i32)),
    service!(c"_ZN2nn3hid20GetNpadJoyAssignmentERKj", c"Joy-Con assignment: single for an npad shown as JoyLeft / JoyRight or in single mode, else dual", get_joy_assign(*const u32) -> i32),
    service!(c"_ZN2nn3hid30SetNpadJoyAssignmentModeSingleERKj", c"Joy-Con single assignment: the pair splits, the left Joy-Con stays", joy_single(*const u32)),
    service!(c"_ZN2nn3hid18SwapNpadAssignmentERKjS2_", c"swap controller ids: the controllers of two docked npads trade places", swap(*const u32, *const u32)),
    service!(c"_ZN2nn3hid29GetNpadJoyIconDecorationColorEPNS0_26NpadJoyIconDecorationColorERKj", c"Joy-Con icon colours: a Joy-Con 2's own, else plain grey and 'not decorated'", icon_color(*mut c_void, *const u32) -> u32),
    service!(c"_ZN2nn3hid29GetNpadJoyIconDecorationColorEPNS0_26NpadJoyIconDecorationColorES2_RKj", c"Joy-Con icon colours of both halves: a Joy-Con 2's own, else plain grey and 'not decorated'", icon_colors(*mut c_void, *mut c_void, *const u32) -> u32),
    service!(c"_ZN2nn3hid21StartLrAssignmentModeEv", c"L/R assignment mode on: L + R rejoins a split Joy-Con pair at once when JoyDual is supported", lr_start()),
    service!(c"_ZN2nn3hid20StopLrAssignmentModeEv", c"L/R assignment mode off", lr_stop()),
    service!(c"_ZN2nn3hid21ShowControllerSupportEPNS0_27ControllerSupportResultInfoERKNS0_20ControllerSupportArgE", c"controller applet; the host reports the connected players (fewer than the minimum: the front end's prompt waits for more, canceled without a window; more than the maximum: the highest are left out)", show_ctrl(*mut i32, *const i8) -> u32),
    service!(c"_ZN2nn3hid12GetNpadStateEPNS0_16NpadFullKeyStateERKj", c"full-key controller current state", state_full_key(*mut NpadState, *const u32)),
    service!(c"_ZN2nn3hid12GetNpadStateEPNS0_17NpadHandheldStateERKj", c"handheld controller current state", state_handheld(*mut NpadState, *const u32)),
    service!(c"_ZN2nn3hid12GetNpadStateEPNS0_16NpadJoyDualStateERKj", c"dual Joy-Con current state (not connected on the host)", state_joy_dual(*mut NpadState, *const u32)),
    service!(c"_ZN2nn3hid12GetNpadStateEPNS0_16NpadJoyLeftStateERKj", c"left Joy-Con current state (not connected on the host)", state_joy_left(*mut NpadState, *const u32)),
    service!(c"_ZN2nn3hid12GetNpadStateEPNS0_17NpadJoyRightStateERKj", c"right Joy-Con current state (not connected on the host)", state_joy_right(*mut NpadState, *const u32)),
    service!(c"_ZN2nn3hid18GetNpadJoyHoldTypeEv", c"Joy-Con hold orientation: returns the value that was set", get_hold() -> i32),
    service!(c"_ZN2nn3hid24GetSupportedNpadStyleSetEv", c"supported controller styles: all", get_styles() -> u32),
    service!(c"_ZN2nn3hid24GetNpadCommunicationModeEv", c"wireless communication mode: returns the value that was set", get_comm() -> i32),
    service!(c"_ZN2nn3hid24SetNpadCommunicationModeENS0_21NpadCommunicationModeE", c"wireless communication mode; the host only records it", set_comm(i32)),
    service!(c"_ZN2nn3hid29GetNpadHandheldActivationModeEv", c"handheld activation mode: returns the value that was set", get_hh() -> i32),
    service!(c"_ZN2nn3hid29SetNpadHandheldActivationModeENS0_26NpadHandheldActivationModeE", c"handheld activation mode; the host only records it", set_hh(i32)),
    service!(c"_ZN2nn3hid28SetNpadJoyAssignmentModeDualERKj", c"Joy-Con dual assignment: the Joy-Cons of the npad are one controller", joy_dual(*const u32)),
    service!(c"_ZN2nn3hid30SetNpadJoyAssignmentModeSingleERKjNS0_17NpadJoyDeviceTypeE", c"Joy-Con single assignment (left or right given): that Joy-Con stays on the npad", joy_single_t(*const u32, i32)),
    service!(c"_ZN2nn3hid30SetNpadJoyAssignmentModeSingleEPjRKjNS0_17NpadJoyDeviceTypeE", c"Joy-Con single assignment (returning the other half's npad)", joy_single_out(*mut u32, *const u32, i32) -> i32),
    service!(c"_ZN2nn3hid23MergeSingleJoyAsDualJoyERKjS2_", c"merge single Joy-Cons: a pair the game split joins back into one dual npad", merge(*const u32, *const u32) -> u32),
    service!(c"_ZN2nn3hid27BindNpadStyleSetUpdateEventERKjPNS_2os15SystemEventTypeENS3_14EventClearModeE", c"controller style update event: bound, signaled once for a connected controller and on connect / disconnect", bind_style_ev(*const u32, *mut c_void, i32)),
    service!(c"_ZN2nn3hid19GetPlayerLedPatternERKj", c"player LED: the Switch's pattern of the npad", led(*const u32) -> u8),
    service!(c"_ZN2nn3hid22GetNpadControllerColorEPNS0_19NpadControllerColorERKj", c"controller color", color(*mut u32, *const u32) -> u32),
    service!(c"_ZN2nn3hid22GetNpadControllerColorEPNS0_19NpadControllerColorES2_RKj", c"left and right Joy-Con colors", color2(*mut u32, *mut u32, *const u32) -> u32),
    service!(c"_ZN2nn3hid21ShowControllerSupportERKNS0_20ControllerSupportArgE", c"controller applet (no result wanted); the host answers as the overload above", show_ctrl0(*const i8) -> u32),
    service!(c"_ZN2nn3hid24ShowControllerStrapGuideEv", c"strap guide applet; not shown by the host", strap() -> u32),
    service!(c"_ZN2nn3hid24ShowControllerStrapGuideERKNS0_13StrapGuideArgE", c"strap guide applet with its argument (SDK 22); not shown by the host", strap_arg(*const c_void) -> u32),
    service!(c"_ZN2nn3hid28ShowControllerFirmwareUpdateERKNS0_27ControllerFirmwareUpdateArgE", c"controller firmware update applet; not shown by the host", fw_upd(*const c_void) -> u32),
];
