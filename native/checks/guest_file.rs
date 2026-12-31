// Standalone adapter appended to the guest_file module by guest_file.sh.
// The C and Rust executables use identical simulated SVC ranges and time.
#[unsafe(no_mangle)]
unsafe extern "C" fn gf_init(base: usize, len: usize) {
    unsafe {
        guest_file_init(base, len);
    }
}

#[unsafe(no_mangle)]
extern "C" fn gf_teardown() {
    guest_file_teardown();
}

#[unsafe(no_mangle)]
extern "C" fn gf_run() {
    guest_file_thread();
}

#[unsafe(no_mangle)]
extern "C" fn gf_punch(lo: usize, hi: usize) {
    guest_file_punch(lo, hi);
}

#[unsafe(no_mangle)]
extern "C" fn gf_punched() -> u64 {
    PUNCHED.load(Ordering::Relaxed)
}

#[unsafe(no_mangle)]
extern "C" fn gf_flags() -> i32 {
    i32::from(backed()) + 2 * i32::from(punching())
}

#[unsafe(no_mangle)]
extern "C" fn gf_dirty() -> f64 {
    STATE
        .read()
        .unwrap()
        .dirty(unsafe { getpagesize() } as usize)
}

#[unsafe(no_mangle)]
extern "C" fn gf_opened() -> usize {
    STATE
        .read()
        .unwrap()
        .ranges(unsafe { getpagesize() } as usize)
        .map(|(_, len)| len)
        .sum()
}

#[unsafe(no_mangle)]
extern "C" fn gf_chunk(total: usize, pref: usize) -> usize {
    Config {
        dir: CString::default(),
        min_free: 0,
        chunk: pref,
    }
    .chunk_for(total)
}
