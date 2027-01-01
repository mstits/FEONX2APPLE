// SPDX-License-Identifier: MIT
// Appended to vk_device only for the CPU fixture. Inspect the actual cache
// and handle registry without adding extra production ABI symbols.
#[unsafe(no_mangle)]
extern "C" fn check_live_count() -> u32 {
    lifetime::LIVE.lock().unwrap().len() as u32
}

#[unsafe(no_mangle)]
unsafe extern "C" fn check_dss(key: Id) -> i32 {
    unsafe {
        let state = dss_get(key);
        let entries = &raw const pipeline::CACHE;
        let query = *key.cast::<[u8; 16]>();
        for (i, entry) in (*entries).iter().enumerate() {
            if entry.used != 0 && entry.key == query {
                assert_eq!(state, entry.state);
                return i as i32;
            }
        }
        assert_eq!(state, dss_off());
        -1
    }
}
