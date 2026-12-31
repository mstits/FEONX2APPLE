// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! HID peripherals. Joy-Con sensor reports, pointer positions and their history
//! share one lock. Touch reads use a separate 250 Hz, mode-aware sample ring.
use super::*;
use std::sync::{MutexGuard, OnceLock};

type Ptr = *mut c_void;
type Arg = *const c_void;
type Handle = *const u32;

unsafe extern "C" {
    fn getenv(name: *const c_char) -> *mut c_char;
    fn atoi(text: *const c_char) -> i32;
    fn lrintf(x: f32) -> i64;
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn dm_haptics_available() -> u32;
    fn dm_haptics_enabled() -> i32;
    fn dm_haptics_send(updates: *const Update, count: i32);
    fn dm_haptics_actual(player: i32, motor: i32) -> Vibration;
    fn touch_fill_n(out: *mut u8, max: i32, now_ns: u64, points: i32) -> i32;
    fn gesture_fill(out: *mut u8, n: i32, now_ns: u64) -> i32;
}

fn guard<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

// All guest pointers live for the duration of their SDK call. The ABI allows
// unaligned byte buffers. A null optional handle denotes no device.
unsafe fn handle(h: Handle) -> Option<u32> {
    (!h.is_null()).then(|| unsafe { h.read_unaligned() })
}

static SCENE: AtomicI32 = AtomicI32::new(0);
static HOME_PROTECT: AtomicU32 = AtomicU32::new(0);

extern "C" fn set_private_scene(scene: i32) {
    SCENE.store(scene, SeqCst);
}
extern "C" fn get_private_scene() -> i32 {
    SCENE.load(SeqCst)
}
unsafe extern "C" fn home_protect(id: Handle, on: bool) {
    let id = unsafe { handle(id) }.unwrap_or(u32::MAX);
    let bit = id_bit(id);
    if on {
        HOME_PROTECT.fetch_or(bit, SeqCst);
    } else {
        HOME_PROTECT.fetch_and(!bit, SeqCst);
    }
    unsafe {
        dm_log(
            c"[dm] hid: EnableUnintendedHomeButtonInputProtection npad %#x %s".as_ptr(),
            id,
            if on { c"on" } else { c"off" }.as_ptr(),
        );
    }
}
unsafe extern "C" fn home_protect_on(id: Handle) -> bool {
    unsafe { handle(id) }.is_some_and(|id| HOME_PROTECT.load(SeqCst) & id_bit(id) != 0)
}

const RING: usize = 16;
const NMOUSE_TAG: u64 = 0x4e4d_0000;
const ON_SURFACE: u32 = 2;
const SCALE: f32 = 0.25;

