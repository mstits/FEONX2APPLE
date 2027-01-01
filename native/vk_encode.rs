// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Metal encoders for Vulkan fans, query copies, transfers and clears. Every
//! entry runs under the queue mutex, including teardown. Recorded handles and
//! the replay frame are valid until submission. No mutable borrow of that
//! frame may survive a call which can split a submission or resume a pass.
use crate::{
    vk_device::device,
    vk_draw::{Buffer, Replay, Size as Triple},
    vk_format::Format,
    vk_host::{
        DONE, FAN_PIPES, N_COPY, N_DRAW, blit, end_blit, end_comp, end_rp, load_rp, reopen_rp,
        split_submit, wait_done,
    },
    vk_metal::*,
};
use std::{
    cell::UnsafeCell,
    ffi::{CStr, c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr::null_mut,
    sync::atomic::{AtomicBool, Ordering},
};

unsafe extern "C" {
    fn dm_log(format: *const c_char, ...);
    fn feo_vk_mem_buf(handle: Id) -> Id;
    fn host_msl_lib(device: Id, compiler: Id, name: *const c_char, error: *mut Id) -> Id;
}

macro_rules! red_once {
    ($message:literal $(, $value:expr)*) => {{
        static REPORTED: AtomicBool = AtomicBool::new(false);
        if !REPORTED.swap(true, Ordering::Relaxed) {
            dm_log(concat!("[dm] [vk] [RED] ", $message, "\0").as_ptr().cast() $(, $value)*);
        }
    }};
}

mod buffer;
mod clear;
mod fan;
mod image;

pub(crate) use buffer::transfer_buffer;
pub(crate) use clear::{clear_attachment_rects, clear_attachments};
pub(crate) use fan::{copy_queries, fan_arrays, fan_indexed, fan_indirect, fan_prepare};

// Only these immutable fields of an image are observed during encoding.
#[repr(C)]
struct Image {
    texture: Id,
    format: *const Format,
    vk: u32,
    kind: u32,
    extent: [u32; 3],
    mips: u32,
    layers: u32,
    samples: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Viewport(f64, f64, f64, f64, f64, f64);

const _: () = {
    assert!(offset_of!(Replay, fan_out) == 48 && offset_of!(Replay, fan_jobs) == 56);
    assert!(offset_of!(Replay, layers) == 128 && offset_of!(Replay, query) == 4256);
    assert!(offset_of!(Replay, rpd) == 4264 && offset_of!(Replay, formats) == 4272);
    assert!(offset_of!(Replay, cut) == 4416);
    assert!(offset_of!(Buffer, offset) == 24 && offset_of!(Format, conversion) == 28);
    assert!(size_of::<Triple>() == 24 && size_of::<Viewport>() == 48);
};

// These Metal caches are only accessed by the queue owner. Each mutable
// borrow ends before any callback that can resume or split a pass.
struct QueueCache<T>(UnsafeCell<T>);
// SAFETY: all accesses, including resets, are serialized by the queue mutex.
unsafe impl<T> Sync for QueueCache<T> {}

/// Holds a +1 result of a new* method. Cached entries transfer their reference
/// into the queue's cache, while short-lived descriptors release on every exit.
struct Owned(Id);
impl Owned {
    const fn empty() -> Self {
        Self(null_mut())
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { release(self.0) }
    }
}

unsafe fn error_text(error: Id) -> *const c_char {
    unsafe {
        let description = msg!(error, "localizedDescription" => Id);
        let text = msg!(description, "UTF8String" => *const c_char);
        if text.is_null() {
            c"unknown error".as_ptr()
        } else {
            text
        }
    }
}

unsafe fn library(source: &CStr, options: Id, error: &mut Id) -> Owned {
    unsafe {
        Owned(msg!(device(), "newLibraryWithSource:options:error:" => Id,
                   string(source) => Id, options => Id, error => *mut Id))
    }
}

unsafe fn compute_pipeline(lib: Id, name: &CStr, error: &mut Id) -> Owned {
    unsafe {
        let function = Owned(msg!(lib, "newFunctionWithName:" => Id, string(name) => Id));
        if function.0.is_null() {
            return Owned::empty();
        }
        Owned(
            msg!(device(), "newComputePipelineStateWithFunction:error:" => Id,
                   function.0 => Id, error => *mut Id),
        )
    }
}

unsafe fn render_descriptor(lib: Id, vertex: &CStr, fragment: Option<&CStr>) -> Owned {
    unsafe {
        let d = Owned(new(c"MTLRenderPipelineDescriptor"));
        let vs = Owned(msg!(lib, "newFunctionWithName:" => Id, string(vertex) => Id));
        msg!(d.0, "setVertexFunction:" => (), vs.0 => Id);
        if let Some(name) = fragment {
            let fs = Owned(msg!(lib, "newFunctionWithName:" => Id, string(name) => Id));
            msg!(d.0, "setFragmentFunction:" => (), fs.0 => Id);
        }
        d
    }
}

unsafe fn color_attachment(descriptor: Id, index: usize) -> Id {
    unsafe {
        let array = msg!(descriptor, "colorAttachments" => Id);
        msg!(array, "objectAtIndexedSubscript:" => Id, index => usize)
    }
}

unsafe fn pass_descriptor() -> Id {
    unsafe { msg!(class(c"MTLRenderPassDescriptor"), "renderPassDescriptor" => Id) }
}

unsafe fn encoder(state: Id, descriptor: Id) -> Id {
    unsafe {
        msg!((*state.cast::<Replay>()).cb, "renderCommandEncoderWithDescriptor:" => Id, descriptor => Id)
    }
}

unsafe fn set_buffer(encoder: Id, buffer: Id, offset: usize, index: usize) {
    unsafe {
        msg!(encoder, "setBuffer:offset:atIndex:" => (), buffer => Id, offset => usize, index => usize)
    }
}

pub(crate) unsafe fn split_for_transfer(state: Id) {
    unsafe {
        let s = state.cast::<Replay>();
        if !(*s).re.is_null() {
            end_rp(state, 0);
            (*s).cut = 1;
        }
        end_blit(state);
        end_comp(state);
    }
}

/// Drop Metal objects while the device and queue are still available.
pub(crate) unsafe fn teardown() {
    unsafe {
        fan::reset();
        image::reset();
        clear::reset();
        buffer::reset();
    }
}
