//! Native pieces of the macOS game host. The engine builder links these into
//! dmhost, independently of the small AppKit application.
#[cfg(not(all(target_arch = "aarch64", target_os = "macos")))]
compile_error!("Apple silicon macOS only");
mod archive;
mod audio;
mod capture;
mod controls;
mod formats;
mod input;
mod layout;
mod mapping;
mod mixer;
mod pacing;
mod present;
mod primitive;
mod profile;
mod renderer;
mod romfs;
mod texture;
mod video;
