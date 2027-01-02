// Compile all NVN import targets together to check for duplicate exports
// and mismatched declarations across modules.
#[allow(dead_code)]
#[path = "../frame_cap.rs"]
mod frame_cap;
#[allow(dead_code)]
#[path = "../layout.rs"]
mod layout;
#[path = "../metal_library.rs"]
mod metal_library;
#[path = "../nvn_acquire.rs"]
mod nvn_acquire;
#[path = "../nvn_bind.rs"]
mod nvn_bind;
#[path = "../nvn_buffer.rs"]
mod nvn_buffer;
#[path = "../nvn_commands.rs"]
mod nvn_commands;
#[path = "../nvn_device.rs"]
mod nvn_device;
#[path = "../nvn_draw.rs"]
mod nvn_draw;
#[path = "../nvn_map.rs"]
mod nvn_map;
#[path = "../nvn_movie.rs"]
mod nvn_movie;
#[path = "../nvn_pools.rs"]
mod nvn_pools;
#[path = "../nvn_present_config.rs"]
mod nvn_present_config;
#[path = "../nvn_present_display.rs"]
mod nvn_present_display;
#[path = "../nvn_present_stats.rs"]
mod nvn_present_stats;
#[path = "../nvn_program.rs"]
mod nvn_program;
#[path = "../nvn_queue.rs"]
mod nvn_queue;
#[path = "../nvn_record.rs"]
mod nvn_record;
#[path = "../nvn_sampler.rs"]
mod nvn_sampler;
#[path = "../nvn_scaler.rs"]
mod nvn_scaler;
#[path = "../nvn_scheduler.rs"]
mod nvn_scheduler;
#[path = "../nvn_sparse.rs"]
mod nvn_sparse;
#[path = "../nvn_state.rs"]
mod nvn_state;
#[path = "../nvn_submit.rs"]
mod nvn_submit;
#[path = "../nvn_sync.rs"]
mod nvn_sync;
#[path = "../nvn_texture.rs"]
mod nvn_texture;
#[path = "../nvn_upload.rs"]
mod nvn_upload;
#[path = "../pacing.rs"]
mod pacing;
#[allow(dead_code)]
#[path = "../profile.rs"]
mod profile;
#[path = "../texture.rs"]
mod texture;
