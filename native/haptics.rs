//! Controller vibration state shared by the HID service and macOS output.
//! One lock serializes a whole batch, including its ordered notifications.
//! As specified in hle_haptics.h the sink only enqueues and must not reenter.
use std::sync::{Mutex, MutexGuard};

const PLAYERS: usize = 8;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Default)]
pub struct Vibration {
    pub(crate) low: f32,
    pub(crate) low_hz: f32,
    pub(crate) high: f32,
    pub(crate) high_hz: f32,
}

#[repr(C)]
pub struct Update {
    player: i32,
    motor: i32,
    value: Vibration,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Snapshot {
    pub(crate) player: i32,
    pub(crate) epoch: u64,
    pub(crate) motors: [Vibration; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Level {
    pub(crate) intensity: f32,
    pub(crate) sharpness: f32,
}

const _: () = {
    assert!(size_of::<Vibration>() == 16 && size_of::<Update>() == 24);
    assert!(size_of::<Snapshot>() == 48 && size_of::<Level>() == 8);
    assert!(core::mem::offset_of!(Snapshot, epoch) == 8);
};

const IDLE: Vibration = Vibration {
    low: 0.0,
    low_hz: 160.0,
    high: 0.0,
    high_hz: 320.0,
};

fn amplitude(x: f32) -> f32 {
    // Canonicalize minus zero too, so equality matches the byte comparison.
    if x.is_finite() && x > 0.0 {
        x.min(1.0)
    } else {
        0.0
    }
}

fn frequency(x: f32, fallback: f32) -> f32 {
    if x.is_finite() && x > 0.0 {
        x.clamp(40.0, 1250.0)
    } else {
        fallback
    }
}

impl Vibration {
    fn sanitized(self) -> Self {
        Self {
            low: amplitude(self.low),
            low_hz: frequency(self.low_hz, IDLE.low_hz),
            high: amplitude(self.high),
            high_hz: frequency(self.high_hz, IDLE.high_hz),
        }
    }
}

type Sink = Option<extern "C" fn(Snapshot)>;

struct State {
    players: [Snapshot; PLAYERS],
    sink: Sink,
    routes: u32,
    suspended: u32,
    enabled: i32,
}

static STATE: Mutex<State> = Mutex::new(State {
    players: [Snapshot {
        player: 0,
        epoch: 0,
        motors: [IDLE; 2],
    }; PLAYERS],
    sink: None,
    routes: 0,
    suspended: 0,
    enabled: 0,
});

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|err| err.into_inner())
}

impl State {
    fn clear(&mut self, index: usize) {
        let slot = &mut self.players[index];
        slot.player = index as i32;
        slot.epoch = slot.epoch.wrapping_add(1);
        slot.motors = [IDLE; 2];
        if let Some(sink) = self.sink {
            sink(*slot);
        }
    }

    fn reset(&mut self) {
        for p in 0..PLAYERS {
            self.clear(p);
        }
    }

    fn enabled(&self) -> bool {
        self.enabled != 0 && self.sink.is_some()
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_haptics_init(sink: Sink, enabled: i32) {
    let mut s = state();
    s.sink = sink;
    s.enabled = enabled;
    s.routes = 0;
    s.suspended = 0;
    s.reset();
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_haptics_set_enabled(on: i32) {
    let mut s = state();
    let enabled = i32::from(on != 0);
    if s.enabled != enabled {
        s.enabled = enabled;
        s.reset();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_haptics_route(player: i32, on: i32) {
    let index = player as usize;
    if index >= PLAYERS {
        return;
    }
    let mut s = state();
    let bit = 1 << index;
    if on != 0 {
        s.routes |= bit;
    } else {
        s.routes &= !bit;
    }
    // A route may represent a new physical controller in the same slot.
    s.clear(index);
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_haptics_clear(player: i32) {
    if (player as usize) < PLAYERS {
        state().clear(player as usize);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_haptics_epoch(player: i32) -> u64 {
    state()
        .players
        .get(player as usize)
        .map_or(0, |slot| slot.epoch)
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_haptics_enabled() -> i32 {
    i32::from(state().enabled())
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_haptics_available() -> u32 {
    let s = state();
    if s.enabled() { s.routes } else { 0 }
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_haptics_suspend(reason: u32, on: i32) {
    let mut s = state();
    let before = s.suspended;
    if on != 0 {
        s.suspended |= reason;
    } else {
        s.suspended &= !reason;
    }
    if before != s.suspended {
        s.reset();
    }
}

/// # Safety
/// For a positive count, non-null updates must point to count readable records.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_haptics_send(updates: *const Update, count: i32) {
    if updates.is_null() || count <= 0 {
        return;
    }
    let mut s = state();
    let Some(sink) = s.sink else { return };
    if s.enabled == 0 || s.suspended != 0 {
        return;
    }

    let mut changed = 0u32;
    for u in unsafe { core::slice::from_raw_parts(updates, count as usize) } {
        let (p, m) = (u.player as usize, u.motor as usize);
        if p >= PLAYERS || m >= 2 || s.routes & (1 << p) == 0 {
            continue;
        }
        let value = u.value.sanitized();
        if s.players[p].motors[m] != value {
            s.players[p].motors[m] = value;
            changed |= 1 << p;
        }
    }
    // At most one snapshot per player, in ascending order even for sparse batches.
    while changed != 0 {
        let p = changed.trailing_zeros() as usize;
        sink(s.players[p]);
        changed &= changed - 1;
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_haptics_actual(player: i32, motor: i32) -> Vibration {
    let (p, m) = (player as usize, motor as usize);
    if p >= PLAYERS || m >= 2 {
        return IDLE;
    }
    let s = state();
    if s.enabled != 0 && s.suspended == 0 && s.routes & (1 << p) != 0 {
        s.players[p].motors[m]
    } else {
        IDLE
    }
}

/// # Safety
/// For a positive count, non-null values must point to count readable records.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_haptics_level(
    values: *const Vibration,
    count: i32,
    gain: f32,
) -> Level {
    let mut power = 0.0;
    let mut weighted = 0.0;
    if !values.is_null() && count > 0 {
        for &raw in unsafe { core::slice::from_raw_parts(values, count as usize) } {
            let v = raw.sanitized();
            let low = v.low * v.low;
            let high = v.high * v.high;
            power += low + high;
            // Match the arm64 host's fused low-band multiply/add.
            weighted += low.mul_add((v.low_hz / 40.0).ln(), high * (v.high_hz / 40.0).ln());
        }
    }
    let gain = if gain.is_finite() && gain >= 0.0 {
        gain
    } else {
        0.0
    };
    Level {
        intensity: (power.sqrt() * gain).min(1.0),
        sharpness: if power > 0.0 {
            (weighted / (power * (1250.0f32 / 40.0).ln())).min(1.0)
        } else {
            0.0
        },
    }
}
