// A focused harness linked to Foundation and front.m. Other front modules
// cover the display, modal callbacks and AppKit event handling separately.
mod front_home {
    unsafe extern "C" {
        pub(crate) fn bg_active() -> bool;
        pub(crate) fn dc_paused() -> bool;
    }
}
mod front_view {
    use std::sync::atomic::AtomicI32;
    #[unsafe(no_mangle)]
    pub(crate) static G_QUIT_WAITING: AtomicI32 = AtomicI32::new(0);
}
#[unsafe(no_mangle)]
extern "C" fn test_modal(value: i32) {
    front::set_modal(value);
    assert_eq!(front::modal(), value);
}
