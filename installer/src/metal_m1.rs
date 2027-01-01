// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Queue and resource changes applied after the first Metal adapters.
use super::splice;

#[path = "metal_m1_commit.rs"]
mod commit;
#[path = "metal_m1_encode.rs"]
mod encode;
#[path = "metal_m1_frame.rs"]
mod frame;
#[path = "metal_m1_pool.rs"]
mod pool;
#[path = "metal_m1_res.rs"]
mod res;
#[path = "metal_m1_snap.rs"]
mod snap;
#[path = "metal_m1_submit.rs"]
mod submit;
#[path = "metal_m1_upload.rs"]
mod upload;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    res::apply(src)?;
    pool::apply(src)?;
    encode::apply(src)?;
    snap::apply(src)?;
    upload::apply(src)?;
    submit::apply(src)?;
    frame::apply(src)?;
    commit::apply(src)
}
