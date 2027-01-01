// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Consume validated vk_transfer plans. Simple copies go directly to blit.
//! Filtering and integer or depth variants use a short independent pass.
use super::*;

const RESOLVE: u32 = 28;
const BLIT: u32 = 29;
const TEXTURE_2D: usize = 2;
const TEXTURE_MS: usize = 4;
const SHADERS: [&CStr; 6] = [
    c"blit_float",
    c"blit_uint",
    c"blit_int",
    c"resolve_uint",
    c"resolve_int",
    c"blit_depth",
];
const TRANSFER_SOURCE: &CStr = match CStr::from_bytes_with_nul(
    concat!(
        include_str!(concat!(env!("FEO_VK_MSL"), "/transfer_msl.metal")),
        "\0"
    )
    .as_bytes(),
) {
    Ok(source) => source,
    Err(_) => panic!("invalid Vulkan transfer shader"),
};

#[repr(C)]
#[derive(Clone, Copy)]
struct Range(usize, usize);

#[repr(C)]
struct Layers {
    aspect: u32,
    level: u32,
    base: u32,
    count: u32,
}

#[repr(C)]
struct Transfer {
    src: Layers,
    dst: Layers,
    start: [i32; 3],
    end: [i32; 3],
    origin: [i32; 3],
    size: [u32; 3],
    temporary: [u32; 2],
    op: u32,
    filter: u32,
}
const FLOAT: u32 = 0;
const RESOLVE_UINT: u32 = 3;
const RESOLVE_INT: u32 = 4;
const DEPTH: u32 = 5;
const COPY: u32 = 6;
const MS_RESOLVE: u32 = 7;
const _: () = {
    assert!(size_of::<Transfer>() == 96 && offset_of!(Transfer, op) == 88);
    assert!(size_of::<Range>() == 16);
};

struct Cache {
    library: Owned,
    pipelines: Vec<((usize, u32), Owned)>,
    samplers: [Owned; 2],
    depth_write: Owned,
}
const fn empty() -> Cache {
    Cache {
        library: Owned::empty(),
        pipelines: Vec::new(),
        samplers: [Owned::empty(), Owned::empty()],
        depth_write: Owned::empty(),
    }
}
static CACHE: QueueCache<Cache> = QueueCache(UnsafeCell::new(empty()));

pub(super) unsafe fn reset() {
    unsafe { *CACHE.0.get() = empty() }
}

unsafe fn pipeline(format: usize, op: u32) -> Id {
    unsafe {
        let cache = &mut *CACHE.0.get();
        let key = (format, op);
        if let Some((_, pso)) = cache.pipelines.iter().find(|(k, _)| *k == key) {
            return pso.0;
        }
        let mut error = null_mut();
        if cache.library.0.is_null() {
            cache.library = library(TRANSFER_SOURCE, null_mut(), &mut error);
        }
        let mut pso = null_mut();
        if !cache.library.0.is_null() {
            let d = render_descriptor(cache.library.0, c"blit_vs", Some(SHADERS[op as usize]));
            if op == DEPTH {
                msg!(d.0, "setDepthAttachmentPixelFormat:" => (), format => usize);
            } else {
                msg!(color_attachment(d.0, 0), "setPixelFormat:" => (), format => usize);
            }
            pso = msg!(device(), "newRenderPipelineStateWithDescriptor:error:" => Id,
                       d.0 => Id, &mut error => *mut Id);
        }
        if pso.is_null() {
            dm_log(
                c"[dm] [vk] [RED] image transfer pipeline for format %lu: %s".as_ptr(),
                format,
                error_text(error),
            );
        } else {
            cache.pipelines.push((key, Owned(pso)));
        }
        pso
    }
}

unsafe fn sampler(linear: bool) -> Id {
    unsafe {
        let cache = &mut *CACHE.0.get();
        let filter = usize::from(linear);
        let sampler = &mut cache.samplers[filter];
        if sampler.0.is_null() {
            let d = Owned(new(c"MTLSamplerDescriptor"));
            msg!(d.0, "setMinFilter:" => (), filter => usize);
            msg!(d.0, "setMagFilter:" => (), filter => usize);
            *sampler = Owned(msg!(device(), "newSamplerStateWithDescriptor:" => Id, d.0 => Id));
        }
        sampler.0
    }
}

unsafe fn depth_write() -> Id {
    unsafe {
        let cache = &mut *CACHE.0.get();
        if cache.depth_write.0.is_null() {
            let d = Owned(new(c"MTLDepthStencilDescriptor"));
            msg!(d.0, "setDepthCompareFunction:" => (), 7 => usize);
            msg!(d.0, "setDepthWriteEnabled:" => (), true => bool);
            cache.depth_write =
                Owned(msg!(device(), "newDepthStencilStateWithDescriptor:" => Id, d.0 => Id));
        }
        cache.depth_write.0
    }
}

