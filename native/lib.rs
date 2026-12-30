//! Native pieces of the macOS game host. The engine builder links these into
//! dmhost, independently of the small AppKit application.
#[cfg(not(all(target_arch = "aarch64", target_os = "macos")))]
compile_error!("Apple silicon macOS only");
mod archive;
mod audio;
mod capture;
mod controls;
mod dualsense;
mod formats;
mod input;
mod layout;
mod mapping;
#[cfg(feo_host_msl)]
mod metal_library;
mod mixer;
mod pacing;
mod present;
mod primitive;
mod profile;
mod renderer;
mod romfs;
mod session_events;
mod texture;
mod video;
