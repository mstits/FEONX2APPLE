// SPDX-License-Identifier: MIT
//! Run Rust channels using the reference adapter's serial queue and virtual clock.
#[path = "haptics_core.rs"]
mod core_haptics;
#[path = "haptics.rs"]
mod haptics;
mod haptics_mocks;
use haptics_mocks::{channel, fake, pooled};
#[allow(dead_code)]
#[path = "metal_library.rs"]
mod metal_library;
use haptics::*;
use metal_library::{Id, Owned, objc_msgSend, sel_registerName, send, string};
use std::ffi::{CStr, c_char, c_void};
use std::ptr::{null, null_mut};
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicU64, Ordering},
};
const NIL: Id = null_mut();
const SECOND: u64 = 1_000_000_000;
unsafe extern "C" {
    static GCProductCategoryDualSense: Id;
    static _NSConcreteStackBlock: [Id; 32];
    fn objc_retain(obj: Id) -> Id;

    fn check_now() -> u64;
    fn schedule(delay: u64, data: Id, task: unsafe extern "C" fn(Id));
}
fn now_ns() -> u64 {
    unsafe { check_now() }
}
fn ns(s: &CStr) -> Id {
    unsafe { string(s) }
}
fn text(obj: Id) -> String {
    unsafe {
        let s = send!(obj,c"UTF8String";*const c_char);
        if s.is_null() {
            String::new()
        } else {
            CStr::from_ptr(s).to_string_lossy().into_owned()
        }
    }
}
enum Route {
    Core(core_haptics::Channels),
    None,
}
struct Outputs {
    routes: [Route; 8],
}
// The test queue serializes all accesses to controller objects.
unsafe impl Send for Outputs {}
struct Session {
    gain: f32,
    minimum: f32,
}
impl Session {
    fn level(&self, x: f32) -> f32 {
        if x <= self.minimum {
            0.0
        } else {
            (x - self.minimum) / (1.0 - self.minimum)
        }
    }
    fn report(&self) -> bool {
        true
    }
    fn after<F: FnOnce(&Arc<Session>, &mut Outputs) + Send + 'static>(
        self: &Arc<Self>,
        ns: u64,
        job: F,
    ) {
        unsafe extern "C" fn run<F: FnOnce(&Arc<Session>, &mut Outputs)>(data: Id) {
            let (ctx, job) = *unsafe { Box::from_raw(data.cast::<(Arc<Session>, F)>()) };
            job(&ctx, &mut state().lock().unwrap().1);
        }
        let data = Box::into_raw(Box::new((self.clone(), job)));
        unsafe { schedule(ns, data.cast(), run::<F>) }
    }
    fn post<F: FnOnce(&Arc<Session>, &mut Outputs) + Send + 'static>(self: &Arc<Self>, job: F) {
        self.after(u64::MAX, job);
    }
}
fn state() -> &'static Mutex<(Arc<Session>, Outputs)> {
    static STATE: OnceLock<Mutex<(Arc<Session>, Outputs)>> = OnceLock::new();
    STATE.get_or_init(|| {
        Mutex::new((
            Arc::new(Session {
                gain: 1.,
                minimum: 0.,
            }),
            Outputs {
                routes: [const { Route::None }; 8],
            },
        ))
    })
}
#[unsafe(no_mangle)]
extern "C" fn check_configure(controller: Id, gain: f32, minimum: f32) {
    let (ctx, out) = &mut *state().lock().unwrap();
    if let Route::Core(channels) = &mut out.routes[0] {
        channels.stop(ctx, 0);
    }
    *ctx = Arc::new(Session { gain, minimum });
    let channels = unsafe { core_haptics::configure(0, controller) };
    let active = channels.is_some();
    out.routes[0] = channels.map_or(Route::None, Route::Core);
    dm_haptics_route(0, active as i32);
}
#[unsafe(no_mangle)]
extern "C" fn check_apply(s: Snapshot) {
    let (ctx, out) = &mut *state().lock().unwrap();
    if let Route::Core(channels) = &mut out.routes[0] {
        channels.apply(ctx, s);
    }
}
#[unsafe(no_mangle)]
extern "C" fn check_stop() {
    let (ctx, out) = &mut *state().lock().unwrap();
    if let Route::Core(channels) = &mut out.routes[0] {
        channels.stop(ctx, 0);
    }
}

