// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! SDK startup normally opens service sessions. The Mac host supplies each
//! service directly, so these calls only report which initializer ran.
use crate::force::{Entry, service};
use core::ffi::{CStr, c_char};

unsafe extern "C" {
    fn dm_log(format: *const c_char, ...);
}

fn startup(name: &CStr) {
    // SAFETY: Both strings live through the synchronous variadic call.
    unsafe { dm_log(c"[dm] init takeover: %s (no-op)".as_ptr(), name.as_ptr()) }
}

extern "C" fn diagnostic_log() {
    startup(c"nndiagStartup");
}
extern "C" fn environment() {
    startup(c"oe::Initialize");
}
extern "C" fn addons() {
    startup(c"aoc::Initialize");
}
extern "C" fn error_context() {
    startup(c"err::InitializeContextWriterApi");
}
extern "C" fn filesystem() {
    startup(c"fs::InitializeForApplication");
}
extern "C" fn parental_controls() {
    startup(c"pctl::Initialize");
}
extern "C" fn abort_observer() {
    startup(c"diag::InitializeApplicationAbortObserver");
}

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
static feo_init_services: [Entry; 7] = [
    service!(
        c"nndiagStartup",
        c"connect to the lm log service; the host prints diagnostic logs itself",
        diagnostic_log()
    ),
    service!(
        c"_ZN2nn2oe10InitializeEv",
        c"connect to the am/oe environment services; environment queries are wired one by one to host defaults",
        environment()
    ),
    service!(
        c"_ZN2nn3aoc10InitializeEv",
        c"add-on content (DLC) service: no session opened (no service process); the owned list comes from the aoc interface in hle_misc.c (Reign of the Warlock, non-empty)",
        addons()
    ),
    service!(
        c"_ZN2nn3err26InitializeContextWriterApiEv",
        c"connect to the err error context service; the host does not report",
        error_context()
    ),
    service!(
        c"_ZN2nn2fs24InitializeForApplicationEv",
        c"connect to the fsp-srv file service; the file interface goes to the host file system + RomFS",
        filesystem()
    ),
    service!(
        c"_ZN2nn4pctl10InitializeEv",
        c"connect to the pctl parental controls service; single-player has no parental controls",
        parental_controls()
    ),
    service!(
        c"_ZN2nn4diag34InitializeApplicationAbortObserverEv",
        c"register with the system's abort observer; host crashes are printed by the signal handler",
        abort_observer()
    ),
];
