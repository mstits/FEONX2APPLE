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
#[cfg(feo_host_msl)]
mod arm32;
mod audio;
#[cfg(feo_host_msl)]
mod audio_host;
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
#[cfg(feo_host_msl)]
mod controllers_mac;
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
#[cfg(any(feo_host_msl, test))]
mod frame_cap;
#[cfg(feo_host_msl)]
mod friends;
#[cfg(feo_host_msl)]
mod front;
#[cfg(feo_host_msl)]
mod front_catalog;
#[cfg(feo_host_msl)]
mod front_cheats;
#[cfg(feo_host_msl)]
mod front_cursor;
#[cfg(feo_host_msl)]
mod front_devices;
#[cfg(feo_host_msl)]
mod front_dialog;
#[cfg(feo_host_msl)]
mod front_display;
#[cfg(feo_host_msl)]
mod front_fullscreen;
#[cfg(feo_host_msl)]
mod front_hdr;
#[cfg(feo_host_msl)]
mod front_home;
#[cfg(feo_host_msl)]
mod front_hud;
#[cfg(feo_host_msl)]
mod front_input;
#[cfg(feo_host_msl)]
mod front_keymap;
#[cfg(feo_host_msl)]
mod front_lifecycle;
#[cfg(feo_host_msl)]
mod front_menu;
#[cfg(feo_host_msl)]
mod front_picker;
#[cfg(feo_host_msl)]
mod front_power;
#[cfg(feo_host_msl)]
mod front_prefs;
#[cfg(feo_host_msl)]
mod front_prompt;
#[cfg(feo_host_msl)]
mod front_screen;
#[cfg(feo_host_msl)]
mod front_settings;
#[cfg(feo_host_msl)]
mod front_shot;
#[cfg(feo_host_msl)]
mod front_view;
#[cfg(feo_host_msl)]
mod front_window;
#[cfg(feo_host_msl)]
mod fs;
mod game_profile;
mod gestures;
#[cfg(feo_host_msl)]
mod gl_buffer;
#[cfg(feo_host_msl)]
mod gl_capture;
#[cfg(feo_host_msl)]
mod gl_draw;
#[cfg(feo_host_msl)]
mod gl_egl;
#[cfg(feo_host_msl)]
mod gl_encoder;
#[cfg(feo_host_msl)]
mod gl_fixed;
#[cfg(feo_host_msl)]
mod gl_framebuffer;
#[cfg(feo_host_msl)]
mod gl_host;
#[cfg(feo_host_msl)]
mod gl_lookup;
#[cfg(feo_host_msl)]
mod gl_program;
#[cfg(feo_host_msl)]
mod gl_query;
#[cfg(feo_host_msl)]
mod gl_raster;
#[cfg(feo_host_msl)]
mod gl_sampler;
#[cfg(feo_host_msl)]
mod gl_shader;
#[cfg(feo_host_msl)]
mod gl_state;
#[cfg(feo_host_msl)]
mod gl_texture;
#[cfg(feo_host_msl)]
mod gl_transfer;
#[cfg(feo_host_msl)]
mod gl_uniform;
#[cfg(feo_host_msl)]
mod gl_upload;
#[cfg(feo_host_msl)]
mod glslc;
mod gmem;
#[cfg(feo_host_msl)]
mod gpu_archive;
mod gpu_keep;
#[cfg(feo_host_msl)]
mod guest_file;
#[cfg(feo_host_msl)]
mod guest_thread;
mod haptics;
#[cfg(feo_host_msl)]
mod haptics_apple;
#[cfg(feo_host_msl)]
mod hid;
mod hid_service;
#[cfg(feo_host_msl)]
mod host_entry;
mod input;
mod input_stream;
mod irs_service;
#[cfg(feo_host_msl)]
mod jit;
#[cfg(feo_host_msl)]
mod kbd_mac;
#[cfg(feo_host_msl)]
mod keyboard;
#[cfg(feo_host_msl)]
mod lan_discovery;
mod layout;
#[cfg(feo_host_msl)]
mod ldn;
#[cfg(feo_host_msl)]
mod libc_table;
#[cfg(feo_host_msl)]
mod lifecycle;
#[cfg(feo_host_msl)]
mod loader;
#[cfg(feo_host_msl)]
mod mac_l10n;
mod mapping;
#[cfg(feo_host_msl)]
mod memstat;
#[cfg(feo_host_msl)]
mod metal_archive;
#[cfg(feo_host_msl)]
mod metal_attachments;
#[cfg(feo_host_msl)]
mod metal_bindings;
#[cfg(feo_host_msl)]
mod metal_commands;
#[cfg(feo_host_msl)]
mod metal_dirty;
#[cfg(feo_host_msl)]
mod metal_hazards;
mod metal_helpers;
#[cfg(feo_host_msl)]
mod metal_indices;
#[cfg(feo_host_msl)]
mod metal_late_alias;
#[cfg(feo_host_msl)]
mod metal_late_buffers;
#[cfg(feo_host_msl)]
mod metal_late_defer;
#[cfg(feo_host_msl)]
mod metal_late_export;
#[cfg(feo_host_msl)]
mod metal_late_hdr;
#[cfg(feo_host_msl)]
mod metal_late_image;
#[cfg(feo_host_msl)]
mod metal_late_indices;
#[cfg(feo_host_msl)]
mod metal_late_link;
#[cfg(feo_host_msl)]
mod metal_late_pool;
#[cfg(feo_host_msl)]
mod metal_late_warm;
#[cfg(feo_host_msl)]
mod metal_learning;
#[cfg(feo_host_msl)]
mod metal_library;
#[cfg(feo_host_msl)]
mod metal_m1_commit;
#[cfg(feo_host_msl)]
mod metal_m1_encode;
#[cfg(feo_host_msl)]
mod metal_m1_frame;
#[cfg(feo_host_msl)]
mod metal_m1_pool;
#[cfg(feo_host_msl)]
mod metal_m1_res;
#[cfg(feo_host_msl)]
mod metal_m1_snap;
#[cfg(feo_host_msl)]
mod metal_m1_submit;
#[cfg(feo_host_msl)]
mod metal_m1_upload;
#[cfg(feo_host_msl)]
mod metal_m2_movie;
#[cfg(feo_host_msl)]
mod metal_m2_pkg;
#[cfg(feo_host_msl)]
mod metal_m2_render;
#[cfg(feo_host_msl)]
mod metal_m2_resolve;
#[cfg(feo_host_msl)]
mod metal_m2_sparse;
#[cfg(feo_host_msl)]
mod metal_m2_timing;
#[cfg(feo_host_msl)]
mod metal_m3_align;
#[cfg(feo_host_msl)]
mod metal_m3_arena;
#[cfg(feo_host_msl)]
mod metal_m3_convert;
#[cfg(feo_host_msl)]
mod metal_m3_descriptor;
#[cfg(feo_host_msl)]
mod metal_m3_draw;
#[cfg(feo_host_msl)]
mod metal_m3_fetch;
#[cfg(feo_host_msl)]
mod metal_m3_functions;
#[cfg(feo_host_msl)]
mod metal_m3_handles;
#[cfg(feo_host_msl)]
mod metal_m3_libraries;
#[cfg(feo_host_msl)]
mod metal_m3_queue;
#[cfg(feo_host_msl)]
mod metal_m3_textures;
#[cfg(feo_host_msl)]
mod metal_m3_views;
#[cfg(feo_host_msl)]
mod metal_m4_captures;
#[cfg(feo_host_msl)]
mod metal_m4_compiler;
#[cfg(feo_host_msl)]
mod metal_m4_index;
#[cfg(feo_host_msl)]
mod metal_m4_pso;
#[cfg(feo_host_msl)]
mod metal_m4_warmup;
#[cfg(feo_host_msl)]
mod metal_m5;
#[cfg(feo_host_msl)]
mod metal_m5_bind;
#[cfg(feo_host_msl)]
mod metal_m5_buffers;
#[cfg(feo_host_msl)]
mod metal_m5_image;
#[cfg(feo_host_msl)]
mod metal_m5_pool;
#[cfg(feo_host_msl)]
mod metal_m6_depth;
#[cfg(feo_host_msl)]
mod metal_m6_feedback;
#[cfg(feo_host_msl)]
mod metal_m6_index;
#[cfg(feo_host_msl)]
mod metal_m6_replay;
#[cfg(feo_host_msl)]
mod metal_m6_targets;
#[cfg(feo_host_msl)]
mod metal_m7_alias;
#[cfg(feo_host_msl)]
mod metal_m7_clear;
#[cfg(feo_host_msl)]
mod metal_m7_dispatch;
#[cfg(feo_host_msl)]
mod metal_m7_draw;
#[cfg(feo_host_msl)]
mod metal_m7_exec;
#[cfg(feo_host_msl)]
mod metal_m8_capture;
#[cfg(feo_host_msl)]
mod metal_m8_fx;
#[cfg(feo_host_msl)]
mod metal_m8_link;
#[cfg(feo_host_msl)]
mod metal_m8_present;
#[cfg(feo_host_msl)]
mod metal_m8_snap;
#[cfg(feo_host_msl)]
mod metal_manifest;
#[cfg(feo_host_msl)]
mod metal_mdx;
#[cfg(feo_host_msl)]
mod metal_more_compute;
#[cfg(feo_host_msl)]
mod metal_more_pipeline;
#[cfg(feo_host_msl)]
mod metal_more_present;
#[cfg(feo_host_msl)]
mod metal_more_replay;
#[cfg(feo_host_msl)]
mod metal_more_shader;
#[cfg(feo_host_msl)]
mod metal_more_submit;
#[cfg(feo_host_msl)]
mod metal_more_texture;
#[cfg(feo_host_msl)]
mod metal_next_compute;
#[cfg(feo_host_msl)]
mod metal_next_pipeline;
#[cfg(feo_host_msl)]
mod metal_next_present;
#[cfg(feo_host_msl)]
mod metal_next_read;
#[cfg(feo_host_msl)]
mod metal_next_replay;
#[cfg(feo_host_msl)]
mod metal_next_shader;
#[cfg(feo_host_msl)]
mod metal_next_submit;
#[cfg(feo_host_msl)]
mod metal_next_texture;
#[cfg(feo_host_msl)]
mod metal_ops;
#[cfg(feo_host_msl)]
mod metal_pack;
#[cfg(feo_host_msl)]
mod metal_pending;
#[cfg(feo_host_msl)]
mod metal_pipeline;
#[cfg(feo_host_msl)]
mod metal_pool;
#[cfg(feo_host_msl)]
mod metal_registry;
#[cfg(feo_host_msl)]
mod metal_reports;
#[cfg(feo_host_msl)]
mod metal_residency;
#[cfg(feo_host_msl)]
mod metal_shader_map;
#[cfg(feo_host_msl)]
mod metal_spans;
#[cfg(feo_host_msl)]
mod metal_sparse;
#[cfg(feo_host_msl)]
mod metal_state;
#[cfg(feo_host_msl)]
mod metal_surfaces;
#[cfg(feo_host_msl)]
mod metal_tiles;
#[cfg(feo_host_msl)]
mod metal_timing;
#[cfg(feo_host_msl)]
mod metal_vertex;
#[cfg(feo_host_msl)]
mod metal_write;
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
mod net_backend;
#[cfg(feo_host_msl)]
mod nv_bridge;
#[cfg(feo_host_msl)]
mod nvn_acquire;
#[cfg(feo_host_msl)]
mod nvn_bind;
#[cfg(feo_host_msl)]
mod nvn_buffer;
mod nvn_capture;
#[cfg(feo_host_msl)]
mod nvn_commands;
#[cfg(feo_host_msl)]
mod nvn_device;
#[cfg(feo_host_msl)]
mod nvn_dirty;
#[cfg(feo_host_msl)]
mod nvn_draw;
#[cfg(feo_host_msl)]
mod nvn_map;
#[cfg(feo_host_msl)]
mod nvn_movie;
#[cfg(feo_host_msl)]
mod nvn_owner;
#[cfg(feo_host_msl)]
mod nvn_pools;
#[cfg(feo_host_msl)]
mod nvn_present_config;
#[cfg(feo_host_msl)]
mod nvn_present_display;
#[cfg(feo_host_msl)]
mod nvn_present_stats;
#[cfg(feo_host_msl)]
mod nvn_program;
#[cfg(feo_host_msl)]
mod nvn_queue;
#[cfg(feo_host_msl)]
mod nvn_record;
#[cfg(feo_host_msl)]
mod nvn_sampler;
#[cfg(feo_host_msl)]
mod nvn_scaler;
#[cfg(feo_host_msl)]
mod nvn_scheduler;
#[cfg(feo_host_msl)]
mod nvn_sparse;
#[cfg(feo_host_msl)]
mod nvn_state;
#[cfg(feo_host_msl)]
mod nvn_submit;
#[cfg(feo_host_msl)]
mod nvn_sync;
#[cfg(feo_host_msl)]
mod nvn_texture;
#[cfg(feo_host_msl)]
mod nvn_upload;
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
mod pad_gip;
#[cfg(feo_host_msl)]
mod pad_hid;
#[cfg(feo_host_msl)]
mod pad_jc1;
#[cfg(feo_host_msl)]
mod pad_jc1_proto;
#[cfg(feo_host_msl)]
mod pad_panel;
#[cfg(feo_host_msl)]
mod pad_pro;
#[cfg(feo_host_msl)]
mod pad_pro_proto;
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
#[cfg(feo_host_msl)]
mod regions;
mod renderer;
#[cfg(feo_host_msl)]
mod resolve;
#[cfg(feo_host_msl)]
mod ro;
mod romfs;
#[cfg(feo_host_msl)]
mod save_location;
#[cfg(feo_host_msl)]
mod save_sync;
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
mod svc;
#[cfg(feo_host_msl)]
mod switch2_proto;
#[cfg(feo_host_msl)]
mod sysprof;
mod texture;
#[cfg(feo_host_msl)]
mod thread;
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
mod vk_bind;
#[cfg(feo_host_msl)]
mod vk_caps;
#[cfg(feo_host_msl)]
mod vk_cmd;
#[cfg(feo_host_msl)]
mod vk_desc;
#[cfg(feo_host_msl)]
mod vk_device;
#[cfg(feo_host_msl)]
mod vk_draw;
#[cfg(feo_host_msl)]
mod vk_encode;
#[cfg(feo_host_msl)]
mod vk_fan;
#[cfg(feo_host_msl)]
mod vk_format;
#[cfg(feo_host_msl)]
mod vk_host;
#[cfg(feo_host_msl)]
mod vk_image;
#[cfg(feo_host_msl)]
mod vk_lookup;
#[cfg(feo_host_msl)]
mod vk_memory;
#[cfg(feo_host_msl)]
mod vk_metal;
#[cfg(feo_host_msl)]
mod vk_msl;
#[cfg(feo_host_msl)]
mod vk_pass;
#[cfg(feo_host_msl)]
mod vk_pipeline;
#[cfg(feo_host_msl)]
mod vk_prepare;
#[cfg(feo_host_msl)]
mod vk_record;
#[cfg(feo_host_msl)]
mod vk_replay;
#[cfg(feo_host_msl)]
mod vk_services;
#[cfg(feo_host_msl)]
mod vk_shader;
#[cfg(feo_host_msl)]
mod vk_submit;
#[cfg(feo_host_msl)]
mod vk_swap;
#[cfg(feo_host_msl)]
mod vk_sync;
#[cfg(feo_host_msl)]
mod vk_table;
#[cfg(feo_host_msl)]
mod vk_transfer;
#[cfg(feo_host_msl)]
mod vk_view;
#[cfg(feo_host_msl)]
mod web_apple;
#[cfg(feo_host_msl)]
mod web_applet;
