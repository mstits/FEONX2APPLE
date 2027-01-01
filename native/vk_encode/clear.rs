// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! A whole attachment can be cleared on load. Otherwise draw the host's clear
//! triangle in an independent pass for each selected layer, so guest graphics
//! state and the current occlusion query do not affect the clear.
use super::*;

const COLOR: u32 = 1;
const DEPTH: u32 = 2;
const STENCIL: u32 = 4;
const INTEGER: u8 = 1;
const TEXTURE_3D: usize = 7;
const ALWAYS: usize = 7;
const REPLACE: usize = 2;

#[repr(C)]
struct ClearCommand {
    count: u32,
    rects: u32,
}

#[repr(C)]
struct Attachment {
    aspect: u32,
    index: u32,
    // VkClearValue. Only fields of the active union member can be read.
    values: [MaybeUninit<u32>; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Rect {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

#[repr(C)]
struct ClearRect {
    area: Rect,
    first: u32,
    count: u32,
}

impl ClearRect {
    fn selects(&self, layer: u32) -> bool {
        layer >= self.first && layer - self.first < self.count
    }
}

#[repr(C)]
struct ClearColor([f64; 4]);

#[repr(C)]
#[derive(Clone, Copy)]
struct Scissor([usize; 4]);

const _: () = {
    assert!(size_of::<Attachment>() == 24 && size_of::<ClearRect>() == 24);
    assert!(size_of::<ClearColor>() == 32 && size_of::<Scissor>() == 32);
};

unsafe extern "C" {
    fn feo_vk_fmt_is_signed_int(format: *const c_void) -> i32;
    fn feo_vk_fmt_clear_color(format: *const Format, values: *const [u32; 4]) -> ClearColor;
    fn feo_vk_pass_clip(rect: Rect, width: u32, height: u32, out: *mut Scissor) -> i32;
}

#[derive(PartialEq)]
struct Key {
    color: usize,
    depth: usize,
    stencil: usize,
    samples: usize,
    kind: usize,
}

struct Cache {
    library: Owned,
    pipelines: Vec<(Key, Owned)>,
    failed: bool,
    states: [Owned; 4],
}

const fn empty() -> Cache {
    Cache {
        library: Owned::empty(),
        pipelines: Vec::new(),
        failed: false,
        states: [const { Owned::empty() }; 4],
    }
}
static CACHE: QueueCache<Cache> = QueueCache(UnsafeCell::new(empty()));

pub(super) unsafe fn reset() {
    unsafe { *CACHE.0.get() = empty() }
}

unsafe fn texture(attachment: Id) -> Id {
    unsafe { msg!(attachment, "texture" => Id) }
}

unsafe fn pipeline(pass: Id, format: *const Format) -> Id {
    unsafe {
        let color = texture(color_attachment(pass, 0));
        let depth = texture(msg!(pass, "depthAttachment" => Id));
        let stencil = texture(msg!(pass, "stencilAttachment" => Id));
        let target = if !color.is_null() {
            color
        } else if !depth.is_null() {
            depth
        } else {
            stencil
        };
        let kind = if !format.is_null() && (*format).kind == INTEGER {
            1 + usize::from(feo_vk_fmt_is_signed_int(format.cast()) != 0)
        } else {
            0
        };
        let key = Key {
            color: msg!(color, "pixelFormat" => usize),
            depth: msg!(depth, "pixelFormat" => usize),
            stencil: msg!(stencil, "pixelFormat" => usize),
            samples: msg!(target, "sampleCount" => usize),
            kind,
        };
        let cache = &mut *CACHE.0.get();
        if let Some((_, state)) = cache.pipelines.iter().find(|(k, _)| *k == key) {
            return state.0;
        }
        if cache.failed {
            return null_mut();
        }
        let mut error = null_mut();
        if cache.library.0.is_null() {
            let lib = host_msl_lib(device(), null_mut(), c"clear".as_ptr(), &mut error);
            if lib.is_null() {
                cache.failed = true;
                dm_log(
                    c"[dm] [vk] [RED] attachment clear shaders: %s".as_ptr(),
                    error_text(error),
                );
                return null_mut();
            }
            cache.library = Owned(retain(lib));
        }
        let fragment = (!color.is_null())
            .then_some([c"clr_fs_0_float", c"clr_fs_0_uint", c"clr_fs_0_int"][kind]);
        let d = render_descriptor(cache.library.0, c"clr_vs", fragment);
        if !color.is_null() {
            msg!(color_attachment(d.0, 0), "setPixelFormat:" => (), key.color => usize);
        }
        msg!(d.0, "setDepthAttachmentPixelFormat:" => (), key.depth => usize);
        msg!(d.0, "setStencilAttachmentPixelFormat:" => (), key.stencil => usize);
        msg!(d.0, "setRasterSampleCount:" => (), key.samples => usize);
        let state = msg!(device(), "newRenderPipelineStateWithDescriptor:error:" => Id,
                         d.0 => Id, &mut error => *mut Id);
        if state.is_null() {
            dm_log(
                c"[dm] [vk] [RED] attachment clear pipeline (%u/%u/%u, %u samples): %s".as_ptr(),
                key.color as u32,
                key.depth as u32,
                key.stencil as u32,
                key.samples as u32,
                error_text(error),
            );
        } else {
            cache.pipelines.push((key, Owned(state)));
        }
        state
    }
}

unsafe fn depth_stencil(depth: bool, stencil: bool) -> Id {
    unsafe {
        let cache = &mut *CACHE.0.get();
        let state = &mut cache.states[2 * usize::from(depth) + usize::from(stencil)];
        if state.0.is_null() {
            let d = Owned(new(c"MTLDepthStencilDescriptor"));
            msg!(d.0, "setDepthCompareFunction:" => (), ALWAYS => usize);
            msg!(d.0, "setDepthWriteEnabled:" => (), depth => bool);
            if stencil {
                let st = Owned(new(c"MTLStencilDescriptor"));
                msg!(st.0, "setStencilCompareFunction:" => (), ALWAYS => usize);
                msg!(st.0, "setDepthStencilPassOperation:" => (), REPLACE => usize);
                msg!(st.0, "setWriteMask:" => (), 0xff => u32);
                msg!(d.0, "setFrontFaceStencil:" => (), st.0 => Id);
                msg!(d.0, "setBackFaceStencil:" => (), st.0 => Id);
            }
            *state = Owned(msg!(device(), "newDepthStencilStateWithDescriptor:" => Id, d.0 => Id));
        }
        state.0
    }
}

unsafe fn bind_layer(dst: Id, src: Id, layer: u32) {
    unsafe {
        let view = texture(src);
        msg!(dst, "setTexture:" => (), view => Id);
        msg!(dst, "setLevel:" => (), msg!(src, "level" => usize) => usize);
        if msg!(view, "textureType" => usize) == TEXTURE_3D {
            let plane = msg!(src, "depthPlane" => usize) + layer as usize;
            msg!(dst, "setDepthPlane:" => (), plane => usize);
        } else {
            let slice = msg!(src, "slice" => usize) + layer as usize;
            msg!(dst, "setSlice:" => (), slice => usize);
        }
        msg!(dst, "setLoadAction:" => (), 1 => usize);
        msg!(dst, "setStoreAction:" => (), 1 => usize);
    }
}

unsafe fn dimensions(attachment: Id) -> (u32, u32) {
    unsafe {
        let view = texture(attachment);
        let level = msg!(attachment, "level" => usize) as u32;
        let dim = |x: usize| x.checked_shr(level).unwrap_or(0).max(1) as u32;
        (
            dim(msg!(view, "width" => usize)),
            dim(msg!(view, "height" => usize)),
        )
    }
}

unsafe fn covers(attachment: Id, rects: &[ClearRect]) -> bool {
    unsafe {
        if texture(attachment).is_null() {
            return true;
        }
        let (width, height) = dimensions(attachment);
        rects.iter().any(|r| {
            r.first == 0
                && r.count == 1
                && r.area.x == 0
                && r.area.y == 0
                && r.area.width == width
                && r.area.height == height
        })
    }
}

impl Attachment {
    unsafe fn draw(&self, state: Id, rects: &[ClearRect]) {
        unsafe {
            let s = state.cast::<Replay>();
            let pass = (*s).rpd;
            let depth_at = msg!(pass, "depthAttachment" => Id);
            let stencil_at = msg!(pass, "stencilAttachment" => Id);
            let color = self.aspect == COLOR;
            let depth = self.aspect & DEPTH != 0 && !texture(depth_at).is_null();
            let stencil = self.aspect & STENCIL != 0 && !texture(stencil_at).is_null();
            let at = if color {
                color_attachment(pass, self.index as usize)
            } else if depth {
                depth_at
            } else if stencil {
                stencil_at
            } else {
                return;
            };
            if texture(at).is_null() {
                return;
            }
            let format = if color {
                (*s).formats[self.index as usize].cast_const().cast()
            } else {
                std::ptr::null()
            };
            let z = if depth {
                f32::from_bits(self.values[0].assume_init())
            } else {
                0.0
            };
            let (w, h) = dimensions(at);
            for layer in 0..(*s).layers {
                if !rects.iter().any(|r| r.selects(layer)) {
                    continue;
                }
                let d = pass_descriptor();
                if color {
                    bind_layer(color_attachment(d, 0), at, layer);
                } else {
                    // Bind both existing planes, preserving the one not written.
                    if !texture(depth_at).is_null() {
                        bind_layer(msg!(d, "depthAttachment" => Id), depth_at, layer);
                    }
                    if !texture(stencil_at).is_null() {
                        bind_layer(msg!(d, "stencilAttachment" => Id), stencil_at, layer);
                    }
                }
                let pso = pipeline(d, format);
                if pso.is_null() {
                    return;
                }
                let e = encoder(state, d);
                msg!(e, "setRenderPipelineState:" => (), pso => Id);
                msg!(e, "setDepthStencilState:" => (), depth_stencil(depth, stencil) => Id);
                msg!(e, "setVertexBytes:length:atIndex:" => (), &z => *const f32, 4 => usize, 0 => usize);
                if color {
                    // Preserve all four channels, including unsigned high bits.
                    msg!(e, "setFragmentBytes:length:atIndex:" => (),
                         self.values.as_ptr() => *const MaybeUninit<u32>, 16 => usize, 0 => usize);
                }
                if stencil {
                    msg!(e, "setStencilReferenceValue:" => (), self.values[1].assume_init() => u32);
                }
                let viewport = Viewport(0., 0., w as f64, h as f64, 0., 1.);
                msg!(e, "setViewport:" => (), viewport => Viewport);
                msg!(e, "setCullMode:" => (), 0 => usize);
                for r in rects.iter().filter(|r| r.selects(layer)) {
                    let mut scissor = Scissor([0; 4]);
                    if feo_vk_pass_clip(r.area, w, h, &mut scissor) != 0 {
                        msg!(e, "setScissorRect:" => (), scissor => Scissor);
                        msg!(e, "drawPrimitives:vertexStart:vertexCount:" => (), 3 => usize, 0 => usize, 3 => usize);
                    }
                }
                msg!(e, "endEncoding" => ());
            }
        }
    }

    unsafe fn load(&self, s: *const Replay) {
        unsafe {
            let d = (*s).rpd;
            if self.aspect == COLOR {
                let index = self.index as usize;
                let color = color_attachment(d, index);
                if !texture(color).is_null() {
                    let clear = feo_vk_fmt_clear_color(
                        (*s).formats[index].cast_const().cast(),
                        self.values.as_ptr().cast(),
                    );
                    msg!(color, "setLoadAction:" => (), 2 => usize);
                    msg!(color, "setClearColor:" => (), clear => ClearColor);
                }
            }
            if self.aspect & DEPTH != 0 {
                let at = msg!(d, "depthAttachment" => Id);
                let depth = f32::from_bits(self.values[0].assume_init());
                msg!(at, "setLoadAction:" => (), 2 => usize);
                msg!(at, "setClearDepth:" => (), depth as f64 => f64);
            }
            if self.aspect & STENCIL != 0 {
                let at = msg!(d, "stencilAttachment" => Id);
                msg!(at, "setLoadAction:" => (), 2 => usize);
                msg!(at, "setClearStencil:" => (), self.values[1].assume_init() => u32);
            }
        }
    }
}

pub(crate) unsafe fn clear_attachment_rects(state: Id, a: Id, rects: Id, count: u32) {
    unsafe {
        let attachment = &*a.cast::<Attachment>();
        if count != 0 {
            attachment.draw(
                state,
                std::slice::from_raw_parts(rects.cast(), count as usize),
            );
        }
    }
}

pub(crate) unsafe fn clear_attachments(state: Id, command: Id) {
    unsafe {
        let s = state.cast::<Replay>();
        let d = (*s).rpd;
        if ((*s).re.is_null() && (*s).cut == 0) || d.is_null() {
            red_once!("vkCmdClearAttachments outside a render pass");
            return;
        }
        let x = command.cast::<ClearCommand>();
        let n = (*x).count as usize;
        let nr = (*x).rects as usize;
        if n == 0 || nr == 0 {
            return;
        }
        let first = x.add(1).cast::<Attachment>();
        let attachments = std::slice::from_raw_parts(first, n);
        let rects = std::slice::from_raw_parts(first.add(n).cast::<ClearRect>(), nr);
        let mut whole = (*s).layers == 1 && msg!(d, "renderTargetArrayLength" => usize) <= 1;
        for a in attachments {
            if a.aspect == COLOR {
                if a.index >= 8 {
                    red_once!("vkCmdClearAttachments color attachment exceeds the host limit");
                    return;
                }
                whole &= covers(color_attachment(d, a.index as usize), rects);
            }
            if a.aspect & DEPTH != 0 {
                whole &= covers(msg!(d, "depthAttachment" => Id), rects);
            }
            if a.aspect & STENCIL != 0 {
                whole &= covers(msg!(d, "stencilAttachment" => Id), rects);
            }
        }
        if !(*s).re.is_null() {
            end_rp(state, 0);
        }
        load_rp(state);
        for a in attachments {
            if whole {
                a.load(s);
            } else {
                a.draw(state, rects);
            }
        }
        reopen_rp(state);
    }
}
