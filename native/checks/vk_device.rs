// SPDX-License-Identifier: MIT
//! The same Metal descriptor double drives both pipeline implementations.
//! Only the function constant container is substituted to capture its writes.

mod msl_mount;
mod romfs;
mod vk_format;
mod vk_image;
mod vk_memory;
mod vk_pipeline;
mod vk_shader;
mod vk_swap;
mod vk_table;
mod vk_view;

#[allow(dead_code, unused_imports)]
mod vk_device;

#[path = "vk_metal.rs"]
mod runtime;
mod vk_metal {
    pub(crate) use crate::runtime::*;
    pub(crate) unsafe fn new(name: &std::ffi::CStr) -> Id {
        unsafe {
            crate::runtime::new(if name == c"MTLFunctionConstantValues" {
                c"Constants"
            } else {
                name
            })
        }
    }
}

mod vk_host {
    use std::sync::atomic::AtomicU32;
    pub(crate) static FAN_PIPES: AtomicU32 = AtomicU32::new(0);
    // The CPU-only fixture never enters submission or shutdown.
    unsafe extern "C" {
        pub(crate) fn wake_done();
        pub(crate) fn teardown();
    }
}

#[unsafe(no_mangle)]
extern "C" fn check_fan_count() -> u32 {
    vk_host::FAN_PIPES.load(std::sync::atomic::Ordering::Relaxed)
}

#[unsafe(no_mangle)]
extern "C" fn check_pipeline_count() -> u64 {
    vk_device::N_PSO.load(std::sync::atomic::Ordering::Relaxed)
}
