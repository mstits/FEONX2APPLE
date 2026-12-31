//! Native pieces of the macOS game host. The engine builder links these into
//! dmhost, independently of the small AppKit application.
#[cfg(not(all(target_arch = "aarch64", target_os = "macos")))]
compile_error!("Apple silicon macOS only");
#[cfg(feo_host_msl)]
mod account;
mod account_users;
#[cfg(feo_host_msl)]
mod album;
mod archive;
mod audio;
#[cfg(feo_host_msl)]
mod audren;
#[cfg(feo_host_msl)]
mod audren_sv;
#[cfg(feo_host_msl)]
mod bigstack;
mod border;
mod bt_service;
mod capture;
#[cfg(feo_host_msl)]
mod codec;
#[cfg(feo_host_msl)]
mod codec_video;
#[cfg(feo_host_msl)]
mod control_path;
mod controls;
#[cfg(feo_host_msl)]
mod count;
#[cfg(feo_host_msl)]
mod crash;
mod dirty;
#[cfg(feo_host_msl)]
mod dispatch;
mod dualsense;
#[cfg(feo_host_msl)]
mod error_dialog;
#[cfg(feo_host_msl)]
mod exl;
#[cfg(feo_host_msl)]
mod fdstat;
#[cfg(feo_host_msl)]
mod force;
mod formats;
#[cfg(feo_host_msl)]
mod fpslock;
#[cfg(feo_host_msl)]
mod friends;
mod game_profile;
mod gestures;
#[cfg(feo_host_msl)]
mod glslc;
mod gmem;
#[cfg(feo_host_msl)]
mod gpu_archive;
mod gpu_keep;
#[cfg(feo_host_msl)]
mod guest_thread;
mod haptics;
#[cfg(feo_host_msl)]
mod haptics_apple;
mod hid_service;
#[cfg(feo_host_msl)]
mod host_entry;
mod input;
mod input_stream;
mod irs_service;
#[cfg(feo_host_msl)]
mod jit;
#[cfg(feo_host_msl)]
mod keyboard;
mod layout;
#[cfg(feo_host_msl)]
mod libc_table;
#[cfg(feo_host_msl)]
mod lifecycle;
mod mapping;
#[cfg(feo_host_msl)]
mod memstat;
mod metal_helpers;
#[cfg(feo_host_msl)]
mod metal_library;
#[cfg(feo_host_msl)]
mod mic;
#[cfg(feo_host_msl)]
mod mic_usb;
#[cfg(feo_host_msl)]
mod misc;
mod mixer;
#[cfg(feo_host_msl)]
mod mod_overlays;
#[cfg(feo_host_msl)]
mod movie;
#[cfg(feo_host_msl)]
mod movie_audio;
#[cfg(feo_host_msl)]
mod movie_av1;
#[cfg(feo_host_msl)]
mod movie_avc;
#[cfg(feo_host_msl)]
mod movie_parts;
mod msl_mount;
#[cfg(feo_host_msl)]
mod net;
#[cfg(feo_host_msl)]
mod nv_bridge;
mod nvn_capture;
#[cfg(feo_host_msl)]
mod nvn_dirty;
#[cfg(feo_host_msl)]
mod oe;
#[cfg(feo_host_msl)]
mod offline;
#[cfg(feo_host_msl)]
mod oodle;
#[cfg(feo_host_msl)]
mod os_host;
mod pacing;
#[cfg(feo_host_msl)]
mod pad_switch2_apple;
mod pipeline;
mod present;
mod primitive;
#[cfg(feo_host_msl)]
mod probe;
mod profile;
#[cfg(feo_host_msl)]
mod profile_db;
mod reflection;
mod renderer;
#[cfg(feo_host_msl)]
mod resolve;
#[cfg(feo_host_msl)]
mod ro;
mod romfs;
#[cfg(feo_host_msl)]
mod save_location;
#[cfg(feo_host_msl)]
mod sdk16;
#[cfg(feo_host_msl)]
mod sdk_init;
#[cfg(feo_host_msl)]
mod sdk_worker;
mod service;
mod session_events;
#[cfg(feo_host_msl)]
mod sf_host;
#[cfg(feo_host_msl)]
mod shader_chain;
#[cfg(feo_host_msl)]
mod ssl;
#[cfg(feo_host_msl)]
mod ssl_apple;
#[cfg(feo_host_msl)]
mod stack_alloc;
#[cfg(feo_host_msl)]
mod switch2_proto;
#[cfg(feo_host_msl)]
mod sysprof;
mod texture;
#[cfg(feo_host_msl)]
mod time_service;
mod touch;
#[cfg(feo_host_msl)]
mod ue_cvar;
#[cfg(feo_host_msl)]
mod uemalloc;
#[cfg(feo_host_msl)]
mod vi_host;
mod video;
#[cfg(feo_host_msl)]
mod vk_prepare;
#[cfg(feo_host_msl)]
mod web_apple;
#[cfg(feo_host_msl)]
mod web_applet;
