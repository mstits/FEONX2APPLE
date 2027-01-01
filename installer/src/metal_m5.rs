//! Ordered adapters for startup, descriptor tables and argument encoding.
//! The full encoder consumes the binding bridge installed by sample.
use super::splice;

#[path = "metal_m5_bind.rs"]
mod bind;
#[path = "metal_m5_buffers.rs"]
mod buffers;
#[path = "metal_m5_core.rs"]
mod core;
#[path = "metal_m5_image.rs"]
mod image;
#[path = "metal_m5_pool.rs"]
mod pool;
#[path = "metal_m5_sample.rs"]
mod sample;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    core::apply(src)?;
    pool::apply(src)?;
    image::apply(src)?;
    buffers::apply(src)?;
    sample::apply(src)?;
    bind::apply(src)
}
