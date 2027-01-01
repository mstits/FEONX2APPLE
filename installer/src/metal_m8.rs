//! Final display adapters, applied after the replay, HDR and pacing adapters.
use super::splice;
use anyhow::Result;
#[path = "metal_m8_capture.rs"]
mod capture;
#[path = "metal_m8_fx.rs"]
mod fx;
#[path = "metal_m8_link.rs"]
mod link;
#[path = "metal_m8_present.rs"]
mod present;
#[path = "metal_m8_snap.rs"]
mod snap;

pub(super) fn apply(src: &mut String) -> Result<()> {
    capture::apply(src)?;
    fx::apply(src)?;
    present::apply(src)?;
    link::apply(src)?;
    snap::apply(src)
}
