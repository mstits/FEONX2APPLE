//! Synthetic Metal timing histories against the pinned GPU clock keeper.
mod parity;
use parity::Rng;
use std::ptr::{null, null_mut};

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Keeper {
    p_min: f64,
    p_cap: f64,
    period: f64,
    run: f64,
    run_n: u32,
    t_short: u64,
    short_n: u32,
    state: i32,
    cap_raised: i32,
    losses: i32,
    t_state: u64,
    cool_ns: u64,
    probes: u32,
    won: u32,
    lost: u32,
    sustain: i32,
    t_light: u64,
    sustains: u32,
    armed: i32,
    t_won: u64,
    t_armed: u64,
    fails: i32,
    t_block: u64,
    block_ns: u64,
    relapses: u32,
    relapse_s: f64,
    lapsed: i32,
    rearms: u32,
}
const _: () = assert!(size_of::<Keeper>() == 176 && align_of::<Keeper>() == 8);

parity::paired! {
    fn nvn_gpu_keep_min(k: *const Keeper) -> f64;
    fn nvn_gpu_keep_longer(k: *const Keeper) -> i32;
    fn nvn_gpu_keep_scripted(k: *const Keeper) -> i32;
    fn nvn_gpu_keep_spin(k: *const Keeper) -> i32;
    fn nvn_gpu_keep_sustain_start(k: *mut Keeper, now: u64);
    fn nvn_gpu_keep_sustain_end(k: *mut Keeper, now: u64);
    fn nvn_gpu_keep_cap(k: *mut Keeper, period: f64);
    fn nvn_gpu_keep_try_clear(k: *mut Keeper, now: u64);
    fn nvn_gpu_keep_period(k: *mut Keeper, period: f64, now: u64);
    fn nvn_gpu_keep_step(k: *mut Keeper, now: u64, gpu_ms: f64, allowed: i32) -> i32;
}

struct Pair {
    rust: Keeper,
    c: Keeper,
    trial: u32,
}

// Give each implementation its own initialized C record. Compare every field
// after every operation, ignoring the struct's padding bytes.
macro_rules! update {
    ($method:ident, $symbol:ident, $($arg:ident: $ty:ty),+) => {
        fn $method(&mut self, $($arg: $ty),+) {
            unsafe {
                native::$symbol(&mut self.rust, $($arg),+);
                reference::$symbol(&mut self.c, $($arg),+);
            }
            self.check(stringify!($symbol));
        }
    };
}

impl Pair {
    update!(cap, nvn_gpu_keep_cap, period: f64);
    update!(present, nvn_gpu_keep_period, period: f64, now: u64);
    update!(clear, nvn_gpu_keep_try_clear, now: u64);
    update!(start, nvn_gpu_keep_sustain_start, now: u64);
    update!(end, nvn_gpu_keep_sustain_end, now: u64);

    fn step(&mut self, now: u64, gpu_ms: f64, allowed: i32) -> usize {
        let event = unsafe { native::nvn_gpu_keep_step(&mut self.rust, now, gpu_ms, allowed) };
        let expected = unsafe { reference::nvn_gpu_keep_step(&mut self.c, now, gpu_ms, allowed) };
        assert_eq!(event, expected, "trial {} at {now} ns", self.trial);
        self.check("step");
        event as usize
    }

    fn check(&self, operation: &str) {
        assert_eq!(self.rust, self.c, "trial {} after {operation}", self.trial);
        unsafe {
            assert_eq!(
                native::nvn_gpu_keep_min(&self.rust),
                reference::nvn_gpu_keep_min(&self.c)
            );
            assert_eq!(
                native::nvn_gpu_keep_longer(&self.rust),
                reference::nvn_gpu_keep_longer(&self.c)
            );
            assert_eq!(
                native::nvn_gpu_keep_scripted(&self.rust),
                reference::nvn_gpu_keep_scripted(&self.c)
            );
            assert_eq!(
                native::nvn_gpu_keep_spin(&self.rust),
                reference::nvn_gpu_keep_spin(&self.c)
            );
        }
    }
}

