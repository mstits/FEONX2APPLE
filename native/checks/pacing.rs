//! Synthetic display-link sequences. Both policies see the same clock and queue.
#[allow(dead_code)]
mod parity;
use std::ptr::null_mut;

#[derive(Default)]
#[repr(C)]
struct Pacer {
    target: u64,
}
#[derive(Default, Debug, PartialEq)]
#[repr(C)]
struct Health {
    prev: i32,
    skips: u32,
    clean: u32,
}
#[derive(Default, Debug, PartialEq)]
#[repr(C)]
struct Drain {
    run: i32,
    since: f64,
    min_age: f64,
    early: i32,
    min_woke: i32,
    early_since: f64,
    backoff: u32,
    active: i32,
    standing: u32,
    held: u32,
    drains: u64,
    entries: u64,
}

parity::paired! {
    fn nvn_link_tick_period(rate:i32, virtual_period:f64, screen:i32, vrr:i32) -> f64;
    fn nvn_period_hz(period:f64) -> i32;
    fn nvn_screen_too_slow(rate:i32,screen:i32) -> i32;
    fn nvn_pace(state:*mut Pacer,now:u64,period:u64) -> u64;
    fn nvn_pace_follow(state:*mut Pacer,now:u64);
    fn nvn_link_latch_reach(room:f64,tick:f64) -> f64;
    fn nvn_link_latch_wait(cb:f64, target:f64,tick:f64,misses:u32,woken:u64,end:i32) -> f64;
    fn nvn_link_latch_check(health:*mut Health,gap:f64,tick:f64,late:i32,fresh:i32) -> i32;
    fn nvn_link_drain_spare(age:f64,tick:f64) -> i32;
    fn nvn_link_latch_spare(age:f64,lead:f64,gpu:f64,room:f64,tick:f64) -> i32;
    fn nvn_link_drain_next(state:*mut Drain,now:f64,age:f64,tick:f64,blocked:f64,ok:i32,lead:f64,gpu:f64,room:f64) -> i32;
}

// Compare the return of a stateless function and reuse it as the next input.
macro_rules! both {
    ($f:ident, $($arg:expr),+) => {{
        let actual=native::$f($($arg),+);
        assert_eq!(actual, reference::$f($($arg),+), stringify!($f));
        actual
    }};
}

fn main() {
    const SCREENS: [i32; 11] = [0, 30, 48, 50, 60, 75, 90, 120, 144, 165, 240];
    let (mut total, mut latches) = (0, 0);
    for trial in 0..200usize {
        let rate = 30 << (trial % 3);
        let screen = SCREENS[trial % SCREENS.len()];
        let vrr = ((trial / 3) % 2) as i32;
        let virtual_period = if trial % 13 == 0 { 1.0 / 90.0 } else { 0.0 };
        let (mut p, mut q) = (Pacer::default(), Pacer::default());
        let (mut a, mut b) = (Health::default(), Health::default());
        let (mut x, mut y) = (Drain::default(), Drain::default());
        // SAFETY: both APIs receive independent, initialized C-layout records.
        // Compare fields directly rather than depending on padding bytes.
        unsafe {
            let tick = both!(nvn_link_tick_period, rate, virtual_period, screen, vrr);
            both!(nvn_period_hz, tick);
            both!(nvn_screen_too_slow, rate, screen);
            let period = (tick * 1e9) as u64;
            let mut now = 1;
            for i in 0..1600usize {
                let index = i + trial;
                now += if index % 31 == 0 {
                    period * 3
                } else {
                    period - 10
                };
                if index % 13 == 0 {
                    native::nvn_pace_follow(&mut p, now);
                    reference::nvn_pace_follow(&mut q, now);
                } else {
                    let step = if index % 109 == 0 { 0 } else { period };
                    assert_eq!(
                        native::nvn_pace(&mut p, now, step),
                        reference::nvn_pace(&mut q, now, step)
                    );
                }
                assert_eq!(p.target, q.target);
                let cb = now as f64 * 1e-9;
                let room = tick * ((trial % 7 + 1) as f64 * 0.5);
                let lead = if trial % 9 == 0 { -1.0 } else { tick / 12.0 };
                let gpu = if trial % 5 == 0 {
                    -1.0
                } else if trial % 4 == 0 {
                    room * 0.99
                } else {
                    room * 0.25
                };
                let gap = if index % 137 == 0 {
                    0.3
                } else if index % 17 == 0 {
                    tick * 1.5
                } else {
                    tick
                };
                let age = if i < 600 {
                    tick * 2.25
                } else if i < 1300 {
                    -tick * 0.1
                } else {
                    tick * 0.95
                };
                let late = i32::from(index % 103 == 0);
                let fresh = i32::from(i < 8);
                a.prev = i32::from(index % 43 != 0);
                b.prev = a.prev;
                both!(nvn_link_latch_reach, room, tick);
                both!(
                    nvn_link_latch_wait,
                    cb,
                    cb + room,
                    tick,
                    (index % 13) as u32,
                    i as u64,
                    i32::from(i % 211 == 0)
                );
                assert_eq!(
                    native::nvn_link_latch_check(&mut a, gap, tick, late, fresh),
                    reference::nvn_link_latch_check(&mut b, gap, tick, late, fresh)
                );
                assert_eq!(a, b, "trial {trial} frame {i}");
                both!(nvn_link_drain_spare, age, tick);
                both!(nvn_link_latch_spare, age, lead, gpu, room, tick);
                let blocked = if i % 571 == 0 { 0.0 } else { tick * 0.8 };
                let ok = i32::from(i % 557 != 0);
                let request = native::nvn_link_drain_next(
                    &mut x, cb, age, tick, blocked, ok, lead, gpu, room,
                );
                assert_eq!(
                    request,
                    reference::nvn_link_drain_next(
                        &mut y, cb, age, tick, blocked, ok, lead, gpu, room
                    )
                );
                assert_eq!(x, y, "trial {trial} frame {i}");
                total += i32::from(request != 0);
                latches += i32::from(request & 0x100 != 0);
            }
        }
    }
    assert!(total > latches && latches > 0);
    // Rust rejects null records before touching state. Keep those out of the C oracle.
    unsafe {
        assert_eq!(native::nvn_pace(null_mut(), 0, 0), 0);
        assert_eq!(native::nvn_link_latch_check(null_mut(), 1.0, 1.0, 0, 0), 0);
        assert_eq!(
            native::nvn_link_drain_next(null_mut(), 1.0, 1.0, 1.0, 1.0, 1, 1.0, 1.0, 1.0),
            0
        );
        assert_eq!(native::nvn_screen_too_slow(i32::MAX, i32::MAX), 0);
    }
    println!(
        "Pacing parity passed, 200 sequences, 320000 frames, {total} drains, {latches} latch requests"
    );
}
