//! Exercise the profile fallback, environment override and both pool copies
//! against an isolated synthetic module. No game or renderer is loaded.
#[allow(dead_code)]
#[path = "../profile.rs"]
mod profile;
#[path = "../ue_cvar.rs"]
mod ue_cvar;

use std::{
    env,
    ffi::{CStr, c_char},
    io,
    process::Command,
};

unsafe extern "C" {
    fn upstream_checks();
    fn configure(i: u32, profile_pool: i32);
    fn reference_cvar(name: *const c_char) -> u64;
    fn dm_ue_cvar(name: *const c_char) -> u64;
    fn step(reference: i32, phase: u32, pair: *mut i32) -> *const c_char;
}

fn run(reference: bool, phase: u32, mut pair: [i32; 2]) -> ([i32; 2], Vec<u8>) {
    // SAFETY: step copies two cells in and out synchronously. The log lives
    // in a NUL-terminated static buffer, copied before its next use.
    let log = unsafe {
        CStr::from_ptr(step(reference.into(), phase, pair.as_mut_ptr()))
            .to_bytes()
            .to_vec()
    };
    (pair, log)
}

fn trial(i: u32) {
    let pool = match i % 13 {
        0 => 0,
        1 => -1,
        _ => 256 + i as i32 * 31,
    };
    // SAFETY: configure fills the pinned module structures and installs a
    // synthetic profile. Both implementations see the same stable pointers.
    unsafe {
        configure(i, pool);
        for name in [
            c"r.Streaming.PoolSize",
            c"r.streaming.poolsize",
            c"t.MaxFPS",
            c"other",
            c"unregistered",
            c"",
        ] {
            assert_eq!(
                dm_ue_cvar(name.as_ptr()),
                reference_cvar(name.as_ptr()),
                "trial {i}, variable {name:?}"
            );
        }
    }
    // Before the two thread copies exist, the base may be absent, the
    // pointer null or the value storage inaccessible. Continue initialization,
    // then let the profile repeatedly lower each copy independently.
    let mut prev = [32, 64];
    for phase in 0..32 {
        let pair = match phase {
            0..=4 => [32, 64],
            5 => prev,
            6 => [i32::MIN, i32::MAX],
            7 => [-1, 0],
            8 => [pool, pool - 1],
            9 => [999, 1000],
            10 => [128, -1],
            11 => [0, 128],
            _ => [1 + (i % 100) as i32, phase as i32],
        };
        let expected = run(true, phase, pair);
        let actual = run(false, phase, pair);
        assert_eq!(actual.0, expected.0, "trial {i}, phase {phase}, cells");
        assert_eq!(
            String::from_utf8_lossy(&actual.1),
            String::from_utf8_lossy(&expected.1),
            "trial {i}, phase {phase}, log and write trace"
        );
        prev = actual.0;
    }
}

fn main() -> io::Result<()> {
    if let Some(id) = env::args().nth(1) {
        trial(id.parse().unwrap());
        return Ok(());
    }
    // SAFETY: this standalone program has no worker threads. The upstream
    // fixture forks a fresh child for each of its three groups of assertions.
    unsafe { upstream_checks() };
    let exe = env::current_exe()?;
    for i in 0..256 {
        let mut command = Command::new(&exe);
        command.arg(i.to_string());
        if let Some(value) = match i % 12 {
            0 => Some("0"),
            1 => Some("-1"),
            2 => Some(""),
            3 => Some("bogus"),
            4 => Some(" \t+1000mb"),
            5 => Some("2147483647"),
            6 => Some("1"),
            _ => None,
        } {
            command.env("DM_UE_TEXTURE_POOL", value);
        }
        let output = command.output()?;
        assert!(
            output.status.success(),
            "trial {i} failed ({})\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    println!("Unreal pool values and write traces matched across 256 launches and 8,192 presents");
    Ok(())
}
