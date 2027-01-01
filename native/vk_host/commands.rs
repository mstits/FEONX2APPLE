// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Metal work issued by the Vulkan stream interpreter. A command body's
//! address stays stable through replay, including secondary command buffers
//! and pre-converted triangle fans.
use super::*;
use crate::{
    vk_cmd::{Dispatch, Fill, Indirect, Transfer, Update},
    vk_draw::{feo_vk_draw_prim, feo_vk_geom_draw, feo_vk_pre_draw, feo_vk_tess_draw},
    vk_replay::{ClearImage, Draw, Image},
};

unsafe extern "C" {
    fn feo_vk_blit_image(state: Id, command: Id);
    fn feo_vk_resolve_image(state: Id, command: Id);
}
unsafe extern "C-unwind" {
    fn feo_vk_replay_clear_ranges(state: Id, command: Id);
    fn feo_vk_bind_res(s: Id, p: Id, shader: *const c_void, stage: i32);
    fn feo_vk_bind_push(s: Id, p: Id, shader: *const c_void, stage: i32);
    fn feo_vk_bind_args(s: Id, p: Id, shader: *const c_void, stage: i32) -> i32;
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_replay_finish(state: Id) {
    unsafe { finish_rp(state) }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_replay_clear(
    s: *mut Replay,
    x: *const ClearImage,
    level: u32,
    slice: u32,
    plane: u32,
    aspects: u32,
) {
    unsafe {
        let im = (*x).image;
        let d = pass::descriptor();
        for (aspect, slot) in [(1, 0), (2, 8), (4, 9)] {
            if aspects & aspect == 0 {
                continue;
            }
            let a = pass::attachment(d, slot);
            msg!(a,"setTexture:"=>(),(*im).texture=>Id);
            msg!(a,"setLevel:"=>(),level as usize=>usize);
            msg!(a,"setSlice:"=>(),slice as usize=>usize);
            msg!(a,"setDepthPlane:"=>(),plane as usize=>usize);
            msg!(a,"setLoadAction:"=>(),2=>usize);
            msg!(a,"setStoreAction:"=>(),1=>usize);
            pass::set_clear(
                a,
                slot,
                (*im).format.cast_mut(),
                (&raw const (*x).value).cast(),
            );
        }
        msg!(pass::render((*s).cb,d),"endEncoding"=>());
    }
}

unsafe fn index_valid(s: *mut Replay) -> bool {
    unsafe {
        if (*s).ib.is_null() || (*(*s).ib).memory.is_null() {
            red!("index buffer not bound");
            return false;
        }
    }
    true
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_replay_draw(
    s: *mut Replay,
    x: *const Draw,
    indexed: i32,
    mode: u32,
) {
    unsafe {
        let args = &*x;
        if mode == 1 || mode == 2 {
            let draw = if mode == 1 {
                feo_vk_tess_draw
            } else {
                feo_vk_geom_draw
            };
            draw(
                &mut *s,
                args.count,
                args.instances,
                args.first,
                args.offset,
                args.first_instance,
                indexed,
            );
            return;
        }
        if feo_vk_pre_draw(&mut *s) == 0 || (indexed != 0 && !index_valid(s)) {
            return;
        }
        let mut fan = 0;
        let prim = feo_vk_draw_prim(&*s, &mut fan);
        if fan != 0 {
            if indexed != 0 {
                encode::fan_indexed(s.cast(), x.cast_mut().cast());
            } else {
                encode::fan_arrays(s.cast(), (*s).command.byte_add(size_of::<Header>()));
            }
        } else if indexed != 0 {
            let ib = &*(*s).ib;
            let off = ib.offset + (*s).ib_offset + args.first as usize * (*s).index_size as usize;
            msg!((*s).re,"drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:instanceCount:baseVertex:baseInstance:"=>(),
                prim=>usize,args.count as usize=>usize,(*s).index_type=>usize,memory(ib.memory)=>Id,off=>usize,
                args.instances as usize=>usize,args.offset as isize=>isize,args.first_instance as usize=>usize);
        } else {
            msg!((*s).re,"drawPrimitives:vertexStart:vertexCount:instanceCount:baseInstance:"=>(),prim=>usize,
                 args.first as usize=>usize,args.count as usize=>usize,args.instances as usize=>usize,args.first_instance as usize=>usize);
        }
        N_DRAW.fetch_add(1, Relaxed);
    }
}

unsafe fn indirect(state: Id, command: Id) {
    unsafe {
        let s = state.cast::<Replay>();
        let x = &*command.cast::<Indirect>();
        if x.count == 0 {
            return;
        }
        if let Some(p) = (*s).pipe.as_ref() {
            if p.input_points != 0 {
                red!("indirect tessellation draw not implemented");
                return;
            }
            if p.geom != 0 {
                red!("indirect geometry draw not implemented");
                return;
            }
        }
        if feo_vk_pre_draw(&mut *s) == 0 {
            return;
        }
        let args = &*x.buffer.cast::<Buffer>();
        if args.memory.is_null() {
            red!("indirect draw: the buffer has no bound memory");
            return;
        }
        if x.indexed != 0 && !index_valid(s) {
            return;
        }
        let mut fan = 0;
        let prim = feo_vk_draw_prim(&*s, &mut fan);
        if fan != 0 {
            encode::fan_indirect(state, command);
            return;
        }
        let ab = memory(args.memory);
        for i in 0..x.count as usize {
            let off = args.offset + x.offset as usize + i * x.stride as usize;
            if x.indexed != 0 {
                let ib = &*(*s).ib;
                msg!((*s).re,"drawIndexedPrimitives:indexType:indexBuffer:indexBufferOffset:indirectBuffer:indirectBufferOffset:"=>(),
                    prim=>usize,(*s).index_type=>usize,memory(ib.memory)=>Id,ib.offset+(*s).ib_offset=>usize,ab=>Id,off=>usize);
            } else {
                msg!((*s).re,"drawPrimitives:indirectBuffer:indirectBufferOffset:"=>(),prim=>usize,ab=>Id,off=>usize);
            }
            N_DRAW.fetch_add(1, Relaxed);
        }
    }
}

// False denotes a skipped dispatch. A zero-sized dispatch is a valid no-op.
unsafe fn dispatch(state: Id, x: &Dispatch) -> bool {
    unsafe {
        let s = state.cast::<Replay>();
        let p = (*s).compute;
        if p.is_null() {
            return false;
        }
        if (*p).cpso.is_null() {
            if (*p).told == 0 {
                (*p).told = 1;
                let keys = if (*p).keys[0] != 0 {
                    (*p).keys.as_ptr()
                } else {
                    c"(none)".as_ptr()
                };
                log!(
                    "[RED] dispatch skipped: compute pipeline %s was not built",
                    keys
                );
            }
            return false;
        }
        let indirect = x.buffer.cast::<Buffer>().as_ref();
        if let Some(args) = indirect {
            if args.memory.is_null() {
                red!("indirect dispatch: the buffer has no bound memory");
                return false;
            }
        } else if x.groups.contains(&0) {
            return true;
        }
        interrupt_pass(state);
        end_blit(state);
        if (*s).ce.is_null() {
            compute(s);
            if (*s).ce.is_null() {
                red!("cannot create a compute encoder");
                return false;
            }
            N_COMPUTE.fetch_add(1, Relaxed);
        }
        let encoder = (*s).ce;
        msg!(encoder,"setComputePipelineState:"=>(),(*p).cpso=>Id);
        let shader = (*p).cs.cast();
        feo_vk_bind_res(state, p.cast(), shader, 2);
        feo_vk_bind_push(state, p.cast(), shader, 2);
        if feo_vk_bind_args(state, p.cast(), shader, 2) == 0 {
            return false;
        }
        if let Some(args) = indirect {
            msg!(encoder,"dispatchThreadgroupsWithIndirectBuffer:indirectBufferOffset:threadsPerThreadgroup:"=>(),
                memory(args.memory)=>Id,args.offset+x.offset as usize=>usize,(*p).workgroup=>Size);
        } else {
            let [x, y, z] = x.groups.map(|n| n as usize);
            msg!(encoder,"dispatchThreadgroups:threadsPerThreadgroup:"=>(),Size(x,y,z)=>Size,(*p).workgroup=>Size);
        }
        N_DISPATCH.fetch_add(1, Relaxed);
        true
    }
}

unsafe fn copy_bytes(encoder: Id, src: Id, start: usize, dst: Id, offset: usize, len: usize) {
    unsafe {
        msg!(encoder,"copyFromBuffer:sourceOffset:toBuffer:destinationOffset:size:"=>(),
            src=>Id,start=>usize,dst=>Id,offset=>usize,len=>usize);
    }
}

unsafe fn fill(state: Id, op: u32, x: &Fill) {
    unsafe {
        let dst = &*x.dst.cast::<Buffer>();
        if dst.memory.is_null() {
            red!("a filled buffer has no bound memory");
            return;
        }
        let n = if x.size == u64::MAX {
            (dst.size - x.offset) & !3
        } else {
            x.size
        } as usize;
        if n == 0 {
            return;
        }
        let be = blit(state, op);
        let buffer = memory(dst.memory);
        let offset = dst.offset + x.offset as usize;
        let byte = x.data as u8;
        if x.data == u32::from_ne_bytes([byte; 4]) {
            msg!(be,"fillBuffer:range:value:"=>(),buffer=>Id,Range(offset,n)=>Range,byte=>u8);
        } else {
            let tmp = new_buffer(n, 0);
            let contents = msg!(tmp,"contents"=>*mut u32);
            if contents.is_null() {
                red!("cannot allocate a buffer for vkCmdFillBuffer");
                release(tmp);
                return;
            }
            std::slice::from_raw_parts_mut(contents, n / 4).fill(x.data);
            copy_bytes(be, tmp, 0, buffer, offset, n);
            release(tmp);
        }
        N_COPY.fetch_add(1, Relaxed);
    }
}

unsafe fn update(state: Id, op: u32, x: *const Update) {
    unsafe {
        let dst = &*(*x).dst.cast::<Buffer>();
        if dst.memory.is_null() {
            red!("an updated buffer has no bound memory");
            return;
        }
        let n = (*x).len as usize;
        if n == 0 {
            return;
        }
        let mut start = 0;
        let tmp = if n <= 65536 {
            let q = (*state.cast::<Replay>()).query.cast::<Submission>();
            arena((*q).serial, n, &mut start)
        } else {
            autorelease(new_buffer(n, 0))
        };
        if tmp.is_null() {
            red!(
                "cannot make a buffer for the %u bytes of a buffer update",
                (*x).len
            );
            return;
        }
        let data = (&raw const (*x).data).cast::<u8>();
        let contents = msg!(tmp,"contents"=>*mut u8);
        ptr::copy_nonoverlapping(data, contents.add(start), n);
        copy_bytes(
            blit(state, op),
            tmp,
            start,
            memory(dst.memory),
            dst.offset + (*x).offset as usize,
            n,
        );
        N_COPY.fetch_add(1, Relaxed);
    }
}

unsafe fn copy_buffer(state: Id, op: u32, x: *const Transfer<[u64; 3]>) {
    unsafe {
        let (a, b) = (&*(*x).src.cast::<Buffer>(), &*(*x).dst.cast::<Buffer>());
        if a.memory.is_null() || b.memory.is_null() {
            red!("a copied buffer has no bound memory");
            return;
        }
        let be = blit(state, op);
        let (src, dst) = (memory(a.memory), memory(b.memory));
        let regions = (&raw const (*x).regions).cast::<[u64; 3]>();
        for i in 0..(*x).count as usize {
            let [start, end, len] = *regions.add(i);
            copy_bytes(
                be,
                src,
                a.offset + start as usize,
                dst,
                b.offset + end as usize,
                len as usize,
            );
        }
        N_COPY.fetch_add((*x).count as u64, Relaxed);
    }
}

#[repr(C)]
struct ImageSide {
    aspects: u32,
    level: u32,
    layer: u32,
    count: u32,
    offset: [i32; 3],
}
impl ImageSide {
    fn origin(&self, volume: bool) -> Size {
        let [x, y, z] = self.offset;
        Size(x as usize, y as usize, if volume { z as usize } else { 0 })
    }
    fn slice(&self, volume: bool, index: u32) -> usize {
        if volume {
            0
        } else {
            (self.layer + index) as usize
        }
    }
}
#[repr(C)]
struct ImageCopy {
    from: ImageSide,
    to: ImageSide,
    extent: [u32; 3],
}
const _: () =
    assert!(size_of::<ImageCopy>() == 68 && offset_of!(Transfer<ImageCopy>, regions) == 20);

unsafe fn copy_image(state: Id, op: u32, x: *const Transfer<ImageCopy>) {
    unsafe {
        let (a, b) = (&*(*x).src.cast::<Image>(), &*(*x).dst.cast::<Image>());
        if a.texture.is_null() || b.texture.is_null() {
            red!("a copied image was not created");
            return;
        }
        if msg!(a.texture,"pixelFormat"=>usize) != msg!(b.texture,"pixelFormat"=>usize) {
            red!(
                "image copy between different formats (%d → %d) not implemented",
                a.vk_format,
                b.vk_format
            );
            return;
        }
        let be = blit(state, op);
        let regions = (&raw const (*x).regions).cast::<ImageCopy>();
        let (a3, b3) = (a.kind == 2, b.kind == 2);
        for i in 0..(*x).count as usize {
            let r = &*regions.add(i);
            let [w, h, d] = r.extent.map(|v| v as usize);
            let layers = if a3 { 1 } else { r.from.count };
            for layer in 0..layers {
                msg!(be,"copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toTexture:destinationSlice:destinationLevel:destinationOrigin:"=>(),
                    a.texture=>Id,r.from.slice(a3,layer)=>usize,r.from.level as usize=>usize,r.from.origin(a3)=>Size,
                    Size(w,h,if a3{d}else{1})=>Size,b.texture=>Id,r.to.slice(b3,layer)=>usize,r.to.level as usize=>usize,r.to.origin(b3)=>Size);
            }
        }
        N_COPY.fetch_add((*x).count as u64, Relaxed);
    }
}

unsafe fn timestamp_boundary(cb: Id) {
    unsafe {
        let event = device::ts_ev();
        let value = TS_EVENT_VALUE.fetch_add(1, Relaxed) + 1;
        msg!(cb,"encodeSignalEvent:value:"=>(),event=>Id,value=>u64);
        msg!(cb,"encodeWaitForEvent:value:"=>(),event=>Id,value=>u64);
    }
}
unsafe fn timestamp(state: Id, x: &Query) {
    unsafe {
        if x.first >= (*x.pool).count {
            return;
        }
        let s = state.cast::<Replay>();
        let q = (*s).query.cast::<Submission>();
        (*(*x.pool).tickets.add(x.first as usize)).store((*q).serial, SeqCst);
        if device::ts_ok() && !(*q).timestamps.is_null() && (*q).nts < (*q).ts_capacity {
            encode::split_for_transfer(state);
            let slot = (*q).nts;
            (*q).nts += 1;
            // Classic Apple GPU counters sample at encoder boundaries.
            // Order both ends of the scratch blit across independent pipes.
            let cb = (*s).cb;
            timestamp_boundary(cb);
            let d = msg!(class(c"MTLBlitPassDescriptor"),"blitPassDescriptor"=>Id);
            let attachments = msg!(d,"sampleBufferAttachments"=>Id);
            let a = msg!(attachments,"objectAtIndexedSubscript:"=>Id,0=>usize);
            msg!(a,"setSampleBuffer:"=>(),(*q).timestamps=>Id);
            let (start, end) = if x.stage == 1 {
                (slot as usize, usize::MAX)
            } else {
                (usize::MAX, slot as usize)
            };
            msg!(a,"setStartOfEncoderSampleIndex:"=>(),start=>usize);
            msg!(a,"setEndOfEncoderSampleIndex:"=>(),end=>usize);
            let be = msg!(cb,"blitCommandEncoderWithDescriptor:"=>Id,d=>Id);
            msg!(be,"fillBuffer:range:value:"=>(),device::ts_scratch()=>Id,Range(0,4)=>Range,0=>u8);
            msg!(be,"endEncoding"=>());
            timestamp_boundary(cb);
            pass::feo_vk_pass_query(q, x.pool.cast_mut().cast(), x.first, slot, 2);
        } else {
            pass::feo_vk_pass_query(q, x.pool.cast_mut().cast(), x.first, 0, 3);
        }
    }
}

unsafe fn query_begin(state: Id, x: &Query) {
    unsafe {
        let s = state.cast::<Replay>();
        let q = (*s).query.cast::<Submission>();
        if (*s).re.is_null() && (*s).cut != 0 {
            resume_rp(state);
        }
        if (*x.pool).kind != 0 {
            red!("query type %d not implemented", (*x.pool).kind);
            return;
        }
        if (*q).visibility.is_null() || x.first >= (*x.pool).count {
            red!("occlusion query past its pool");
            return;
        }
        (*s).active_query = x.pool.cast_mut().cast();
        (*s).query_first = x.first;
        (*(*x.pool).tickets.add(x.first as usize)).store(u64::MAX, SeqCst);
        pass::feo_vk_pass_query(q, (*s).active_query, x.first, 0, 1);
        occ_start(s);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_replay_encode(state: Id, header: *const Header) -> i32 {
    unsafe {
        let op = (*header).op;
        let s = state.cast::<Replay>();
        let command = header.add(1).cast_mut().cast::<c_void>();
        match op {
            1 | 2 => begin_pass(state, command, op == 2),
            3 => {
                if pass::feo_vk_pass_hold(state) != 0 {
                    (*s).held = 1;
                } else {
                    finish_rp(state);
                }
            }
            11 => copy_buffer(state, op, command.cast()),
            12 | 16 => encode::transfer_buffer(state, op, command),
            15 => copy_image(state, op, command.cast()),
            18 => timestamp(state, &*command.cast::<Query>()),
            19 => query_begin(state, &*command.cast::<Query>()),
            20 => {
                if !(*s).re.is_null() {
                    msg!((*s).re,"setVisibilityResultMode:offset:"=>(),0=>usize,0=>usize);
                }
            }
            21 => {
                let img = (*command.cast::<ClearImage>()).image;
                if img.is_null() || (*img).texture.is_null() {
                    red!("a cleared image was not created");
                } else {
                    encode::split_for_transfer(state);
                    feo_vk_replay_clear_ranges(state, command);
                }
            }
            23 => {
                if !dispatch(state, &*command.cast::<Dispatch>()) {
                    N_SKIP_DISPATCH.fetch_add(1, Relaxed);
                }
            }
            25 => indirect(state, command),
            26 => fill(state, op, &*command.cast::<Fill>()),
            27 => update(state, op, command.cast()),
            28 => feo_vk_resolve_image(state, command),
            29 => feo_vk_blit_image(state, command),
            32 => encode::copy_queries(state, command),
            33 => encode::clear_attachments(state, command),
            34 => encode::split_for_transfer(state),
            _ => {
                log!("[RED] unknown command %u in the command buffer", op);
                return 0;
            }
        }
        1
    }
}
