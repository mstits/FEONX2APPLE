//! Differential fixture for the integrated Rust SVC, sparse file and region modules.
#[path = "../game_profile.rs"]
mod game_profile;
#[path = "../guest_file.rs"]
mod guest_file;
#[path = "../profile.rs"]
mod profile;
#[path = "../regions.rs"]
mod regions;
#[allow(dead_code)]
#[path = "../service.rs"]
mod service;
#[path = "../svc.rs"]
mod svc;

mod memstat {
    // CPU/VM sampler diagnostics are covered by the separate memstat suite.
    pub(crate) fn guest_file_vm() -> [u64; 4] {
        [0; 4]
    }
}

unsafe extern "C" {
    fn svc_compare() -> i32;
}
fn main() {
    // Keep the Rust profile in sync with tests/memory_profile/game_profile.h.
    let mut g = std::mem::MaybeUninit::uninit();
    unsafe {
        game_profile::dm_game_default_fill(g.as_mut_ptr());
        let mut g = g.assume_init();
        g.program_id = 0;
        g.mem_reserve = 0x1440_0000;
        g.mem_alias = 0x0200_0000;
        g.mem_alias_align = 0x0020_0000;
        g.mem_stack = 0x0140_0000;
        g.mem_used = 0x0020_0000;
        g.app_pool = 0x0100_0000;
        g.mem_39bit = i32::from(std::env::var_os("TEST_LOW").is_some());
        game_profile::dm_game_set_override(&g);
        assert_eq!(svc_compare(), 0);
        game_profile::dm_game_teardown();
    }
}