#[derive(Clone, Copy, Default)]
#[repr(C)]
struct JcmsState {
    reserved: i64,
    sampling: i64,
    delta: [i32; 2],
    attributes: u32,
    pad: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct NmouseState {
    reserved: i64,
    sampling: i64,
    position: [i32; 2],
    delta: [i32; 2],
    wheel: [i32; 2],
    buttons: u32,
    attributes: u32,
}
const _: () = {
    assert!(size_of::<JcmsState>() == 32);
    assert!(size_of::<NmouseState>() == 48);
};

#[derive(Default)]
struct Sensor {
    samples: [JcmsState; RING],
    count: i64,
    position: [f32; 2],
    delta: [i32; 2],
    on_surface: bool,
}
#[derive(Default)]
struct Mouse {
    sensors: [[Sensor; 2]; DM_PLAYERS],
    last_left: [bool; DM_PLAYERS], // Right first until one side touches a surface.
    range: [i32; 2],
}
static MOUSE: std::sync::LazyLock<Mutex<Mouse>> = std::sync::LazyLock::new(Mutex::default);
static WANTED: AtomicU32 = AtomicU32::new(0);

fn rounded(x: f32) -> i32 {
    unsafe { lrintf(x) as i32 }
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_joy_mouse_wanted() -> i32 {
    i32::from(WANTED.load(SeqCst) != 0)
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_joy_mouse(p: i32, side: i32, dx: i32, dy: i32, state: u32) {
    let (p, side) = (p as usize, side as usize);
    if p >= DM_PLAYERS || side >= 2 {
        return;
    }
    let mut mouse = guard(&MOUSE);
    let range = mouse.range;
    let sensor = &mut mouse.sensors[p][side];
    let delta = [dx, dy];
    let index = sensor.count as usize % RING;
    sensor.count = sensor.count.wrapping_add(1);
    sensor.samples[index] = JcmsState {
        sampling: sensor.count,
        delta,
        attributes: state & 3,
        ..Default::default()
    };
    for axis in 0..2 {
        let size = if range[axis] > 0 {
            range[axis]
        } else {
            [1920, 1080][axis]
        };
        let pos = if sensor.count == 1 {
            size as f32 * 0.5
        } else {
            sensor.position[axis]
        };
        let step = delta[axis] as f32 * SCALE;
        sensor.position[axis] = (pos + step).clamp(0.0, (size - 1) as f32);
        sensor.delta[axis] = rounded(step);
    }
    sensor.on_surface = state & ON_SURFACE != 0;
    if sensor.on_surface {
        mouse.last_left[p] = side == 0;
    }
}

// JCMS and Nmouse track independent sensor demand. Only the typed Nmouse
// initializer sets a pointer range, even when the old overload passes a size.
extern "C" fn jcms_init(_: Ptr, _: u64) {
    WANTED.fetch_or(1, SeqCst);
}
extern "C" fn jcms_fini() {
    WANTED.fetch_and(!1, SeqCst);
}
extern "C" fn nmouse_init(_: Ptr, _: u64, _: i32, _: i32) {
    WANTED.fetch_or(2, SeqCst);
}
extern "C" fn nmouse_init_t(work: Ptr, size: u64, w: i32, h: i32, _: i32) {
    nmouse_set_range(w, h);
    nmouse_init(work, size, w, h);
}
extern "C" fn nmouse_fini() {
    WANTED.fetch_and(!2, SeqCst);
}
extern "C" fn nmouse_set_range(w: i32, h: i32) {
    guard(&MOUSE).range = [w, h];
}
unsafe extern "C" fn nmouse_get_range(w: *mut i32, h: *mut i32) {
    let [width, height] = guard(&MOUSE).range;
    unsafe {
        w.write_unaligned(width);
        h.write_unaligned(height);
    }
}
extern "C" fn mouse_speed() -> f32 {
    1.0
}

fn mouse_log_due(kind: usize) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    static LAST: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
    let now = unsafe { now_ns() };
    if !*ON.get_or_init(|| unsafe {
        let value = getenv(c"DM_JCMS_LOG".as_ptr());
        !value.is_null() && atoi(value) != 0
    }) {
        return false;
    }
    let last = LAST[kind].load(SeqCst);
    now.wrapping_sub(last) >= 1_000_000_000
        && LAST[kind]
            .compare_exchange(last, now, SeqCst, SeqCst)
            .is_ok()
}

fn mouse_player(id: u32) -> Option<usize> {
    if id >= DM_PLAYERS as u32 {
        return None;
    }
    let p = npad_resolve(id).pad as usize;
    (p < DM_PLAYERS).then_some(p)
}

unsafe extern "C" fn jcms_handle(id: Handle, side: Handle) -> u32 {
    unsafe { (id.read_unaligned() & 0xff) | ((side.read_unaligned() & 0xff) << 8) }
}
unsafe extern "C" fn jcms_states(out: Ptr, n: i32, h: Handle) -> i32 {
    let Some(h) = (unsafe { handle(h) }) else {
        return 0;
    };
    let side = ((h >> 8) & 0xff) as usize;
    if side >= 2 || n <= 0 || out.is_null() {
        return 0;
    }
    let Some(p) = mouse_player(h & 0xff) else {
        return 0;
    };
    let mouse = guard(&MOUSE);
    let sensor = &mouse.sensors[p][side];
    let count = (n as usize).min(RING).min(sensor.count as usize);
    let mut newest = JcmsState::default();
    for i in 0..count {
        let sample = sensor.samples[(sensor.count as usize - 1 - i) % RING];
        unsafe { out.cast::<JcmsState>().add(i).write_unaligned(sample) };
        if i == 0 {
            newest = sample;
        }
    }
    drop(mouse);
    if mouse_log_due(side) {
        unsafe {
            dm_log(
                c"[dm] hid jcms: handle %#x player %d: %d states, newest #%lld d %d,%d attr %u"
                    .as_ptr(),
                h,
                p as i32 + 1,
                count as i32,
                newest.sampling,
                newest.delta[0],
                newest.delta[1],
                newest.attributes,
            );
        }
    }
    count as i32
}
unsafe extern "C" fn jcms_state(out: Ptr, h: Handle) {
    if !out.is_null() {
        unsafe {
            out.cast::<JcmsState>()
                .write_unaligned(JcmsState::default());
            jcms_states(out, 1, h);
        }
    }
}

// For a split pair, the npad selects the player and the handle selects the
// sensor side. The merged handle (zero) accepts settings but has no samples.
fn pointer(mouse: &Mouse, h: u64) -> Option<(usize, usize)> {
    if h & !0xffff != NMOUSE_TAG {
        return None;
    }
    let p = mouse_player((h >> 8) as u8 as u32)?;
    let side = (h & 1) as usize;
    (mouse.sensors[p][side].count != 0).then_some((p, side))
}

unsafe extern "C" fn nmouse_handles(out: Ptr, n: i32, id: u32) -> i32 {
    let mut count = 0;
    if !out.is_null()
        && n > 0
        && let Some(p) = mouse_player(id & 0xff)
    {
        let mouse = guard(&MOUSE);
        let first = usize::from(!mouse.last_left[p]);
        for side in [first, first ^ 1] {
            if count < n && mouse.sensors[p][side].count != 0 {
                let h = NMOUSE_TAG | (u64::from(id & 0xff) << 8) | side as u64;
                unsafe { out.cast::<u64>().add(count as usize).write_unaligned(h) };
                count += 1;
            }
        }
    }
    if mouse_log_due(2 + (id & 1) as usize) {
        unsafe {
            dm_log(
                c"[dm] hid nmouse: GetNmouseHandles npad %u (up to %d): %d".as_ptr(),
                id,
                n,
                count,
            );
        }
    }
    count
}
extern "C" fn nmouse_enable(h: u64, _: u32) -> bool {
    h == 0 || pointer(&guard(&MOUSE), h).is_some()
}
extern "C" fn nmouse_pos(h: u64, x: i32, y: i32) -> bool {
    let mut mouse = guard(&MOUSE);
    let target = pointer(&mouse, h);
    if let Some((p, s)) = target {
        mouse.sensors[p][s].position = [x as f32, y as f32];
    }
    drop(mouse);
    if mouse_log_due(5) {
        let label = if target.is_some() {
            c"a Joy-Con's"
        } else {
            c"no device"
        };
        unsafe {
            dm_log(
                c"[dm] hid nmouse: SetNmousePointerPosition %#llx %d,%d (%s)".as_ptr(),
                h,
                x,
                y,
                label.as_ptr(),
            );
        }
    }
    target.is_some() || h == 0
}
unsafe extern "C" fn nmouse_state(out: Ptr, h: u64) -> bool {
    let mouse = guard(&MOUSE);
    let Some((p, side)) = pointer(&mouse, h) else {
        drop(mouse);
        if mouse_log_due(6) {
            unsafe {
                dm_log(c"[dm] hid nmouse: state %#llx: no device".as_ptr(), h);
            }
        }
        return false;
    };
    if out.is_null() {
        return false;
    }
    let b = joy_buttons(p, side);
    let (left, right) = if side == 1 {
        (DM_BTN_R, DM_BTN_ZR)
    } else {
        (DM_BTN_L, DM_BTN_ZL)
    };
    let sensor = &mouse.sensors[p][side];
    let st = NmouseState {
        reserved: 0,
        sampling: sensor.count,
        position: sensor.position.map(rounded),
        delta: sensor.delta,
        wheel: [0; 2],
        buttons: u32::from(b & left != 0) | (u32::from(b & right != 0) << 1),
        attributes: 2 | u32::from(sensor.on_surface),
    };
    drop(mouse);
    unsafe {
        out.cast::<NmouseState>().write_unaligned(st);
    }
    if mouse_log_due(4) {
        unsafe {
            dm_log(
                c"[dm] hid nmouse: state %#llx: #%lld at %d,%d d %d,%d buttons %u attr %u".as_ptr(),
                h,
                st.sampling,
                st.position[0],
                st.position[1],
                st.delta[0],
                st.delta[1],
                st.buttons,
                st.attributes,
            );
        }
    }
    true
}
extern "C" fn nmouse_sources(_: u32) {}
extern "C" fn nmouse_area(_: i32, _: i32, _: i32, _: i32) {}
extern "C" fn nmouse_restrict(_: f32, _: f32, _: f32, _: f32) {}
extern "C" fn nmouse_std(_: *mut u64) -> bool {
    false
}
extern "C" fn nmouse_npad(_: *mut u32, _: u64) -> bool {
    false
}
unsafe extern "C" fn nmouse_merged(out: *mut u64) -> i32 {
    unsafe { out.write_unaligned(0) };
    1
}
unsafe extern "C" fn nmouse_types(out: *mut u32, _: u64) -> i32 {
    unsafe { out.write_unaligned(0) };
    1
}
unsafe extern "C" fn nmouse_states(count: *mut i32, _: Ptr, _: i32, _: u64) -> i32 {
    unsafe { count.write_unaligned(0) };
    1
}

// The C ABI of hle_haptics.h. Output adaptation and sanitization live in
// haptics.rs. Each SDK write reaches that layer as one ordered batch.
#[repr(C)]
#[derive(Clone, Copy)]
struct Vibration {
    low: f32,
    low_hz: f32,
    high: f32,
    high_hz: f32,
}
const IDLE: Vibration = Vibration {
    low: 0.,
    low_hz: 160.,
    high: 0.,
    high_hz: 320.,
};
#[repr(C)]
#[derive(Clone, Copy)]
struct Update {
    player: i32,
    motor: i32,
    value: Vibration,
}
const _: () = {
    assert!(size_of::<Vibration>() == 16);
    assert!(size_of::<Update>() == 24);
};

fn rumble_log() -> bool {
    unsafe { !getenv(c"DM_RUMBLE_LOG".as_ptr()).is_null() }
}

// Handles are valid independently of whether a controller is mounted.
// Bytes from low to high are the style index, npad id, motor and a zero.
fn channel(h: u32) -> Option<usize> {
    let [style, id, motor, zero] = h.to_le_bytes();
    if zero != 0
        || id_bit(id as u32) == 0
        || motor > 1
        || !(3..=7).contains(&style)
        || (style >= 6 && motor != style - 6)
    {
        return None;
    }
    Some(motor as usize)
}

fn mounted(h: u32, motor: usize) -> u32 {
    let style = h & 0xff;
    let id = (h >> 8) & 0xff;
    let r = npad_resolve(id);
    if r.pad < 0 {
        return 0;
    }
    if r.kind == KIND_PAD {
        let shown = pad_style(id);
        let side = if motor == 1 {
            STYLE_JOYRIGHT
        } else {
            STYLE_JOYLEFT
        };
        if shown == (1 << (style - 3))
            || (style == 3 && (shown == STYLE_JOYDUAL || shown == side))
            || (style == 5 && matches!(shown, STYLE_FULLKEY | STYLE_HANDHELD))
        {
            return pad_sources(r.pad);
        }
        return 0;
    }
    let correct_side = (r.kind != KIND_LEFT || motor == 0) && (r.kind != KIND_RIGHT || motor == 1);
    let ok = match style {
        // Clients can retain FullKey handles after a pair connects.
        3 => r.kind >= KIND_DUAL && id != NPAD_HANDHELD && player_of(id) >= 0 && correct_side,
        5 => kind_style(r, id) & STYLE_JOYDUAL != 0 && correct_side,
        6 => kind_style(r, id) & STYLE_JOYLEFT != 0,
        7 => kind_style(r, id) & STYLE_JOYRIGHT != 0,
        _ => false,
    };
    if ok { 1 << r.pad } else { 0 }
}
fn targets(h: u32) -> (u32, usize) {
    let motor = channel(h);
    let players = motor.map_or(0, |m| mounted(h, m));
    (
        players & unsafe { dm_haptics_available() },
        motor.unwrap_or(0),
    )
}

extern "C" fn vib_permit() -> u32 {
    static PREVIOUS: AtomicI32 = AtomicI32::new(-1);
    let enabled = i32::from(unsafe { dm_haptics_enabled() } != 0);
    if rumble_log() && PREVIOUS.swap(enabled, SeqCst) != enabled {
        unsafe {
            dm_log(c"[dm] rumble: IsVibrationPermitted -> %u".as_ptr(), enabled);
        }
    }
    enabled as u32
}
unsafe extern "C" fn vib_handles(out: *mut u32, n: i32, id: Handle, style: u32) -> i32 {
    let Some(id) = (unsafe { handle(id) }) else {
        return 0;
    };
    let st = if style.count_ones() > 1 {
        style & style_of(id)
    } else {
        style
    };
    if out.is_null() || n <= 0 || id_bit(id) == 0 || st & (OFF_RAILS | STYLE_HANDHELD) == 0 {
        if rumble_log() {
            unsafe {
                dm_log(
                    c"[dm] rumble: game asked for vibration handles of npad %u style %#x: none"
                        .as_ptr(),
                    id,
                    style,
                );
            }
        }
        return 0;
    }
    let kind = if st & (STYLE_JOYDUAL | STYLE_JOYDUAL2) != 0 {
        5
    } else if st & (STYLE_JOYLEFT | STYLE_JOYLEFT2) != 0 {
        6
    } else if st & (STYLE_JOYRIGHT | STYLE_JOYRIGHT2) != 0 {
        7
    } else if st & STYLE_HANDHELD != 0 {
        4
    } else {
        3
    };
    let base = (id << 8) | kind | (u32::from(kind == 7) << 16);
    let count = if kind >= 6 || n == 1 { 1 } else { 2 };
    unsafe {
        out.write_unaligned(base);
        if count == 2 {
            out.add(1).write_unaligned(base | (1 << 16));
        }
        if rumble_log() {
            dm_log(c"[dm] rumble: game asked for vibration handles of npad %u style %#x: %d, first %#x".as_ptr(),id,style,count,base);
        }
    }
    count
}

unsafe extern "C" fn vib_info(info: *mut u32, h: Handle) {
    static CALLS: AtomicU32 = AtomicU32::new(0);
    let h = unsafe { handle(h) }.unwrap_or(0);
    let record = channel(h).map_or([0, 0], |motor| [1, 1 + motor as u32]);
    unsafe {
        info.cast::<[u32; 2]>().write_unaligned(record);
    }
    if rumble_log() && CALLS.fetch_add(1, SeqCst) < 8 {
        unsafe {
            dm_log(
                c"[dm] rumble: GetVibrationDeviceInfo %#x -> type %u, position %u".as_ptr(),
                h,
                record[0],
                record[1],
            );
        }
    }
}
fn is_mounted(h: u32) -> u32 {
    u32::from(channel(h).is_some_and(|motor| mounted(h, motor) != 0))
}
unsafe extern "C" fn vib_mounted(h: Handle) -> u32 {
    static CALLS: AtomicU32 = AtomicU32::new(0);
    let h = unsafe { handle(h) }.unwrap_or(0);
    let on = is_mounted(h);
    if rumble_log() && CALLS.fetch_add(1, SeqCst) < 8 {
        unsafe {
            dm_log(
                c"[dm] rumble: IsVibrationDeviceMounted %#x -> %d".as_ptr(),
                h,
                on,
            );
        }
    }
    on
}
unsafe extern "C" fn vib_mounted_ounce(h: Handle) -> u32 {
    unsafe { handle(h) }.map_or(0, is_mounted)
}
unsafe extern "C" fn vib_actual(out: *mut Vibration, h: Handle) {
    let (players, motor) = unsafe { handle(h) }.map_or((0, 0), targets);
    let value = if players == 0 {
        IDLE
    } else {
        unsafe { dm_haptics_actual(players.trailing_zeros() as i32, motor as i32) }
    };
    unsafe { out.write_unaligned(value) }
}

#[derive(Default)]
struct RumbleStats {
    sent: u64,
    dropped: u64,
    peak: f32,
    second: u64,
}
fn record_batch(count: u64, dropped: u64, peak: f32, first: u32) {
    static STATS: std::sync::LazyLock<Mutex<RumbleStats>> =
        std::sync::LazyLock::new(Mutex::default);
    let mut stats = guard(&STATS);
    let second = unsafe { clock_gettime_nsec_np(6) } / 1_000_000_000; // Darwin CLOCK_MONOTONIC
    stats.sent = stats.sent.wrapping_add(count);
    stats.dropped = stats.dropped.wrapping_add(dropped);
    stats.peak = stats.peak.max(peak);
    if second != stats.second {
        unsafe {
            dm_log(c"[dm] rumble: %llu values sent, %llu with no output, peak amplitude %.2f, handle %#x".as_ptr(),stats.sent,stats.dropped,stats.peak as f64,first);
        }
        *stats = RumbleStats {
            second,
            ..Default::default()
        };
    }
}

unsafe fn vibrate(handles: Handle, values: *const Vibration, n: i32) {
    if handles.is_null() || values.is_null() || n <= 0 {
        return;
    }
    let log = rumble_log();
    let mut peak = 0_f32;
    let mut dropped = 0;
    let mut batch = [Update {
        player: 0,
        motor: 0,
        value: IDLE,
    }; DM_PLAYERS * 2];
    let mut used = 0_u32;
    // Finish all writes under the same routing before styles_sync retires
    // any motor. The last value for each motor wins, including mirrored pads.
    let style = guard(&STYLE_LOCK);
    for i in 0..n as usize {
        let h = unsafe { handles.add(i).read_unaligned() };
        let (mut players, motor) = targets(h);
        if players == 0 {
            dropped += 1;
            if !log {
                continue;
            }
        }
        let value = unsafe { values.add(i).read_unaligned() };
        if log {
            peak = peak.max(value.low.max(value.high));
        }
        while players != 0 {
            let player = players.trailing_zeros() as usize;
            players &= players - 1;
            let slot = 2 * player + motor;
            batch[slot] = Update {
                player: player as i32,
                motor: motor as i32,
                value,
            };
            used |= 1 << slot;
        }
    }
    let mut count = 0;
    while used != 0 {
        batch[count] = batch[used.trailing_zeros() as usize];
        used &= used - 1;
        count += 1;
    }
    unsafe {
        dm_haptics_send(batch.as_ptr(), count as i32);
    }
    drop(style);
    if log {
        record_batch(n as u64, dropped, peak, unsafe { handles.read_unaligned() });
    }
}
unsafe extern "C" fn init_vib(h: Handle) {
    unsafe { vibrate(h, &IDLE, 1) }
}
unsafe extern "C" fn send_vib(h: Handle, value: *const Vibration) {
    unsafe { vibrate(h, value, 1) }
}
unsafe extern "C" fn send_vibs(h: Handle, values: *const Vibration, n: i32) -> u32 {
    unsafe { vibrate(h, values, n) };
    0
}

// A TouchScreenState<N> has a 16-byte header followed by N 40-byte points.
// Keep all 16 points in the sampler and narrow only the caller's copy.
const TOUCH_PERIOD: u64 = 4_000_000;
const TOUCH_MAX: usize = 16;
const TOUCH_STRIDE: usize = 16 + 40 * TOUCH_MAX;
struct TouchHistory {
    samples: [[u8; TOUCH_STRIDE]; RING],
    kept: usize,
    next: usize,
    handheld: bool,
    at: u64,
    started: u64,
}
impl TouchHistory {
    const EMPTY: Self = Self {
        samples: [[0; TOUCH_STRIDE]; RING],
        kept: 0,
        next: 0,
        handheld: false,
        at: 0,
        started: 0,
    };
    fn push(&mut self, now: u64, handheld: bool) {
        unsafe {
            touch_fill_n(
                self.samples[self.next].as_mut_ptr(),
                TOUCH_MAX as i32,
                now,
                i32::from(handheld),
            );
        }
        self.next = (self.next + 1) % RING;
        self.kept = (self.kept + 1).min(RING);
        self.at = now;
        self.handheld = handheld;
    }
    fn sample(&mut self) {
        // Read the clock under the lock so a concurrent poll cannot overtake
        // this one. Never consume latched edges while backfilling history.
        let now = unsafe { now_ns() };
        let handheld = unsafe { dm_opmode() } == 0;
        if self.kept == 0 && self.started != 0 {
            let older = (now.wrapping_sub(self.started) / TOUCH_PERIOD).min((RING - 1) as u64);
            for i in (1..=older).rev() {
                self.push(now.wrapping_sub(i * TOUCH_PERIOD), false);
            }
            self.push(now, handheld);
        } else if self.kept == 0
            || now.wrapping_sub(self.at) >= TOUCH_PERIOD
            || self.handheld != handheld
        {
            self.push(now, handheld);
        }
    }
}
static TOUCH: Mutex<TouchHistory> = Mutex::new(TouchHistory::EMPTY);
pub(super) fn reset_touch() {
    *guard(&TOUCH) = TouchHistory::EMPTY;
}
extern "C" fn init_touch() {
    let mut history = guard(&TOUCH);
    if history.started == 0 {
        history.started = unsafe { now_ns() };
    }
}
extern "C" fn init_touch2(_: i32, _: i32) {
    init_touch();
}

unsafe fn touch_read(out: Ptr, max: usize, n: i32) -> i32 {
    if n <= 0 || out.is_null() {
        return 0;
    }
    scripts::keys_sync();
    let stride = 16 + 40 * max;
    let mut history = guard(&TOUCH);
    history.sample();
    let count = history.kept.min(n as usize);
    for i in 0..count {
        let src = &history.samples[(history.next + RING - 1 - i) % RING];
        unsafe {
            let dst = out.cast::<u8>().add(i * stride);
            dst.copy_from_nonoverlapping(src.as_ptr(), stride);
            let fingers = dst.add(8).cast::<i32>();
            if fingers.read_unaligned() > max as i32 {
                fingers.write_unaligned(max as i32);
            }
        }
    }
    count as i32
}
macro_rules! touch_variants {
    ($($points:literal => $one:ident, $many:ident);+ $(;)?) => {$(
        unsafe extern "C" fn $one(out:Ptr) { unsafe {touch_read(out,$points,1);}}
        unsafe extern "C" fn $many(out:Ptr,n:i32)->i32 {unsafe {touch_read(out,$points,n)}}
    )+};
}
touch_variants! {
    1 => touch_1, touches_1;
    2 => touch_2, touches_2;
    3 => touch_3, touches_3;
    4 => touch_4, touches_4;
    5 => touch_5, touches_5;
    6 => touch_6, touches_6;
    7 => touch_7, touches_7;
    8 => touch_8, touches_8;
    9 => touch_9, touches_9;
    10 => touch_10, touches_10;
    11 => touch_11, touches_11;
    12 => touch_12, touches_12;
    13 => touch_13, touches_13;
    14 => touch_14, touches_14;
    15 => touch_15, touches_15;
    16 => touch_16, touches_16;
}
extern "C" fn init_gesture2(_: i32, _: i32) {}
unsafe extern "C" fn gestures(out: Ptr, n: i32) -> i32 {
    scripts::keys_sync();
    if unsafe { dm_opmode() } == 0 {
        unsafe { gesture_fill(out.cast(), n, now_ns()) }
    } else {
        0
    }
}

// Disconnected mouse, keyboard and development pad. History calls consume
// one sampling number even on a zero-length request. A single debug pad
// state, unlike its history, has no sampling number.
extern "C" fn noop() {}
extern "C" fn noop_arg(_: Arg) {}
extern "C" fn noop_handle(_: Handle) {}
extern "C" fn map(_: Ptr) {}
extern "C" fn mouse_states(_: Ptr, _: i32) -> i32 {
    0
}
extern "C" fn mouse_states_handle(_: Ptr, _: i32, _: Handle) -> i32 {
    0
}
unsafe fn disconnected(out: *mut u8, n: i32, stride: usize) -> i32 {
    let top = next_sample();
    for i in 0..n {
        unsafe {
            let record = out.add(i as usize * stride);
            record
                .cast::<i64>()
                .write_unaligned(top.wrapping_sub(i as i64));
            record.add(8).write_bytes(0, stride - 8);
        }
    }
    n.max(0)
}
unsafe extern "C" fn mouse_state(out: Ptr) {
    unsafe {
        disconnected(out.cast(), 1, 40);
    }
}
unsafe extern "C" fn mouse_state_handle(out: Ptr, _: Handle) {
    unsafe {
        mouse_state(out);
    }
}
unsafe extern "C" fn kbd_state(out: Ptr) {
    unsafe {
        kbd_states(out.cast(), 1);
    }
}
unsafe extern "C" fn kbd_states(out: *mut u8, n: i32) -> i32 {
    unsafe { disconnected(out, n, 48) }
}
unsafe extern "C" fn dbg_pad_state(out: Ptr) {
    unsafe {
        out.cast::<u8>().write_bytes(0, 32);
    }
}
unsafe extern "C" fn dbg_pad_states(out: *mut u8, n: i32) -> i32 {
    unsafe { disconnected(out, n, 32) }
}

// Pairing toggles succeed. As no npad advertises Palma, no connection can
// be acquired and all operations on a connection return the HID error.
const PALMA_INVALID_HANDLE: u32 = 202 | (3302 << 9);
extern "C" fn palma_boost(_: u32) {}
extern "C" fn palma_pair() -> u32 {
    0
}
unsafe extern "C" fn palma_handle(out: *mut u64, _: Handle) -> u32 {
    if !out.is_null() {
        unsafe { out.write_unaligned(0) }
    }
    PALMA_INVALID_HANDLE
}
macro_rules! palma_fail {
    ($($name:ident($($ty:ty),*));+ $(;)?)=>{$(
        extern "C" fn $name($(_: $ty),*)->u32{PALMA_INVALID_HANDLE}
    )+};
}
palma_fail! {
    palma_init(Arg);
    palma_bind(Arg,Ptr,i32);
    palma_op_info(Ptr,Arg);
    palma_play(Arg,*const u16);
    palma_fr(Arg,Arg);
    palma_step_on(Arg,u32);
    palma_app_read(Arg,i32,u64);
    palma_app_write(Arg,i32,u64,Arg);
    palma_act_write(Arg,*const u16,Arg);
    palma_led(Arg,*const u16,Arg,u64);
    palma_wave(Arg,Arg,*const u16,Arg,u64,u64);
    palma_db_set(Arg,i32);
}

#[rustfmt::skip]
#[unsafe(link_section = "__DATA,swforce")]
#[unsafe(no_mangle)]
static feo_hid_extra_services: [Entry; 117] = [
    service!(c"_ZN2nn3hid14FinalizeNmouseEv", c"merged mouse: nothing to release", nmouse_fini()),
    service!(c"_ZN2nn3hid26SetMergedNmouseSourceTypesENS_4util10BitFlagSetILi32ENS0_10NmouseTypeEEE", c"merged mouse sources: no device", nmouse_sources(u32)),
    service!(c"_ZN2nn3hid21GetMergedNmouseHandleEPNS0_12NmouseHandleE", c"merged mouse handle: 0, with no states", nmouse_merged(*mut u64) -> i32),
    service!(c"_ZN2nn3hid16GetNmouseTypeSetEPNS_4util10BitFlagSetILi32ENS0_10NmouseTypeEEENS0_12NmouseHandleE", c"mouse types: none", nmouse_types(*mut u32, u64) -> i32),
    service!(c"_ZN2nn3hid15GetNmouseStatesEPiPNS0_11NmouseStateEiNS0_12NmouseHandleE", c"mouse states: none", nmouse_states(*mut i32, Ptr, i32, u64) -> i32),
    service!(c"_ZN2nn3hid14InitializeJcmsEPvm", c"Joy-Con mouse sensor: no hid service; front ends may turn the sensors on", jcms_init(Ptr, u64)),
    service!(c"_ZN2nn3hid12FinalizeJcmsEv", c"Joy-Con mouse sensor: nothing to release", jcms_fini()),
    service!(c"_ZN2nn3hid13GetJcmsHandleERKjRKNS0_8JcmsTypeE", c"Joy-Con mouse sensor handle: npad id | type << 8, as the SDK makes it", jcms_handle(Handle, Handle) -> u32),
    service!(c"_ZN2nn3hid9StartJcmsERKNS0_10JcmsHandleE", c"Joy-Con mouse sensor: no sensor on the host", noop_handle(Handle)),
    service!(c"_ZN2nn3hid8StopJcmsERKNS0_10JcmsHandleE", c"Joy-Con mouse sensor: no sensor on the host", noop_handle(Handle)),
    service!(c"_ZN2nn3hid13GetJcmsStatesEPNS0_9JcmsStateEiRKNS0_10JcmsHandleE", c"Joy-Con mouse sensor states, newest first (none until a front end reports the sensor)", jcms_states(Ptr, i32, Handle) -> i32),
    service!(c"_ZN2nn3hid12GetJcmsStateEPNS0_9JcmsStateERKNS0_10JcmsHandleE", c"Joy-Con mouse sensor state: the newest (cleared until a front end reports the sensor)", jcms_state(Ptr, Handle)),
    service!(c"_ZN2nn3hid23SetSceneIdForPrivateAppEi", c"private application's HID scene: recorded", set_private_scene(i32)),
    service!(c"_ZN2nn3hid23GetSceneIdForPrivateAppEv", c"private application's HID scene: what the game set", get_private_scene() -> i32),
    service!(c"_ZN2nn3hid41EnableUnintendedHomeButtonInputProtectionERKjb", c"Home button protection: recorded and logged, the host handles Home itself", home_protect(Handle, bool)),
    service!(c"_ZN2nn3hid44IsUnintendedHomeButtonInputProtectionEnabledERKj", c"Home button protection: what the game set (off by default)", home_protect_on(Handle) -> bool),
    service!(c"_ZN2nn3hid25GetMousePointerSpeedScaleEv", c"mouse pointer speed setting: the default, 1.0", mouse_speed() -> f32),
    service!(c"_ZN2nn3hid16InitializeNmouseEPvmii", c"Joy-Con mouse pointer: no hid service; front ends may turn the sensors on", nmouse_init(Ptr, u64, i32, i32)),
    service!(c"_ZN2nn3hid16GetNmouseHandlesEPNS0_12NmouseHandleEij", c"Joy-Con mouse pointer handles: one per Joy-Con of the npad whose sensor reports", nmouse_handles(Ptr, i32, u32) -> i32),
    service!(c"_ZN2nn3hid32SetNmouseButtonConfigJoyLeftJcmsERKNS0_29NmouseButtonConfigJoyLeftJcmsE", c"Joy-Con mouse pointer: no sensor on the host", noop_arg(Arg)),
    service!(c"_ZN2nn3hid33SetNmouseButtonConfigJoyRightJcmsERKNS0_30NmouseButtonConfigJoyRightJcmsE", c"Joy-Con mouse pointer: no sensor on the host", noop_arg(Arg)),
    service!(c"_ZN2nn3hid16InitializeNmouseEPvmiiNS0_17NmousePointerTypeE", c"Joy-Con mouse pointer (with a pointer type): no hid service; no sensor on the host", nmouse_init_t(Ptr, u64, i32, i32, i32)),
    service!(c"_ZN2nn3hid22SetNmousePointerRangesEii", c"Joy-Con mouse pointer range: kept", nmouse_set_range(i32, i32)),
    service!(c"_ZN2nn3hid22GetNmousePointerRangesEPiS1_", c"Joy-Con mouse pointer range: the one set", nmouse_get_range(*mut i32, *mut i32)),
    service!(c"_ZN2nn3hid28SetNmousePointerMovementAreaEiiii", c"Joy-Con mouse pointer area: no device to apply it to", nmouse_area(i32, i32, i32, i32)),
    service!(c"_ZN2nn3hid21RestrictNmousePointerEffff", c"Joy-Con mouse pointer restriction: no device to apply it to", nmouse_restrict(f32, f32, f32, f32)),
    service!(c"_ZN2nn3hid34SetNmouseButtonConfigStandardMouseERKNS0_31NmouseButtonConfigStandardMouseE", c"USB mouse buttons: no mouse on the host", noop_arg(Arg)),
    service!(c"_ZN2nn3hid28GetStandardMouseNmouseHandleEPNS0_12NmouseHandleE", c"USB mouse handle: none (no mouse on the host)", nmouse_std(*mut u64) -> bool),
    service!(c"_ZN2nn3hid19EnableNmousePointerENS0_12NmouseHandleEb", c"mouse pointer on / off: the merged handle and a Joy-Con's take it", nmouse_enable(u64, u32) -> bool),
    service!(c"_ZN2nn3hid24SetNmousePointerPositionENS0_12NmouseHandleEii", c"mouse pointer position: a Joy-Con's pointer moves there; the merged handle takes it, with no device", nmouse_pos(u64, i32, i32) -> bool),
    service!(c"_ZN2nn3hid14GetNmouseStateEPNS0_11NmouseStateENS0_12NmouseHandleE", c"mouse state: a Joy-Con's pointer; none for the merged handle (no device)", nmouse_state(Ptr, u64) -> bool),
    service!(c"_ZN2nn3hid13GetNpadIdTypeEPjNS0_12NmouseHandleE", c"mouse's controller: none (no device)", nmouse_npad(*mut u32, u64) -> bool),
    service!(c"_ZN2nn3hid20IsVibrationPermittedEv", c"vibration permission: the app's rumble setting with an output sink installed", vib_permit() -> u32),
    service!(c"_ZN2nn3hid25GetVibrationDeviceHandlesEPNS0_21VibrationDeviceHandleEiRKjNS_4util10BitFlagSetILi32ENS0_12NpadStyleTagEEE", c"vibration handles for an npad ID and style", vib_handles(*mut u32, i32, Handle, u32) -> i32),
    service!(c"_ZN2nn3hid25InitializeVibrationDeviceERKNS0_21VibrationDeviceHandleE", c"vibration: initialize one channel", init_vib(Handle)),
    service!(c"_ZN2nn3hid18SendVibrationValueERKNS0_21VibrationDeviceHandleERKNS0_14VibrationValueE", c"vibration: update one channel", send_vib(Handle, *const Vibration)),
    service!(c"_ZN2nn3hid6detail19SendVibrationValuesEPKNS0_21VibrationDeviceHandleEPKNS0_14VibrationValueEi", c"vibration batch: update all channels atomically", send_vibs(Handle, *const Vibration, i32) -> u32),
    service!(c"_ZN2nn3hid15InitializeMouseEv", c"mouse; not provided by the host", noop()),
    service!(c"_ZN2nn3hid14GetMouseStatesEPNS0_10MouseStateEi", c"mouse states: 0 entries", mouse_states(Ptr, i32) -> i32),
    service!(c"_ZN2nn3hid15InitializeMouseERKNS0_11MouseHandleE", c"mouse initialization by handle", noop_handle(Handle)),
    service!(c"_ZN2nn3hid14GetMouseStatesEPNS0_10MouseStateEiRKNS0_11MouseHandleE", c"mouse states by handle", mouse_states_handle(Ptr, i32, Handle) -> i32),
    service!(c"_ZN2nn3hid13GetMouseStateEPNS0_10MouseStateE", c"mouse state: not connected (MouseState 0x28 bytes zeroed)", mouse_state(Ptr)),
    service!(c"_ZN2nn3hid13GetMouseStateEPNS0_10MouseStateERKNS0_11MouseHandleE", c"mouse state by handle: not connected (MouseState 0x28 bytes zeroed)", mouse_state_handle(Ptr, Handle)),
    service!(c"_ZN2nn3hid18InitializeKeyboardEv", c"keyboard; not provided by the host", noop()),
    service!(c"_ZN2nn3hid16GetKeyboardStateEPNS0_13KeyboardStateE", c"keyboard state: not connected (KeyboardState 0x30 bytes zeroed)", kbd_state(Ptr)),
    service!(c"_ZN2nn3hid17GetKeyboardStatesEPNS0_13KeyboardStateEi", c"keyboard state history: not connected (each 0x30-byte entry zeroed)", kbd_states(*mut u8, i32) -> i32),
    service!(c"_ZN2nn3kpr13GetKeyCodeMapEPNS0_10KeyCodeMapE", c"keyboard layout key code map: none (no keyboard; the caller's map is left as it is)", map(Ptr)),
    service!(c"_ZN2nn3hid21InitializeTouchScreenEv", c"connect to the hid touch screen; the host takes touch points from the front end", init_touch()),
    service!(c"_ZN2nn3hid21InitializeTouchScreenEii", c"connect to the hid touch screen (SDK 18 two-argument version); the host takes touch points from the front end", init_touch2(i32, i32)),
    service!(c"_ZN2nn3hid19GetTouchScreenStateILm1EEEvPNS0_16TouchScreenStateIXT_EEE", c"touch screen current state (touch points only in handheld mode)", touch_1(Ptr)),
    service!(c"_ZN2nn3hid20GetTouchScreenStatesILm1EEEiPNS0_16TouchScreenStateIXT_EEEi", c"touch screen states: the newest min(n, 16) of a 16-sample history, newest first (touch points only in handheld mode)", touches_1(Ptr, i32) -> i32),
    service!(c"_ZN2nn3hid19GetTouchScreenStateILm2EEEvPNS0_16TouchScreenStateIXT_EEE", c"touch screen current state (touch points only in handheld mode)", touch_2(Ptr)),
    service!(c"_ZN2nn3hid20GetTouchScreenStatesILm2EEEiPNS0_16TouchScreenStateIXT_EEEi", c"touch screen states: the newest min(n, 16) of a 16-sample history, newest first (touch points only in handheld mode)", touches_2(Ptr, i32) -> i32),
    service!(c"_ZN2nn3hid19GetTouchScreenStateILm3EEEvPNS0_16TouchScreenStateIXT_EEE", c"touch screen current state (touch points only in handheld mode)", touch_3(Ptr)),
    service!(c"_ZN2nn3hid20GetTouchScreenStatesILm3EEEiPNS0_16TouchScreenStateIXT_EEEi", c"touch screen states: the newest min(n, 16) of a 16-sample history, newest first (touch points only in handheld mode)", touches_3(Ptr, i32) -> i32),
    service!(c"_ZN2nn3hid19GetTouchScreenStateILm4EEEvPNS0_16TouchScreenStateIXT_EEE", c"touch screen current state (touch points only in handheld mode)", touch_4(Ptr)),
    service!(c"_ZN2nn3hid20GetTouchScreenStatesILm4EEEiPNS0_16TouchScreenStateIXT_EEEi", c"touch screen states: the newest min(n, 16) of a 16-sample history, newest first (touch points only in handheld mode)", touches_4(Ptr, i32) -> i32),
    service!(c"_ZN2nn3hid19GetTouchScreenStateILm5EEEvPNS0_16TouchScreenStateIXT_EEE", c"touch screen current state (touch points only in handheld mode)", touch_5(Ptr)),
    service!(c"_ZN2nn3hid20GetTouchScreenStatesILm5EEEiPNS0_16TouchScreenStateIXT_EEEi", c"touch screen states: the newest min(n, 16) of a 16-sample history, newest first (touch points only in handheld mode)", touches_5(Ptr, i32) -> i32),
    service!(c"_ZN2nn3hid19GetTouchScreenStateILm6EEEvPNS0_16TouchScreenStateIXT_EEE", c"touch screen current state (touch points only in handheld mode)", touch_6(Ptr)),
    service!(c"_ZN2nn3hid20GetTouchScreenStatesILm6EEEiPNS0_16TouchScreenStateIXT_EEEi", c"touch screen states: the newest min(n, 16) of a 16-sample history, newest first (touch points only in handheld mode)", touches_6(Ptr, i32) -> i32),
    service!(c"_ZN2nn3hid19GetTouchScreenStateILm7EEEvPNS0_16TouchScreenStateIXT_EEE", c"touch screen current state (touch points only in handheld mode)", touch_7(Ptr)),
    service!(c"_ZN2nn3hid20GetTouchScreenStatesILm7EEEiPNS0_16TouchScreenStateIXT_EEEi", c"touch screen states: the newest min(n, 16) of a 16-sample history, newest first (touch points only in handheld mode)", touches_7(Ptr, i32) -> i32),
    service!(c"_ZN2nn3hid19GetTouchScreenStateILm8EEEvPNS0_16TouchScreenStateIXT_EEE", c"touch screen current state (touch points only in handheld mode)", touch_8(Ptr)),
    service!(c"_ZN2nn3hid20GetTouchScreenStatesILm8EEEiPNS0_16TouchScreenStateIXT_EEEi", c"touch screen states: the newest min(n, 16) of a 16-sample history, newest first (touch points only in handheld mode)", touches_8(Ptr, i32) -> i32),
    service!(c"_ZN2nn3hid19GetTouchScreenStateILm9EEEvPNS0_16TouchScreenStateIXT_EEE", c"touch screen current state (touch points only in handheld mode)", touch_9(Ptr)),
    service!(c"_ZN2nn3hid20GetTouchScreenStatesILm9EEEiPNS0_16TouchScreenStateIXT_EEEi", c"touch screen states: the newest min(n, 16) of a 16-sample history, newest first (touch points only in handheld mode)", touches_9(Ptr, i32) -> i32),
    service!(c"_ZN2nn3hid19GetTouchScreenStateILm10EEEvPNS0_16TouchScreenStateIXT_EEE", c"touch screen current state (touch points only in handheld mode)", touch_10(Ptr)),
    service!(c"_ZN2nn3hid20GetTouchScreenStatesILm10EEEiPNS0_16TouchScreenStateIXT_EEEi", c"touch screen states: the newest min(n, 16) of a 16-sample history, newest first (touch points only in handheld mode)", touches_10(Ptr, i32) -> i32),
    service!(c"_ZN2nn3hid19GetTouchScreenStateILm11EEEvPNS0_16TouchScreenStateIXT_EEE", c"touch screen current state (touch points only in handheld mode)", touch_11(Ptr)),
    service!(c"_ZN2nn3hid20GetTouchScreenStatesILm11EEEiPNS0_16TouchScreenStateIXT_EEEi", c"touch screen states: the newest min(n, 16) of a 16-sample history, newest first (touch points only in handheld mode)", touches_11(Ptr, i32) -> i32),
    service!(c"_ZN2nn3hid19GetTouchScreenStateILm12EEEvPNS0_16TouchScreenStateIXT_EEE", c"touch screen current state (touch points only in handheld mode)", touch_12(Ptr)),
    service!(c"_ZN2nn3hid20GetTouchScreenStatesILm12EEEiPNS0_16TouchScreenStateIXT_EEEi", c"touch screen states: the newest min(n, 16) of a 16-sample history, newest first (touch points only in handheld mode)", touches_12(Ptr, i32) -> i32),
    service!(c"_ZN2nn3hid19GetTouchScreenStateILm13EEEvPNS0_16TouchScreenStateIXT_EEE", c"touch screen current state (touch points only in handheld mode)", touch_13(Ptr)),
    service!(c"_ZN2nn3hid20GetTouchScreenStatesILm13EEEiPNS0_16TouchScreenStateIXT_EEEi", c"touch screen states: the newest min(n, 16) of a 16-sample history, newest first (touch points only in handheld mode)", touches_13(Ptr, i32) -> i32),
    service!(c"_ZN2nn3hid19GetTouchScreenStateILm14EEEvPNS0_16TouchScreenStateIXT_EEE", c"touch screen current state (touch points only in handheld mode)", touch_14(Ptr)),
    service!(c"_ZN2nn3hid20GetTouchScreenStatesILm14EEEiPNS0_16TouchScreenStateIXT_EEEi", c"touch screen states: the newest min(n, 16) of a 16-sample history, newest first (touch points only in handheld mode)", touches_14(Ptr, i32) -> i32),
    service!(c"_ZN2nn3hid19GetTouchScreenStateILm15EEEvPNS0_16TouchScreenStateIXT_EEE", c"touch screen current state (touch points only in handheld mode)", touch_15(Ptr)),
    service!(c"_ZN2nn3hid20GetTouchScreenStatesILm15EEEiPNS0_16TouchScreenStateIXT_EEEi", c"touch screen states: the newest min(n, 16) of a 16-sample history, newest first (touch points only in handheld mode)", touches_15(Ptr, i32) -> i32),
    service!(c"_ZN2nn3hid19GetTouchScreenStateILm16EEEvPNS0_16TouchScreenStateIXT_EEE", c"touch screen current state (touch points only in handheld mode)", touch_16(Ptr)),
    service!(c"_ZN2nn3hid20GetTouchScreenStatesILm16EEEiPNS0_16TouchScreenStateIXT_EEEi", c"touch screen states: the newest min(n, 16) of a 16-sample history, newest first (touch points only in handheld mode)", touches_16(Ptr, i32) -> i32),
    service!(c"_ZN2nn3hid17InitializeGestureEv", c"connect to the hid gesture recognizer; the host recognizes gestures from the touch points", noop()),
    service!(c"_ZN2nn3hid17InitializeGestureEii", c"connect to the hid gesture recognizer (two-argument version); the host recognizes gestures from the touch points", init_gesture2(i32, i32)),
    service!(c"_ZN2nn3hid16GetGestureStatesEPNS0_12GestureStateEi", c"gesture states, newest first (handheld mode: recognized from the touch points; console mode: none)", gestures(Ptr, i32) -> i32),
    service!(c"_ZN2nn3hid18InitializeDebugPadEv", c"debug pad; the host has none", noop()),
    service!(c"_ZN2nn3hid16GetDebugPadStateEPNS0_13DebugPadStateE", c"debug pad state: not connected (all 0)", dbg_pad_state(Ptr)),
    service!(c"_ZN2nn3hid17GetDebugPadStatesEPNS0_13DebugPadStateEi", c"debug pad state history: not connected (each 32-byte entry zeroed)", dbg_pad_states(*mut u8, i32) -> i32),
    service!(c"_ZN2nn3hid22GetVibrationDeviceInfoEPNS0_19VibrationDeviceInfoERKNS0_21VibrationDeviceHandleE", c"vibration: linear resonant actuator, left or right", vib_info(*mut u32, Handle)),
    service!(c"_ZN2nn3hid24IsVibrationDeviceMountedERKNS0_21VibrationDeviceHandleE", c"vibration: device mounted when the handle names a valid npad channel", vib_mounted(Handle) -> u32),
    service!(c"_ZN2nn3hid27BeginForcedVibrationSessionEv", c"forced vibration session: the host has no system vibration setting for it to override", noop()),
    service!(c"_ZN2nn3hid25EndForcedVibrationSessionEv", c"forced vibration session ends: nothing to restore", noop()),
    service!(c"_ZN2nn3hid29IsOunceVibrationDeviceMountedERKNS0_21VibrationDeviceHandleE", c"vibration (Switch 2): device mounted when the handle names a valid npad channel", vib_mounted_ounce(Handle) -> u32),
    service!(c"_ZN2nn3hid23GetActualVibrationValueEPNS0_14VibrationValueERKNS0_21VibrationDeviceHandleE", c"vibration: last accepted channel value", vib_actual(*mut Vibration, Handle)),
    service!(c"_ZN2nn3hid17SetPalmaBoostModeEb", c"Poké Ball Plus boost mode; the host has no Poké Ball Plus", palma_boost(u32)),
    service!(c"_ZN2nn3hid24EnableAnyPalmaConnectionEv", c"Poké Ball Plus pairing; the host has none", palma_pair() -> u32),
    service!(c"_ZN2nn3hid25DisableAnyPalmaConnectionEv", c"Poké Ball Plus pairing; the host has none", palma_pair() -> u32),
    service!(c"_ZN2nn3hid24GetPalmaConnectionHandleEPNS0_21PalmaConnectionHandleERKj", c"Poké Ball Plus connection handle: none connected", palma_handle(*mut u64, Handle) -> u32),
    service!(c"_ZN2nn3hid15InitializePalmaERKNS0_21PalmaConnectionHandleE", c"Poké Ball Plus initialization: fails, none connected", palma_init(Arg) -> u32),
    service!(c"_ZN2nn3hid31BindPalmaOperationCompleteEventERKNS0_21PalmaConnectionHandleEPNS_2os15SystemEventTypeENS4_14EventClearModeE", c"Poké Ball Plus operation complete event: fails, none connected", palma_bind(Arg, Ptr, i32) -> u32),
    service!(c"_ZN2nn3hid21GetPalmaOperationInfoEPNS0_18PalmaOperationInfoERKNS0_21PalmaConnectionHandleE", c"Poké Ball Plus operation result: fails, none connected", palma_op_info(Ptr, Arg) -> u32),
    service!(c"_ZN2nn3hid17PlayPalmaActivityERKNS0_21PalmaConnectionHandleERKt", c"Poké Ball Plus activity: fails, none connected", palma_play(Arg, *const u16) -> u32),
    service!(c"_ZN2nn3hid18SetPalmaFrModeTypeERKNS0_21PalmaConnectionHandleERKNS0_15PalmaFrModeTypeE", c"Poké Ball Plus FR mode: fails, none connected", palma_fr(Arg, Arg) -> u32),
    service!(c"_ZN2nn3hid13ReadPalmaStepERKNS0_21PalmaConnectionHandleE", c"Poké Ball Plus step count: fails, none connected", palma_init(Arg) -> u32),
    service!(c"_ZN2nn3hid15EnablePalmaStepERKNS0_21PalmaConnectionHandleEb", c"Poké Ball Plus step counting: fails, none connected", palma_step_on(Arg, u32) -> u32),
    service!(c"_ZN2nn3hid14ResetPalmaStepERKNS0_21PalmaConnectionHandleE", c"Poké Ball Plus step count reset: fails, none connected", palma_init(Arg) -> u32),
    service!(c"_ZN2nn3hid27ReadPalmaApplicationSectionERKNS0_21PalmaConnectionHandleEim", c"Poké Ball Plus application section read: fails, none connected", palma_app_read(Arg, i32, u64) -> u32),
    service!(c"_ZN2nn3hid28WritePalmaApplicationSectionERKNS0_21PalmaConnectionHandleEimRKNS0_35PalmaApplicationSectionAccessBufferE", c"Poké Ball Plus application section write: fails, none connected", palma_app_write(Arg, i32, u64, Arg) -> u32),
    service!(c"_ZN2nn3hid19ReadPalmaUniqueCodeERKNS0_21PalmaConnectionHandleE", c"Poké Ball Plus unique code: fails, none connected", palma_init(Arg) -> u32),
    service!(c"_ZN2nn3hid25SetPalmaUniqueCodeInvalidERKNS0_21PalmaConnectionHandleE", c"Poké Ball Plus unique code reset: fails, none connected", palma_init(Arg) -> u32),
    service!(c"_ZN2nn3hid23WritePalmaActivityEntryERKNS0_21PalmaConnectionHandleERKtPKNS0_18PalmaActivityEntryE", c"Poké Ball Plus activity entry write: fails, none connected", palma_act_write(Arg, *const u16, Arg) -> u32),
    service!(c"_ZN2nn3hid28WritePalmaRgbLedPatternEntryERKNS0_21PalmaConnectionHandleERKtPKvm", c"Poké Ball Plus LED pattern write: fails, none connected", palma_led(Arg, *const u16, Arg, u64) -> u32),
    service!(c"_ZN2nn3hid19WritePalmaWaveEntryERKNS0_21PalmaConnectionHandleERKNS0_12PalmaWaveSetERKtPKvmm", c"Poké Ball Plus sound write: fails, none connected", palma_wave(Arg, Arg, *const u16, Arg, u64, u64) -> u32),
    service!(c"_ZN2nn3hid37GetPalmaDataBaseIdentificationVersionERKNS0_21PalmaConnectionHandleE", c"Poké Ball Plus database version: fails, none connected", palma_init(Arg) -> u32),
    service!(c"_ZN2nn3hid37SetPalmaDataBaseIdentificationVersionERKNS0_21PalmaConnectionHandleEi", c"Poké Ball Plus database version: fails, none connected", palma_db_set(Arg, i32) -> u32),
    service!(c"_ZN2nn3hid19SuspendPalmaFeatureERKNS0_21PalmaConnectionHandleERKNS_4util10BitFlagSetILi32ENS0_12PalmaFeatureEEE", c"Poké Ball Plus feature suspension: fails, none connected", palma_fr(Arg, Arg) -> u32),
    service!(c"_ZN2nn3hid16ReadPalmaPlayLogERKNS0_21PalmaConnectionHandleERKt", c"Poké Ball Plus play log read: fails, none connected", palma_play(Arg, *const u16) -> u32),
    service!(c"_ZN2nn3hid17ResetPalmaPlayLogERKNS0_21PalmaConnectionHandleERKt", c"Poké Ball Plus play log reset: fails, none connected", palma_play(Arg, *const u16) -> u32),
];
