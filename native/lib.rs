//! Native pieces of the macOS game host. The engine builder links these into
//! dmhost, independently of the small AppKit application.
#[cfg(not(all(target_arch = "aarch64", target_os = "macos")))]
compile_error!("Apple silicon macOS only");
mod account_users;
mod archive;
mod audio;
mod border;
mod bt_service;
mod capture;
mod controls;
mod dualsense;
#[cfg(feo_host_msl)]
mod error_dialog;
#[cfg(feo_host_msl)]
mod force;
mod formats;
mod game_profile;
mod gestures;
mod gmem;
#[cfg(feo_host_msl)]
mod gpu_archive;
mod gpu_keep;
#[cfg(feo_host_msl)]
mod guest_thread;
mod haptics;
mod hid_service;
mod input;
mod input_stream;
mod irs_service;
mod layout;
mod mapping;
#[cfg(feo_host_msl)]
mod memstat;
#[cfg(feo_host_msl)]
mod metal_library;
#[cfg(feo_host_msl)]
mod mic;
#[cfg(feo_host_msl)]
mod mic_usb;
mod mixer;
mod msl_mount;
#[cfg(feo_host_msl)]
mod nv_bridge;
mod nvn_capture;
mod pacing;
mod pipeline;
mod present;
mod primitive;
mod profile;
mod renderer;
mod romfs;
#[cfg(feo_host_msl)]
mod save_location;
#[cfg(feo_host_msl)]
mod sdk_init;
#[cfg(feo_host_msl)]
mod sdk_worker;
mod service;
mod session_events;
#[cfg(feo_host_msl)]
mod stack_alloc;
#[cfg(feo_host_msl)]
mod sysprof;
mod texture;
mod touch;
mod video;
