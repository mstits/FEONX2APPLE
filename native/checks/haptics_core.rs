// SPDX-License-Identifier: MIT
//! Run Rust channels using the reference adapter's serial queue and virtual clock.
#[path = "haptics_core.rs"]
mod core_haptics;
#[path = "haptics.rs"]
mod haptics;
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
    fn run_check();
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
fn main() {
    unsafe { run_check() }
}
