// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Resource creation under the renderer's normal replay locks. The Rust
//! depth cache uses the same map as teardown. Dummy slots hold a +1 object
//! for the device lifetime. Each staging block and its views are handed
//! to the existing deferred release queue on rollover.
use super::*;
use crate::metal_helpers::{Map, nvn_hm_get, nvn_hm_put};
use std::{mem::size_of, ptr};

unsafe extern "C-unwind" {
    fn feo_m5_resident(resource: Id);
    fn feo_m5_defer(resource: Id);
    fn feo_m5_command() -> Id;
    fn feo_m5_zero_buffer() -> Id;
    fn feo_m5_registered(tid: i32, width: *mut u32) -> Id;
    fn feo_m5_block_bytes(tid: i32) -> i32;
    fn feo_m5_resource_notice(event: i32, off: usize, width: usize, format: usize, bytes: usize);
}

#[repr(C)]
struct DepthKey {
    state: u64,
    read: [u32; 2],
    write: [u32; 2],
    depth: i32,
    stencil: i32,
}
const _: () = assert!(size_of::<DepthKey>() == 32);

fn op(bits: u64, shift: u32) -> usize {
    (((bits >> shift) & 15) as usize).wrapping_sub(1)
}
fn face(k: &DepthKey, i: usize) -> Owned {
    let d = Owned(send!(class!(c"MTLStencilDescriptor"),c"new";Id));
    let first = 15 + 12 * i as u32;
    send!(d.0,c"setStencilCompareFunction:",usize=>op(k.state,7+4*i as u32);());
    send!(d.0,c"setStencilFailureOperation:",usize=>op(k.state,first);());
    send!(d.0,c"setDepthFailureOperation:",usize=>op(k.state,first+4);());
    send!(d.0,c"setDepthStencilPassOperation:",usize=>op(k.state,first+8);());
    send!(d.0,c"setReadMask:",u32=>k.read[i];());
    send!(d.0,c"setWriteMask:",u32=>k.write[i];());
    d
}
fn depth_descriptor(k: &DepthKey) -> Owned {
    let d = Owned(send!(class!(c"MTLDepthStencilDescriptor"),c"new";Id));
    if k.depth != 0 && k.state & 1 != 0 {
        send!(d.0,c"setDepthCompareFunction:",usize=>op(k.state,2);());
        send!(d.0,c"setDepthWriteEnabled:",bool=>k.state&2!=0;());
    }
    if k.stencil != 0 && k.state & 64 != 0 {
        let front = face(k, 0);
        let back = face(k, 1);
        send!(d.0,c"setFrontFaceStencil:",Id=>front.0;());
        send!(d.0,c"setBackFaceStencil:",Id=>back.0;());
    }
    d
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_depth(
    device: Id,
    map: *mut Map,
    state: u64,
    read: *const [u32; 2],
    write: *const [u32; 2],
    depth: i32,
    stencil: i32,
) -> Id {
    let k = DepthKey {
        state,
        read: unsafe { *read },
        write: unsafe { *write },
        depth,
        stencil,
    };
    let key = ptr::from_ref(&k).cast();
    unsafe {
        if (*map).klen == 0 {
            (*map).klen = size_of::<DepthKey>() as u32;
        }
        let object = nvn_hm_get(map, key);
        if !object.is_null() {
            return object;
        }
    }
    let desc = depth_descriptor(&k);
    let object = send!(device,c"newDepthStencilStateWithDescriptor:",Id=>desc.0;Id);
    // nvn_hm_put assumes ownership of the +1 from new.
    unsafe { objc_release(nvn_hm_put(map, key, object)) };
    object
}

const TEXTURE_BUFFER: usize = 9;
const PRIVATE: usize = 2;
const PRIVATE_OPTIONS: usize = PRIVATE << 4;
const DEPTH32: usize = 252;
const UINT: i32 = 1;
const SINT: i32 = 2;
const DEPTH: i32 = 3;
const READ: usize = 1;
const WRITE: usize = 2;
const TARGET: usize = 4;
const IMAGE: i32 = 1;
const BUFFER: i32 = 2;

fn pixel_format(mode: i32, ty: usize, pixel: i32) -> usize {
    match (pixel, mode, ty) {
        (UINT, 0, 4 | 8) => 113, // MSAA supports 16-bit integer components.
        (SINT, 0, 4 | 8) => 114,
        (UINT, _, _) => 123,
        (SINT, _, _) => 124,
        (_, IMAGE, _) => 115,
        (_, BUFFER, _) => 125,
        (DEPTH, _, _) => DEPTH32,
        _ => 70,
    }
}
fn tex_desc(ty: usize, pf: usize, mode: i32) -> Owned {
    let d = Owned(send!(class!(c"MTLTextureDescriptor"),c"new";Id));
    let multisample = mode == 0 && matches!(ty, 4 | 8);
    let private = mode == IMAGE || multisample;
    let usage = if mode == IMAGE {
        READ | WRITE
    } else if multisample {
        READ | TARGET
    } else {
        READ
    };
    send!(d.0,c"setTextureType:",usize=>ty;());
    send!(d.0,c"setPixelFormat:",usize=>pf;());
    send!(d.0,c"setWidth:",usize=>1;());
    send!(d.0,c"setHeight:",usize=>1;());
    send!(d.0,c"setDepth:",usize=>1;());
    send!(d.0,c"setStorageMode:",usize=>if private {PRIVATE} else {0};());
    send!(d.0,c"setUsage:",usize=>usage;());
    if multisample {
        send!(d.0,c"setSampleCount:",usize=>4;());
    }
    d
}
fn texture_buffer(format: usize, width: usize, options: usize, usage: usize) -> Id {
    send!(class!(c"MTLTextureDescriptor"),c"textureBufferDescriptorWithPixelFormat:width:resourceOptions:usage:",usize=>format,usize=>width,usize=>options,usize=>usage;Id)
}
fn view(buffer: Id, desc: Id, offset: usize, row: usize) -> Id {
    send!(buffer,c"newTextureWithDescriptor:offset:bytesPerRow:",Id=>desc,usize=>offset,usize=>row;Id)
}
fn new_buffer(device: Id, bytes: usize, options: usize) -> Id {
    send!(device,c"newBufferWithLength:options:",usize=>bytes,usize=>options;Id)
}
fn options(buffer: Id) -> usize {
    send!(buffer,c"resourceOptions";usize)
}
pub(super) fn contents(buffer: Id) -> *mut u8 {
    send!(buffer,c"contents";*mut u8)
}
pub(super) fn resource_id(texture: Id) -> u64 {
    send!(texture,c"gpuResourceID";u64)
}

#[repr(C)]
struct ClearColor(f64, f64, f64, f64);
#[repr(C)]
struct Region {
    origin: [usize; 3],
    size: [usize; 3],
}
fn clear_msaa(tex: Id, depth: bool) {
    let pass = send!(class!(c"MTLRenderPassDescriptor"),c"renderPassDescriptor";Id);
    let att = if depth {
        send!(pass,c"depthAttachment";Id)
    } else {
        let colors = send!(pass,c"colorAttachments";Id);
        send!(colors,c"objectAtIndexedSubscript:",usize=>0;Id)
    };
    send!(att,c"setTexture:",Id=>tex;());
    send!(att,c"setLoadAction:",usize=>2;());
    if depth {
        send!(att,c"setClearDepth:",f64=>0.;());
    } else {
        send!(att,c"setClearColor:",ClearColor=>ClearColor(0.,0.,0.,0.);());
    }
    send!(att,c"setStoreAction:",usize=>1;());
    let cb = unsafe { feo_m5_command() };
    let enc = send!(cb,c"renderCommandEncoderWithDescriptor:",Id=>pass;Id);
    send!(enc,c"endEncoding";());
    send!(cb,c"commit";());
    send!(cb,c"waitUntilCompleted";());
}

fn make_dummy(device: Id, mode: i32, ty: usize, pf: usize) -> Id {
    if mode == BUFFER {
        let b = unsafe { feo_m5_zero_buffer() };
        return view(
            b,
            texture_buffer(pf, length(b) / 16, options(b), READ),
            0,
            length(b),
        );
    }
    if mode == IMAGE && ty == TEXTURE_BUFFER {
        let d = texture_buffer(pf, 16, PRIVATE_OPTIONS, READ | WRITE);
        let b = Owned(new_buffer(device, 256, PRIVATE_OPTIONS));
        unsafe { feo_m5_resident(b.0) };
        return view(b.0, d, 0, 256);
    }
    let d = tex_desc(ty, pf, mode);
    let texture = send!(device,c"newTextureWithDescriptor:",Id=>d.0;Id);
    if mode == IMAGE {
        return texture;
    }
    if matches!(ty, 4 | 8) {
        if texture.is_null() {
            unsafe { feo_m5_resource_notice(139, 0, ty, pf, 0) };
        } else {
            clear_msaa(texture, pf == DEPTH32);
        }
    } else if pf != DEPTH32 {
        let zero = [0u8; 64];
        for face in 0..if matches!(ty, 5 | 6) { 6 } else { 1 } {
            let region = Region {
                origin: [0; 3],
                size: [1; 3],
            };
            send!(texture,c"replaceRegion:mipmapLevel:slice:withBytes:bytesPerRow:bytesPerImage:",Region=>region,usize=>0,usize=>face,*const u8=>zero.as_ptr(),usize=>16,usize=>16;());
        }
    }
    texture
}

// Slots belong to the same replay lock as the corresponding RID tables.
// Read-only zero resources and image write sinks never share a slot.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_dummy(
    device: Id,
    mode: i32,
    ty: usize,
    pixel: i32,
    rid: *mut u64,
    slot: *mut Id,
) -> Id {
    let current = unsafe { *slot };
    if !current.is_null() {
        return current;
    }
    let result = make_dummy(device, mode, ty, pixel_format(mode, ty, pixel));
    unsafe {
        *slot = result;
        *rid = resource_id(result);
        if mode != BUFFER && !result.is_null() {
            feo_m5_resident(result);
        }
    }
    result
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_zero_sampler(device: Id) -> Id {
    static mut SAMPLER: Id = null_mut();
    let current = unsafe { SAMPLER };
    if !current.is_null() {
        return current;
    }
    let d = Owned(send!(class!(c"MTLSamplerDescriptor"),c"new";Id));
    send!(d.0,c"setSupportArgumentBuffers:",bool=>true;());
    let s = send!(device,c"newSamplerStateWithDescriptor:",Id=>d.0;Id);
    unsafe { SAMPLER = s };
    s
}

pub(super) fn root(mut texture: Id) -> Id {
    loop {
        let parent = send!(texture,c"parentTexture";Id);
        if parent.is_null() {
            return texture;
        }
        texture = parent;
    }
}
fn backing(t: Id) -> Id {
    send!(t,c"buffer";Id)
}
fn offset(t: Id) -> usize {
    send!(t,c"bufferOffset";usize)
}
fn width(t: Id) -> usize {
    send!(t,c"width";usize)
}

fn lead(tid: i32, texture: Id) -> (Id, u32) {
    if send!(texture,c"textureType";usize) != TEXTURE_BUFFER {
        return (null_mut(), 0);
    }
    let mut n = 0;
    let own = root(unsafe { feo_m5_registered(tid, &mut n) });
    if own.is_null() {
        return (null_mut(), 0);
    }
    let actual = root(texture);
    if actual != own {
        let buffer = backing(actual);
        if buffer.is_null()
            || buffer != backing(own)
            || offset(actual) != offset(own)
            || width(actual) != width(own)
        {
            return (null_mut(), 0);
        }
    }
    (actual, width(actual).saturating_sub(n as usize) as u32)
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_lead(tid: i32, texture: Id) -> u32 {
    lead(tid, texture).1
}

#[derive(Clone, Copy)]
#[repr(C)]
struct CopySlot {
    src: Id,
    copy: Id,
    epoch: u64,
    rid: u64,
}
#[repr(C)]
struct Staging<'a> {
    block: &'a mut Id,
    views: &'a mut Id,
    used: &'a mut usize,
    copies: &'a mut u64,
    cache: &'a mut [CopySlot; 512],
}
impl Staging<'_> {
    fn reserve(&mut self, device: Id, row: usize) -> bool {
        if !self.block.is_null() && row <= length(*self.block).saturating_sub(*self.used) {
            return true;
        }
        let next = new_buffer(device, row.max(4 << 20), 1); // shared, write-combined
        if next.is_null() {
            unsafe { feo_m5_resource_notice(118, 0, 0, 0, 0) };
            return false;
        }
        // ARC owns the +1s after handoff, including teardown between launches.
        let old_block = std::mem::replace(self.block, next);
        let old_views = std::mem::replace(self.views, Owned::retain(array()).into_raw());
        if !old_block.is_null() {
            for old in [old_block, old_views] {
                unsafe {
                    feo_m5_defer(old);
                    objc_release(old);
                }
            }
        }
        *self.used = 0;
        unsafe { feo_m5_resident(next) };
        true
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_shadow(
    device: Id,
    epoch: u64,
    tid: i32,
    t: Id,
    rid: *mut u64,
    stage: &mut Staging<'_>,
) -> Id {
    let (actual, lead) = lead(tid, t);
    if lead == 0 {
        return t;
    }
    let src = backing(actual);
    let bpb = unsafe { feo_m5_block_bytes(tid) };
    if src.is_null() || bpb <= 0 {
        return t;
    }
    let bpb = bpb as usize;
    let off = offset(actual).saturating_add(lead as usize * bpb);
    let available = length(src).saturating_sub(off);
    if available == 0 {
        return t;
    }
    if send!(src,c"storageMode";usize) == PRIVATE || contents(src).is_null() {
        unsafe { feo_m5_resource_notice(117, off, lead as usize, 0, 0) };
        return t;
    }
    // g_rmu protects the staging block, cache and deferred retirement.
    let index = (t as usize >> 4) & 511;
    let cached = stage.cache[index];
    if cached.src == t && cached.epoch == epoch {
        unsafe { *rid = cached.rid };
        return cached.copy;
    }
    let Some(w) = width(t).checked_sub(lead as usize) else {
        return t;
    };
    let Some(bytes) = w.checked_mul(bpb) else {
        return t;
    };
    let Some(row) = bytes.checked_next_multiple_of(256) else {
        return t;
    };
    if !stage.reserve(device, row) {
        return t;
    }
    let n = bytes.min(available);
    unsafe {
        ptr::copy_nonoverlapping(
            contents(src).add(off),
            contents(*stage.block).add(*stage.used),
            n,
        );
    }
    let pf = send!(t,c"pixelFormat";usize);
    let d = texture_buffer(pf, w, options(*stage.block), READ);
    let swizzle = send!(t,c"swizzle";u32);
    send!(d,c"setSwizzle:",u32=>swizzle;());
    let copy = Owned(view(*stage.block, d, *stage.used, row));
    if copy.0.is_null() {
        unsafe { feo_m5_resource_notice(119, off, w, pf, n) };
        return t;
    }
    *stage.used += row;
    add(*stage.views, copy.0);
    if *stage.copies == 0 {
        unsafe { feo_m5_resource_notice(0, off, w, pf, n) };
    }
    *stage.copies = stage.copies.wrapping_add(1);
    let id = resource_id(copy.0);
    stage.cache[index] = CopySlot {
        src: t,
        copy: copy.0,
        epoch,
        rid: id,
    };
    unsafe { *rid = id };
    copy.0
}

// Fill the shared Metal buffer directly. This avoids a temporary
// 1.5 MiB allocation and a second full copy for the quad table.
unsafe fn fill_indices(dst: *mut u32, count: u32, fan: bool) {
    if fan {
        for i in 0..count {
            unsafe {
                dst.cast::<[u32; 3]>()
                    .add(i as usize)
                    .write([0, i + 1, i + 2])
            };
        }
    } else {
        for i in 0..count {
            let b = 4 * i;
            unsafe {
                dst.cast::<[u32; 6]>()
                    .add(i as usize)
                    .write([b, b + 1, b + 2, b, b + 2, b + 3])
            };
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_indices(device: Id, count: u32, fan: i32, gpu: *mut u64) -> Id {
    let buffer = new_buffer(device, count as usize * if fan == 0 { 24 } else { 12 }, 0);
    if !buffer.is_null() {
        unsafe {
            fill_indices(contents(buffer).cast(), count, fan != 0);
        }
    }
    let address = send!(buffer,c"gpuAddress";u64);
    unsafe {
        *gpu = address;
        feo_m5_resident(buffer);
    }
    buffer
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn direct_shared_indices() {
        for fan in [true, false] {
            let stride = if fan { 3 } else { 6 };
            let mut words = vec![0u32; 65536 * stride];
            unsafe {
                fill_indices(words.as_mut_ptr(), 65536, fan);
            }
            for (i, row) in words.chunks_exact(stride).enumerate() {
                let i = i as u32;
                if fan {
                    assert_eq!(row, [0, i + 1, i + 2]);
                } else {
                    assert_eq!(
                        row,
                        [4 * i, 4 * i + 1, 4 * i + 2, 4 * i, 4 * i + 2, 4 * i + 3]
                    );
                }
            }
        }
    }
}
