// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Mac thermal and Low Power Mode diagnostics for windowed and windowless runs.
use crate::{
    front::class,
    metal_library::{Id, objc_msgSend, sel_registerName, send},
};
use std::{ffi::c_char, ptr::null_mut, sync::Once};

unsafe extern "C" {
    static NSProcessInfoThermalStateDidChangeNotification: Id;
    static NSProcessInfoPowerStateDidChangeNotification: Id;
    static _NSConcreteStackBlock: [Id; 32];
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn dm_log(format: *const c_char, ...);
}

fn uptime_ns() -> u64 {
    const CLOCK_UPTIME_RAW: u32 = 8;
    unsafe { clock_gettime_nsec_np(CLOCK_UPTIME_RAW) }
}

fn process_info() -> Id {
    unsafe { send!(class(c"NSProcessInfo"), c"processInfo"; Id) }
}

fn thermal_state(info: Id) -> i32 {
    unsafe { send!(info, c"thermalState"; isize) as i32 }
}

fn power_mode(info: Id) -> *const c_char {
    if unsafe { send!(info, c"isLowPowerModeEnabled"; bool) } {
        c"on".as_ptr()
    } else {
        c"off".as_ptr()
    }
}

// NSNotificationCenter copies each block and holds it for the process lifetime.
// Only the launch timestamp is captured. Notifications run on the posting thread.
#[repr(C)]
struct Observer {
    isa: Id,
    flags: i32,
    reserved: i32,
    invoke: unsafe extern "C" fn(*const Observer, Id),
    descriptor: *const [usize; 2],
    start_ns: u64,
}

impl Observer {
    fn elapsed(&self) -> f64 {
        uptime_ns().wrapping_sub(self.start_ns) as f64 / 1e9
    }
}

unsafe extern "C" fn thermal_changed(block: *const Observer, _: Id) {
    unsafe {
        dm_log(
            c"[dm] front end: thermal state → %d (%.0f s after launch)".as_ptr(),
            thermal_state(process_info()),
            (*block).elapsed(),
        );
    }
}

unsafe extern "C" fn power_changed(block: *const Observer, _: Id) {
    unsafe {
        dm_log(
            c"[dm] front end: Low Power Mode → %s (%.0f s after launch)".as_ptr(),
            power_mode(process_info()),
            (*block).elapsed(),
        );
    }
}

unsafe fn observe(name: Id, start_ns: u64, invoke: unsafe extern "C" fn(*const Observer, Id)) {
    static DESCRIPTOR: [usize; 2] = [0, size_of::<Observer>()];
    let block = Observer {
        isa: (&raw const _NSConcreteStackBlock).cast_mut().cast(),
        flags: 0,
        reserved: 0,
        invoke,
        descriptor: &DESCRIPTOR,
        start_ns,
    };
    unsafe {
        let center = send!(class(c"NSNotificationCenter"), c"defaultCenter"; Id);
        send!(center, c"addObserverForName:object:queue:usingBlock:",
            Id => name, Id => null_mut(), Id => null_mut(), *const Observer => &block; Id);
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_front_power_observe() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let start_ns = uptime_ns();
        let info = process_info();
        dm_log(
            c"[dm] front end: thermal state %d, Low Power Mode %s".as_ptr(),
            thermal_state(info),
            power_mode(info),
        );
        observe(
            NSProcessInfoThermalStateDidChangeNotification,
            start_ns,
            thermal_changed,
        );
        observe(
            NSProcessInfoPowerStateDidChangeNotification,
            start_ns,
            power_changed,
        );
    });
}
