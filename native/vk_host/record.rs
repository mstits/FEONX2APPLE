// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Shared recorder callbacks. A push snapshot owns independent references
//! even if a later descriptor update replaces the original resources.
use super::*;
use crate::{vk_desc::Descriptor, vk_record::CommandBuffer};

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_record_alloc(bytes: usize) -> Id {
    unsafe { allocate(bytes) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_record_oom(bytes: usize) -> ! {
    unsafe {
        dm_log(
            c"[dm] FATAL [vk] out of command buffer memory %zu".as_ptr(),
            bytes,
        );
    }
    std::process::abort()
}
#[unsafe(no_mangle)]
extern "C" fn feo_vk_record_fan() {
    FAN_PIPES.fetch_add(1, SeqCst);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_record_snapshot(out: *mut Descriptor, prev: *const Descriptor, n: u32) {
    unsafe {
        for i in 0..n as usize {
            let (dst, src) = (out.add(i), prev.add(i));
            strong(&raw mut (*dst).buffer, (*src).buffer);
            (*dst).offset = (*src).offset;
            strong(&raw mut (*dst).texture, (*src).texture);
            strong(&raw mut (*dst).sampler, (*src).sampler);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_record_diagnostic(kind: u32, a: u32, b: u32) {
    unsafe {
        match kind {
            0 => log!("[RED] render pass: %u attachments, %u subpasses", a, b),
            1 => red!("render pass has %u subpasses: only the first is used", a),
            2 => red!("input attachments not implemented"),
            3 => log!("[RED] framebuffer with %u attachments", a),
            4 => red!(
                "vkCmdBeginRendering multiview (viewMask %#x) not implemented",
                a
            ),
            5 => red!("vkCmdBeginRendering with %u color attachments (limit 8)", a),
            6 => red!("pipeline bind point %d not implemented", a as i32),
            7 => red!("push descriptor: set %u has no push descriptor layout", a),
            _ => {}
        }
    }
}
#[unsafe(no_mangle)]
extern "C" fn feo_vk_cmd_done() -> u64 {
    DONE.load(SeqCst)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_cmd_forget_sets(cb: *mut CommandBuffer) {
    unsafe {
        (*cb).sets = Default::default();
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_cmd_diagnostic(kind: u32, a: u32, b: u32, c: u32) {
    unsafe {
        match kind {
            0 => red!(
                "dispatch with a base workgroup (%u, %u, %u) not implemented",
                a,
                b,
                c
            ),
            1 => red!("device mask %#x: there is one device", a),
            2 => red!("vkCmdUpdateBuffer destination usage, alignment or range"),
            3 => red!("vkCmdBlitImage usage, layout, sample count or filter"),
            4 => red!("vkCmdResolveImage usage, layout, format or sample count"),
            5 => red!(
                "render passes with several subpasses not implemented: the next subpass draws into the first one's attachments"
            ),
            6 => red!("query copy range, destination usage or alignment"),
            7 => red!("push constant out of range: offset %u length %u", a, b),
            _ => {}
        }
    }
}