unsafe extern "C" {
    fn mock_setup(faults: bool);
    fn mock_begin(pad: Id, rust: bool, scale: f32, cutoff: f32) -> u64;
    fn mock_send(a: f32, b: f32);
    fn mock_advance(seconds: f64);
    fn mock_snapshot(h: Id, start: u64) -> Id;
    fn mock_save_reset(h: Id) -> Id;
    fn mock_invoke(reset: Id);
    fn mock_disconnect(rust: bool);
    fn mock_pending() -> usize;
}

fn compare(case: std::fmt::Arguments, expected: &[Owned], actual: &[Owned]) {
    assert_eq!(expected.len(), actual.len(), "{case} snapshot count");
    for (step, (a, b)) in expected.iter().zip(actual).enumerate() {
        // Both arrays contain immutable snapshots of the pinned mock objects.
        unsafe {
            if !send!(a.0, c"isEqual:", Id => b.0; bool) {
                let describe = |obj| text(send!(obj, c"description"; Id));
                panic!(
                    "{case} step {step} expected {} actual {}",
                    describe(a.0),
                    describe(b.0)
                );
            }
        }
    }
}

#[cfg(hapt_faults)]
mod hapt;

#[cfg(not(hapt_faults))]
fn exercise(i: i32, rust: bool, reset_delay: f64) -> Vec<Owned> {
    unsafe extern "C" {
        fn mock_raise(h: Id);
        fn mock_interrupt(h: Id);
        fn mock_stop(rust: bool);
    }
    let h = fake(c"TestHaptics");
    let pad = channel(&h, i % 6, i / 6 % 2 == 1, i / 12 % 6, 1 + i / 72 % 2);
    let gain = if i < 144 { 1. } else { 2.5 };
    // Match Clang's arm64 contraction so all input amplitudes are bit-exact.
    let a = ((i % 13) as f32).mul_add(0.01, 0.37);
    let b = ((i % 11) as f32).mul_add(-0.01, 0.63);
    // The mock owns its engines throughout the run, even after disconnect.
    // The saved block and each recorded snapshot have independent +1 retains.
    unsafe {
        let start = mock_begin(pad.0, rust, gain, (i % 7) as f32 * 0.045);
        let snapshot = || Owned(mock_snapshot(h.0, start));
        mock_send(a, b);
        let mut trace = vec![snapshot()];
        let old = Owned(mock_save_reset(h.0));
        mock_send(a, b);
        mock_advance(0.41);
        trace.push(snapshot());
        mock_send(0., 0.);
        mock_advance(0.72);
        mock_send(b, a);
        mock_advance(1.03);
        trace.push(snapshot());
        match i % 3 {
            0 => {
                mock_raise(h.0);
                mock_send(a, 0.);
            }
            1 => mock_interrupt(h.0),
            _ => mock_stop(rust),
        }
        trace.push(snapshot());
        mock_send(a, b);
        // Allow either 1.17 or 0.97 seconds after the saved reset. A live
        // sibling player crosses its one-second idle deadline only in the
        // first case, independent of dispatch queue scheduling.
        if reset_delay != 0. {
            mock_advance(reset_delay);
        }
        mock_invoke(old.0);
        mock_advance(1.17 - reset_delay);
        mock_send(b, a);
        trace.push(snapshot());
        mock_send(0., 0.);
        if i % 8 == 0 {
            mock_raise(h.0);
        }
        mock_advance(1.55);
        trace.push(snapshot());
        mock_disconnect(rust);
        mock_invoke(old.0);
        mock_advance(2.);
        trace.push(snapshot());
        dm_haptics_init(None, 0);
        assert_eq!(mock_pending(), 0, "case {i} left timers behind");
        trace
    }
}

fn main() {
    pooled(|| {
        unsafe { mock_setup(cfg!(hapt_faults)) };
        #[cfg(hapt_faults)]
        hapt::run();
        #[cfg(not(hapt_faults))]
        {
            for delay in [0., 0.2] {
                for i in 0..288 {
                    pooled(|| {
                        compare(
                            format_args!("case {i} reset delay {delay}"),
                            &exercise(i, false, delay),
                            &exercise(i, true, delay),
                        )
                    });
                }
            }
            println!(
                "Core Haptics matched 576 mock route, pulse, failure, interruption and recovery sequences"
            );
        }
    });
}
