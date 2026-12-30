//! Link all four service registrations into the upstream session tests.
#[path = "../bt_service.rs"]
mod bt_service;
#[path = "../hid_service.rs"]
mod hid_service;
#[path = "../service.rs"]
mod service;

mod irs_service {
    include!("../irs_service.rs");

    // t_sf.c inspects the camera state between completed requests. Keep
    // these accessors private to the fixture, out of the installed host.
    #[unsafe(no_mangle)]
    extern "C" fn test_irs_level() -> u32 {
        state()[0].level
    }

    #[unsafe(no_mangle)]
    extern "C" fn test_irs_size(camera: usize) -> usize {
        let _guard = state();
        // The fixture's mapper runs synchronously on this thread.
        unsafe { (*MAPPINGS.0[camera].get()).size }
    }
}