impl Transfer {
    unsafe fn draw(&self, state: Id, src: Id, dst: Id, sl: usize, dl: usize) {
        unsafe {
            let ms = matches!(self.op, RESOLVE_UINT | RESOLVE_INT);
            let kind = if ms { TEXTURE_MS } else { TEXTURE_2D };
            let view;
            let texture = if msg!(src, "textureType" => usize) == kind
                && msg!(src, "mipmapLevelCount" => usize) == 1
            {
                src
            } else {
                let format = msg!(src, "pixelFormat" => usize);
                view = Owned(
                    msg!(src, "newTextureViewWithPixelFormat:textureType:levels:slices:" => Id,
                    format => usize, kind => usize, Range(self.src.level as usize, 1) => Range, Range(sl, 1) => Range),
                );
                view.0
            };
            if texture.is_null() {
                if ms {
                    red_once!("integer vkCmdResolveImage source view unavailable");
                } else {
                    red_once!("vkCmdBlitImage source view unavailable");
                }
                return;
            }
            let pso = pipeline(msg!(dst, "pixelFormat" => usize), self.op);
            if pso.is_null() {
                return;
            }
            split_for_transfer(state);
            let width = msg!(texture, "width" => usize) as f32;
            let height = msg!(texture, "height" => usize) as f32;
            let uv = [
                self.start[0] as f32 / width,
                self.start[1] as f32 / height,
                self.end[0] as f32 / width,
                self.end[1] as f32 / height,
            ];
            let vp = Viewport(
                self.origin[0] as f64,
                self.origin[1] as f64,
                self.size[0] as f64,
                self.size[1] as f64,
                0.,
                1.,
            );
            let pass = pass_descriptor();
            let attachment = if self.op == DEPTH {
                msg!(pass, "depthAttachment" => Id)
            } else {
                color_attachment(pass, 0)
            };
            msg!(attachment, "setTexture:" => (), dst => Id);
            msg!(attachment, "setLevel:" => (), self.dst.level as usize => usize);
            msg!(attachment, "setSlice:" => (), dl => usize);
            msg!(attachment, "setLoadAction:" => (), 1 => usize);
            msg!(attachment, "setStoreAction:" => (), 1 => usize);
            let e = encoder(state, pass);
            msg!(e, "setRenderPipelineState:" => (), pso => Id);
            msg!(e, "setViewport:" => (), vp => Viewport);
            msg!(e, "setVertexBytes:length:atIndex:" => (), uv.as_ptr() => *const f32,
                 size_of_val(&uv) => usize, 0 => usize);
            msg!(e, "setFragmentTexture:atIndex:" => (), texture => Id, 0 => usize);
            if self.op == DEPTH {
                msg!(e, "setDepthStencilState:" => (), depth_write() => Id);
            } else if self.op == FLOAT {
                msg!(e, "setFragmentSamplerState:atIndex:" => (), sampler(self.filter == 1) => Id, 0 => usize);
            }
            msg!(e, "drawPrimitives:vertexStart:vertexCount:" => (), 4 => usize, 0 => usize, 4 => usize);
            msg!(e, "endEncoding" => ());
            N_COPY.fetch_add(1, Ordering::SeqCst);
        }
    }

    unsafe fn copy(&self, state: Id, src: Id, dst: Id, sl: usize, dl: usize, partial: bool) {
        unsafe {
            let [x, y, z] = self.start.map(|v| v as usize);
            let [dx, dy, dz] = self.origin.map(|v| v as usize);
            let [w, h, d] = self.size.map(|v| v as usize);
            let (op, mip) = if partial {
                (RESOLVE, 0)
            } else {
                (BLIT, self.src.level as usize)
            };
            msg!(blit(state, op), "copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toTexture:destinationSlice:destinationLevel:destinationOrigin:" => (),
                 src => Id, sl => usize, mip => usize, Triple(x,y,z) => Triple, Triple(w,h,d) => Triple,
                 dst => Id, dl => usize, self.dst.level as usize => usize, Triple(dx,dy,dz) => Triple);
        }
    }

    unsafe fn resolve(&self, state: Id, src: Id, dst: Id, sl: usize, dl: usize) {
        unsafe {
            let [width, height] = self.temporary;
            let partial = width != 0;
            let scratch;
            let target = if partial {
                let format = msg!(src, "pixelFormat" => usize);
                let td = msg!(class(c"MTLTextureDescriptor"), "texture2DDescriptorWithPixelFormat:width:height:mipmapped:" => Id,
                              format => usize, width as usize => usize, height as usize => usize, false => bool);
                msg!(td, "setStorageMode:" => (), 2 => usize);
                msg!(td, "setUsage:" => (), 4 => usize);
                scratch = Owned(msg!(device(), "newTextureWithDescriptor:" => Id, td => Id));
                if scratch.0.is_null() {
                    red_once!("cannot allocate partial resolve texture");
                    return;
                }
                scratch.0
            } else {
                dst
            };
            split_for_transfer(state);
            let pass = pass_descriptor();
            let color = color_attachment(pass, 0);
            msg!(color, "setTexture:" => (), src => Id);
            msg!(color, "setLevel:" => (), self.src.level as usize => usize);
            msg!(color, "setSlice:" => (), sl => usize);
            msg!(color, "setResolveTexture:" => (), target => Id);
            msg!(color, "setResolveLevel:" => (), if partial {0} else {self.dst.level as usize} => usize);
            msg!(color, "setResolveSlice:" => (), if partial {0} else {dl} => usize);
            msg!(color, "setLoadAction:" => (), 1 => usize);
            msg!(color, "setStoreAction:" => (), 3 => usize);
            msg!(encoder(state, pass), "endEncoding" => ());
            if partial {
                self.copy(state, target, dst, 0, dl, true);
            }
            N_COPY.fetch_add(1, Ordering::SeqCst);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_encode_image(state: Id, src: &Image, dst: &Image, plan: &Transfer) {
    unsafe {
        for i in 0..plan.src.count {
            let sl = plan.src.base.wrapping_add(i) as usize;
            let dl = plan.dst.base.wrapping_add(i) as usize;
            match plan.op {
                COPY => {
                    plan.copy(state, src.texture, dst.texture, sl, dl, false);
                    N_COPY.fetch_add(1, Ordering::SeqCst);
                }
                MS_RESOLVE => plan.resolve(state, src.texture, dst.texture, sl, dl),
                _ => plan.draw(state, src.texture, dst.texture, sl, dl),
            }
        }
    }
}
