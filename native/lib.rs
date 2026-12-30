//! Native pieces of the macOS game host. The engine builder links these into
//! dmhost, independently of the small AppKit application.
#[cfg(not(all(target_arch = "aarch64", target_os = "macos")))]
compile_error!("Apple silicon macOS only");
mod account_users;
mod archive;
mod audio;
mod capture;
mod controls;
mod dualsense;
mod formats;
mod game_profile;
#[cfg(feo_host_msl)]
mod gpu_archive;
#[cfg(feo_host_msl)]
mod guest_thread;
mod haptics;
mod input;
mod input_stream;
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
mod present;
mod primitive;
mod profile;
mod renderer;
mod romfs;
#[cfg(feo_host_msl)]
mod save_location;
mod session_events;
#[cfg(feo_host_msl)]
mod sysprof;
mod texture;
mod video;
