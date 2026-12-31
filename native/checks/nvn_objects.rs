// Compile all NVN import targets together to check for duplicate exports
// and mismatched declarations across modules.
#[allow(dead_code)]
#[path = "../layout.rs"]
mod layout;
#[path = "../nvn_buffer.rs"]
mod nvn_buffer;
#[path = "../nvn_commands.rs"]
mod nvn_commands;
#[path = "../nvn_device.rs"]
mod nvn_device;
#[path = "../nvn_pools.rs"]
mod nvn_pools;
#[path = "../nvn_queue.rs"]
mod nvn_queue;
#[path = "../nvn_sampler.rs"]
mod nvn_sampler;
#[path = "../nvn_state.rs"]
mod nvn_state;
#[path = "../nvn_texture.rs"]
mod nvn_texture;
#[allow(dead_code)]
#[path = "../profile.rs"]
mod profile;
