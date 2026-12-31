// Appended to the standalone crash module by crash.sh to exercise its
// private pure watchdog decisions with the same inputs as crash.c.
#[unsafe(no_mangle)]
unsafe extern "C" fn test_sample(path: Text) -> i32 {
    if unsafe { sample(path) } { 0 } else { -1 }
}

#[unsafe(no_mangle)]
extern "C" fn test_parse(value: Text) -> u64 {
    stall_threshold(value)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn test_stall(
    reset: i32,
    frame: u64,
    last: u64,
    t: u64,
    threshold: u64,
    active: i32,
    elapsed: *mut u64,
) -> i32 {
    static STATE: OnceLock<Mutex<Freeze>> = OnceLock::new();
    let mut freeze = STATE.get_or_init(Default::default).lock().unwrap();
    if reset != 0 {
        *freeze = Freeze::default();
    }
    if let Some(ns) = freeze.check(frame, last, t, threshold, active != 0) {
        unsafe { *elapsed = ns };
        1
    } else {
        0
    }
}