fn boundaries() {
    // Rust accepts null on all host entry points. The C reference requires a record.
    unsafe {
        assert_eq!(native::nvn_gpu_keep_min(null()), 0.0);
        assert_eq!(native::nvn_gpu_keep_longer(null()), 0);
        assert_eq!(native::nvn_gpu_keep_scripted(null()), 0);
        assert_eq!(native::nvn_gpu_keep_spin(null()), 0);
        native::nvn_gpu_keep_sustain_start(null_mut(), 1);
        native::nvn_gpu_keep_sustain_end(null_mut(), 1);
        native::nvn_gpu_keep_cap(null_mut(), 0.0);
        native::nvn_gpu_keep_try_clear(null_mut(), 1);
        native::nvn_gpu_keep_period(null_mut(), 0.0, 1);
        assert_eq!(native::nvn_gpu_keep_step(null_mut(), 0, 1.0, 1), 0);
    }
    let p = 1.0 / 60.0;
    let k = Keeper {
        p_min: p,
        run: p,
        run_n: u32::MAX,
        short_n: u32::MAX,
        state: 3,
        losses: 4,
        cool_ns: 64_000_000_000,
        t_short: 1,
        probes: u32::MAX,
        won: u32::MAX,
        sustains: u32::MAX,
        ..Default::default()
    };
    let mut pair = Pair {
        rust: k,
        c: k,
        trial: 0,
    };
    pair.present(p, 0);
    pair.clear(4_000_000_000);
    pair.clear(4_000_000_001);
    pair.start(0);
    pair.end(1);
    pair.present(2.0 * p, 0);
    pair.step(0, 30.0, -1);
    pair.present(p, 0);
    pair.step(0, -1.0, 1);
    assert_eq!(pair.rust.t_won, 1);
    for invalid in [0.0, -1.0, f64::NAN, f64::NEG_INFINITY, f64::INFINITY] {
        pair.cap(invalid);
        pair.present(invalid, u64::MAX);
        pair.step(u64::MAX, invalid, 0);
    }
}

fn main() {
    boundaries();
    const TRIALS: u32 = 256;
    const STEPS: usize = 768;
    let mut events = [0u32; 8];
    for trial in 1..=TRIALS {
        let mut rng = Rng(0x91ff_6280 ^ trial);
        let tick =
            1.0 / [24.0, 30.0, 48.0, 59.94, 60.0, 90.0, 120.0, 144.0][trial as usize / 2 % 8];
        let k = Keeper {
            sustain: (trial & 1) as i32,
            ..Default::default()
        };
        let mut pair = Pair {
            rust: k,
            c: k,
            trial,
        };
        let mut now = 0u64;
        // Stray faster frames before the first stable run, then periods on
        // both sides of the run, longer-hold and scripted-hold boundaries.
        for _ in 0..rng.word() % 30 {
            pair.present(tick * 0.5, now);
            now += (tick * 5e8) as u64;
        }
        for _ in 0..30 {
            pair.present(tick, now);
            now += (tick * 1e9) as u64;
        }
        let fit = 0.6 * tick * 1e3;
        let light = 0.4 * tick * 1e3;
        for _ in 0..STEPS {
            match rng.word() % 64 {
                0 => pair.cap(tick * 2.0),
                1 => pair.cap(tick * 1.01),
                2 => pair.cap((tick * 1.01).next_up()),
                3..=7 => pair.cap(0.0),
                _ => {}
            }
            let period = match rng.word() % 24 {
                0 => f64::NAN,
                1 => tick * 0.99,
                2 => tick * 1.01,
                3 => tick * 1.5,
                4 => (tick * 1.5).next_up(),
                5 => (tick * 2.5).next_down(),
                6 => tick * 2.5,
                7 => tick * 3.0,
                8..=14 => tick * 2.0,
                _ => tick,
            };
            let gpu_ms = match rng.word() % 12 {
                0 => -1.0,
                1 => f64::NAN,
                2 => light.next_down(),
                3 => light,
                4 => fit,
                5 => fit.next_up(),
                _ => tick * f64::from(rng.word() % 1800),
            };
            let allowed = i32::from(!rng.word().is_multiple_of(13));
            pair.present(period, now);
            events[pair.step(now, gpu_ms, allowed)] += 1;
            // Include pauses, stale samples and exact timeout boundaries.
            now = match rng.word() % 32 {
                0 => now.saturating_sub(100_000_000),
                1 => now + 3_000_000_000,
                2 => now + 3_999_999_999,
                3 => now + 4_000_000_000,
                4 => now + 10_000_000_000,
                5 => now + 60_000_000_000,
                _ => now + 50_000_000,
            };
        }
    }
    assert!(events.iter().all(|&n| n > 0), "event coverage {events:?}");
    println!(
        "GPU keeper parity passed, {TRIALS} histories, {} steps, all eight events",
        TRIALS as usize * STEPS
    );
}
