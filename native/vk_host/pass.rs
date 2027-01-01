// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Encoder transitions and render-pass realization from vk_pass's plan.
use super::*;
use crate::vk_pass::{Extent, Plan, Rect, feo_vk_pass_clip, feo_vk_pass_keep};

use crate::vk_format::{ClearColor, feo_vk_fmt_clear_color};

unsafe extern "C" {
    pub(super) fn feo_vk_pass_query(q: *mut Submission, pool: Id, index: u32, slot: u32, kind: u8);
}
unsafe extern "C-unwind" {
    fn feo_vk_pass_plan(state: Id, command: Id, dynamic: i32, plan: *mut Plan);
    fn feo_vk_pass_join(state: Id, command: Id) -> i32;
    pub(super) fn feo_vk_pass_hold(state: Id) -> i32;
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_pass_extent(texture: Id) -> Extent {
    unsafe {
        Extent {
            width: msg!(texture,"width"=>usize) as u32,
            height: msg!(texture,"height"=>usize) as u32,
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_pass_stencil_view(texture: Id) -> i32 {
    unsafe { i32::from(msg!(texture,"pixelFormat"=>usize) == 261) }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_pass_root(mut texture: Id) -> Id {
    unsafe {
        loop {
            let parent = msg!(texture,"parentTexture"=>Id);
            if parent.is_null() {
                return texture;
            }
            texture = parent;
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_pass_linear(texture: Id) -> i32 {
    unsafe { i32::from(!msg!(texture,"buffer"=>Id).is_null()) }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_pass_same(a: Id, b: Id) -> i32 {
    unsafe {
        i32::from(
            a == b
                || (!a.is_null()
                    && !b.is_null()
                    && feo_vk_pass_root(a) == feo_vk_pass_root(b)
                    && msg!(a,"pixelFormat"=>usize) == msg!(b,"pixelFormat"=>usize)
                    && msg!(a,"textureType"=>usize) == msg!(b,"textureType"=>usize)
                    && msg!(a,"parentRelativeLevel"=>usize)
                        == msg!(b,"parentRelativeLevel"=>usize)
                    && msg!(a,"parentRelativeSlice"=>usize)
                        == msg!(b,"parentRelativeSlice"=>usize)),
        )
    }
}

pub(super) unsafe fn descriptor() -> Id {
    unsafe { msg!(class(c"MTLRenderPassDescriptor"),"renderPassDescriptor"=>Id) }
}
pub(super) unsafe fn attachment(d: Id, slot: usize) -> Id {
    unsafe {
        match slot {
            8 => msg!(d,"depthAttachment"=>Id),
            9 => msg!(d,"stencilAttachment"=>Id),
            _ => msg!(msg!(d,"colorAttachments"=>Id),"objectAtIndexedSubscript:"=>Id,slot=>usize),
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_pass_texture(s: *mut Replay, slot: u32) -> Id {
    unsafe { msg!(attachment((*s).rpd,slot as usize),"texture"=>Id) }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_pass_resolving(s: *mut Replay, slot: u32) -> i32 {
    unsafe { i32::from(!msg!(attachment((*s).rpd,slot as usize),"resolveTexture"=>Id).is_null()) }
}

pub(super) unsafe fn set_clear(a: Id, slot: usize, format: Id, value: *const u32) {
    unsafe {
        match slot {
            8 => msg!(a,"setClearDepth:"=>(),f64::from(f32::from_bits(value.read()))=>f64),
            9 => msg!(a,"setClearStencil:"=>(),value.add(1).read()=>u32),
            _ => {
                msg!(a,"setClearColor:"=>(),feo_vk_fmt_clear_color(format.cast::<crate::vk_format::Format>().as_ref(), &*value.cast())=>ClearColor)
            }
        }
    }
}

pub(super) unsafe fn texture_descriptor(pixel: usize, w: u32, h: u32, usage: usize) -> Id {
    unsafe {
        let td = msg!(class(c"MTLTextureDescriptor"),"texture2DDescriptorWithPixelFormat:width:height:mipmapped:"=>Id,
            pixel=>usize,w as usize=>usize,h as usize=>usize,false=>bool);
        msg!(td,"setStorageMode:"=>(),2=>usize);
        msg!(td,"setUsage:"=>(),usage=>usize);
        td
    }
}

pub(super) unsafe fn render(cb: Id, descriptor: Id) -> Id {
    unsafe { msg!(cb,"renderCommandEncoderWithDescriptor:"=>Id,descriptor=>Id) }
}

// A render area covering only part of a multisampled attachment must
// leave the rest of the resolve destination untouched. Resolve one layer
// at a time into a temporary texture, then blit only the clipped pixels.
unsafe fn resolve(s: *mut Replay, slot: usize, dst: Id) {
    unsafe {
        let a = attachment((*s).rpd, slot);
        let src = msg!(a,"texture"=>Id);
        if src.is_null() {
            return;
        }
        let level = msg!(a,"level"=>usize);
        let (w, h) = (
            (msg!(src,"width"=>usize) >> level).max(1) as u32,
            (msg!(src,"height"=>usize) >> level).max(1) as u32,
        );
        let mut clip = [0; 4];
        let size = feo_vk_pass_extent(dst);
        let rect: Rect = mem::transmute((*s).area);
        if feo_vk_pass_clip(rect, w.min(size.width), h.min(size.height), &mut clip) == 0 {
            return;
        }
        let td = texture_descriptor(msg!(src,"pixelFormat"=>usize), w, h, 4);
        let temp = msg!(device(),"newTextureWithDescriptor:"=>Id,td=>Id);
        if temp.is_null() {
            red!("cannot allocate partial render pass resolve texture");
            return;
        }
        let [x, y, width, height] = clip;
        let base = msg!(a,"slice"=>usize);
        for layer in 0..(*s).layers as usize {
            let d = descriptor();
            let color = attachment(d, 0);
            msg!(color,"setTexture:"=>(),src=>Id);
            msg!(color,"setLevel:"=>(),level=>usize);
            msg!(color,"setSlice:"=>(),base+layer=>usize);
            msg!(color,"setResolveTexture:"=>(),temp=>Id);
            msg!(color,"setResolveLevel:"=>(),0=>usize);
            msg!(color,"setResolveSlice:"=>(),0=>usize);
            msg!(color,"setLoadAction:"=>(),1=>usize);
            msg!(color,"setStoreAction:"=>(),3=>usize);
            msg!(render((*s).cb,d),"endEncoding"=>());
            let be = msg!((*s).cb,"blitCommandEncoder"=>Id);
            msg!(be,"copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toTexture:destinationSlice:destinationLevel:destinationOrigin:"=>(),
                temp=>Id,0=>usize,0=>usize,Size(x,y,0)=>Size,Size(width,height,1)=>Size,
                dst=>Id,layer=>usize,0=>usize,Size(x,y,0)=>Size);
            msg!(be,"endEncoding"=>());
        }
        release(temp);
    }
}

pub(crate) unsafe fn end_rp(state: Id, final_pass: i32) {
    unsafe {
        let s = state.cast::<Replay>();
        let re = (*s).re;
        if !re.is_null() {
            for i in 0..10 {
                if feo_vk_pass_texture(s, i as u32).is_null() {
                    continue;
                }
                let original = (*s).stores[i];
                let action = if final_pass != 0 {
                    original
                } else if i == 9 {
                    1
                } else {
                    feo_vk_pass_keep(original)
                };
                match i {
                    8 => msg!(re,"setDepthStoreAction:"=>(),action=>usize),
                    9 => msg!(re,"setStencilStoreAction:"=>(),action=>usize),
                    _ => msg!(re,"setColorStoreAction:atIndex:"=>(),action=>usize,i=>usize),
                }
            }
            close(&raw mut (*s).re);
        }
        if final_pass == 0 || (*s).rpd.is_null() {
            return;
        }
        for i in 0..8 {
            let dst = mem::replace(&mut (*s).resolves[i], null_mut());
            if !dst.is_null() {
                resolve(s, i, dst);
                release(dst);
            }
        }
    }
}

pub(super) unsafe fn finish_rp(state: Id) {
    unsafe {
        let s = state.cast::<Replay>();
        end_rp(state, 1);
        (*s).cut = 0;
        adopt(&raw mut (*s).rpd, null_mut());
        (*s).held = 0;
    }
}

pub(crate) unsafe fn blit(state: Id, op: u32) -> Id {
    unsafe {
        let s = state.cast::<Replay>();
        if !(*s).re.is_null() {
            static SPLITS: AtomicU32 = AtomicU32::new(0);
            if SPLITS.fetch_add(1, Relaxed) < 3 && device::log_enabled() {
                log!(
                    "copy inside a render pass (command %u): the pass is split and the next draw continues it",
                    op
                );
            }
            interrupt_pass(state);
        }
        end_comp(state);
        if (*s).be.is_null() {
            (*s).be = retain(msg!((*s).cb,"blitCommandEncoder"=>Id));
        }
        (*s).be
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_pass_oom() -> ! {
    unsafe { dm_log(c"[dm] FATAL [vk] out of memory for query writes".as_ptr()) };
    std::process::abort()
}

pub(super) unsafe fn occ_start(s: *mut Replay) {
    unsafe {
        if (*s).active_query.is_null() || (*s).re.is_null() {
            return;
        }
        let q = (*s).query.cast::<Submission>();
        if (*q).nvis == (*q).capacity {
            red!("occlusion query: more encoders than the visibility buffer has slots");
            return;
        }
        feo_vk_pass_query(q, (*s).active_query, (*s).query_first, (*q).nvis, 0);
        msg!((*s).re,"setVisibilityResultMode:offset:"=>(),2=>usize,(*q).nvis as usize*8=>usize);
        (*q).nvis += 1;
    }
}

pub(crate) unsafe fn load_rp(state: Id) {
    unsafe {
        let s = state.cast::<Replay>();
        end_blit(state);
        end_comp(state);
        for i in 0..10 {
            let a = attachment((*s).rpd, i);
            if !msg!(a,"texture"=>Id).is_null() {
                msg!(a,"setLoadAction:"=>(),1=>usize);
            }
        }
    }
}

unsafe fn open(s: *mut Replay) {
    unsafe {
        strong(&raw mut (*s).re, render((*s).cb, (*s).rpd));
        (*s).enc_id = ENCODER_ID.fetch_add(1, Relaxed) + 1;
        (*s).applied = null_mut();
        adopt(&raw mut (*s).cur_dss, null_mut());
        (*s).vp_dirty = 1;
        (*s).sc_dirty = 1;
        (*s).db_live = 0;
        (*s).vb_dirty = 0x3fff;
        (*s).res_dirty = u32::MAX;
        (*s).pc_dirty = u32::MAX;
        (*s).enc_cull = -1;
        (*s).enc_wind = -1;
        (*s).enc_fill = -1;
        (*s).enc_clip = -1;
        (*s).joined = 0;
        (*s).join_check = 0;
        (*s).stored = 0;
        occ_start(s);
    }
}

pub(crate) unsafe fn reopen_rp(state: Id) {
    unsafe {
        let s = state.cast::<Replay>();
        encode::fan_prepare(state, (*s).command);
        (*s).cut = 0;
        N_RESUME.fetch_add(1, Relaxed);
        open(s);
    }
}
pub(super) unsafe fn resume_rp(state: Id) {
    unsafe {
        load_rp(state);
        reopen_rp(state);
    }
}

pub(super) unsafe fn begin_pass(state: Id, command: Id, dynamic: bool) {
    unsafe {
        let s = state.cast::<Replay>();
        if !dynamic && (*s).held != 0 {
            (*s).held = 0;
            if feo_vk_pass_join(state, command) != 0 {
                N_JOIN.fetch_add(1, Relaxed);
                return;
            }
        }
        end_blit(state);
        end_comp(state);
        end_rp(state, 1);
        for dst in &mut (*s).resolves {
            adopt(dst, null_mut());
        }
        let mut plan: Plan = mem::zeroed();
        feo_vk_pass_plan(state, command, i32::from(dynamic), &mut plan);
        let d = descriptor();
        let mut mask = plan.mask;
        while mask != 0 {
            let i = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let slot = &plan.slots[i];
            let a = attachment(d, i);
            msg!(a,"setTexture:"=>(),slot.texture=>Id);
            msg!(a,"setLoadAction:"=>(),if slot.clear.is_null(){1}else{2}=>usize);
            msg!(a,"setStoreAction:"=>(),4=>usize);
            if !slot.clear.is_null() {
                let format = if i < 8 { (*s).formats[i] } else { null_mut() };
                set_clear(a, i, format, slot.clear.cast());
            }
            if slot.deferred != 0 {
                strong(&raw mut (*s).resolves[i], slot.resolve);
            } else if !slot.resolve.is_null() {
                msg!(a,"setResolveTexture:"=>(),slot.resolve=>Id);
                if i == 8 {
                    msg!(a,"setDepthResolveFilter:"=>(),slot.filter as usize=>usize);
                }
            }
        }
        if plan.unsupported & 1 != 0 {
            red!("partial dynamic rendering depth resolve not implemented");
        }
        if plan.unsupported & 2 != 0 {
            red!("dynamic rendering stencil resolve not implemented");
        }
        if plan.explicit_size != 0 {
            msg!(d,"setRenderTargetWidth:"=>(),(*s).width as usize=>usize);
            msg!(d,"setRenderTargetHeight:"=>(),(*s).height as usize=>usize);
            msg!(d,"setDefaultRasterSampleCount:"=>(),1=>usize);
        }
        if plan.array_length != 0 {
            msg!(d,"setRenderTargetArrayLength:"=>(),plan.array_length as usize=>usize);
        }
        let visibility = (*(*s).query.cast::<Submission>()).visibility;
        if !visibility.is_null() {
            msg!(d,"setVisibilityResultBuffer:"=>(),visibility=>Id);
            msg!(d,"setVisibilityResultType:"=>(),1=>usize);
        }
        strong(&raw mut (*s).rpd, d);
        let [x, y, w, h] = (*s).area;
        let mut rect = [x, y, w, h, 0, (*s).layers];
        for clear in &mut plan.clears[..plan.count as usize] {
            encode::clear_attachment_rects(
                state,
                ptr::from_mut(clear).cast(),
                rect.as_mut_ptr().cast(),
                1,
            );
        }
        let header = (*s).command.cast::<Header>();
        encode::fan_prepare(state, (*s).command.byte_add((*header).size as usize));
        open(s);
        N_PASS.fetch_add(1, Relaxed);
    }
}
