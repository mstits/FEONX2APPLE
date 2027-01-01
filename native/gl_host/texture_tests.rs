// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Called by the GL hardware check in an initialized, otherwise empty context.
//! Use byte-exact expectations so a channel swap, wrong mip or reversed rows
//! is visible independently of the comparison against the pinned host.
use super::*;

fn pixels(round: u32, n: usize) -> Vec<u32> {
    (0..n)
        .map(|i| (i as u32).wrapping_mul(0x342951f7) ^ round.wrapping_mul(0x4b65e9d3))
        .collect()
}

unsafe fn transfer_round(round: u32) {
    let _pool = Pool::new();
    let w = (1 + round % 17) as i32;
    let h = (1 + round / 17) as i32;
    let mut expected = pixels(round, (w * h) as usize);
    let mut out = vec![0x1234_5678u32; expected.len()];
    let mut names = [0u32; 2];
    h_glCreateTextures(GL_TEXTURE_2D, 2, names.as_mut_ptr());
    let [src, dst] = names;
    assert_ne!(src, dst);
    assert_eq!(h_glIsTexture(src), 1);
    h_glBindTexture(GL_TEXTURE_2D, src);
    let bytes = expected.as_ptr().cast();
    match round % 4 {
        0 => h_glTexImage2D(
            GL_TEXTURE_2D,
            0,
            GL_RGBA8 as i32,
            w,
            h,
            0,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            bytes,
        ),
        1 => {
            h_glTexStorage2D(GL_TEXTURE_2D, 1, GL_RGBA8, w, h);
            h_glTextureSubImage2D(src, 0, 0, 0, w, h, GL_RGBA, GL_UNSIGNED_BYTE, bytes);
        }
        2 => h_glTextureImage2DEXT(
            src,
            GL_TEXTURE_2D,
            0,
            GL_RGBA8 as i32,
            w,
            h,
            0,
            GL_RGBA,
            GL_UNSIGNED_BYTE as u64,
            bytes,
        ),
        _ => {
            let color = 0x8d2e_9ac3u32 ^ round;
            h_glTextureStorage2D(src, 1, GL_RGBA8, w, h);
            h_glClearTexImage(src, 0, GL_RGBA, GL_UNSIGNED_BYTE, (&raw const color).cast());
            expected.fill(color);
        }
    }
    let (x, y) = ((round as i32 * 3) % w, (round as i32 * 7) % h);
    let mark = 0xf5a3_7c1au32.wrapping_add(round);
    h_glTexSubImage2D(
        GL_TEXTURE_2D,
        0,
        x,
        y,
        1,
        1,
        GL_RGBA,
        GL_UNSIGNED_BYTE,
        (&raw const mark).cast(),
    );
    expected[(x + y * w) as usize] = mark;
    let mut size = 0;
    h_glGetTexLevelParameteriv(GL_TEXTURE_2D, 0, 0x1000, &mut size);
    assert_eq!(size, w);
    h_glGetTexLevelParameteriv(GL_TEXTURE_2D, 0, 0x1001, &mut size);
    assert_eq!(size, h);
    h_glTextureStorage2D(dst, 1, GL_RGBA8, w, h);
    let mut frames = [0u32; 2];
    h_glCreateFramebuffers(2, frames.as_mut_ptr());
    for (f, t) in frames.into_iter().zip(names) {
        h_glNamedFramebufferTexture(f, GL_COLOR_ATTACHMENT0, t, 0);
        assert_eq!(
            h_glCheckNamedFramebufferStatus(f, GL_FRAMEBUFFER),
            GL_FRAMEBUFFER_COMPLETE
        );
    }
    h_glBindFramebuffer(GL_READ_FRAMEBUFFER, frames[0]);
    h_glBindFramebuffer(GL_DRAW_FRAMEBUFFER, frames[1]);
    h_glBindTexture(GL_TEXTURE_2D, dst);
    match (round / 4) % 3 {
        0 => h_glCopyImageSubData(
            src,
            GL_TEXTURE_2D,
            0,
            0,
            0,
            0,
            dst,
            GL_TEXTURE_2D,
            0,
            0,
            0,
            0,
            w.into(),
            h.into(),
            1,
        ),
        1 => h_glBlitFramebuffer(
            0,
            0,
            w,
            h,
            0,
            0,
            w,
            h,
            GL_COLOR_BUFFER_BIT as u64,
            GL_NEAREST as u64,
        ),
        _ => h_glCopyTexSubImage2D(GL_TEXTURE_2D, 0, 0, 0, 0, 0, w, h),
    }
    let t = tex_of(src);
    let mut sampler = 0;
    h_glGenSamplers(1, &mut sampler);
    h_glBindSampler(0, sampler);
    h_glSamplerParameteri(
        sampler,
        GL_TEXTURE_MIN_FILTER,
        if round & 1 == 0 {
            GL_NEAREST
        } else {
            GL_LINEAR
        } as i32,
    );
    h_glSamplerParameterf(sampler, GL_TEXTURE_LOD_BIAS, (round % 9) as f32 - 4.);
    h_glSamplerParameteri(
        sampler,
        GL_TEXTURE_WRAP_S,
        [GL_REPEAT, GL_CLAMP_TO_EDGE, GL_MIRRORED_REPEAT][(round % 3) as usize] as i32,
    );
    let sm = tex_sampler(t, so_of(sampler));
    assert!(!sm.is_null());
    assert_eq!(sm, tex_sampler(t, so_of(sampler)));
    let own = tex_sampler(t, null_mut());
    assert!(!own.is_null());
    assert_eq!(own, tex_sampler(t, null_mut()));
    h_glDeleteSamplers(1, &sampler);
    assert_eq!(h_glIsSampler(sampler), 0);

    if round & 1 == 0 {
        h_glGetTexImage(
            GL_TEXTURE_2D,
            0,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            out.as_mut_ptr().cast(),
        );
    } else {
        h_glBindFramebuffer(GL_READ_FRAMEBUFFER, frames[1]);
        h_glReadPixels(
            0,
            0,
            w,
            h,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            out.as_mut_ptr().cast(),
        );
    }
    assert_eq!(h_glGetError(), GL_NO_ERROR, "texture transfer {round}");
    assert_eq!(out, expected, "texture transfer {round} ({w}x{h})");
    if round & 2 == 0 {
        h_glDeleteTextures(2, names.as_ptr());
        h_glDeleteFramebuffers(2, frames.as_ptr());
    } else {
        h_glDeleteFramebuffers(2, frames.as_ptr());
        h_glDeleteTextures(2, names.as_ptr());
    }
    assert_eq!(h_glIsTexture(src) | h_glIsTexture(dst), 0);
    assert_eq!(
        h_glIsFramebuffer(frames[0]) | h_glIsFramebuffer(frames[1]),
        0
    );
}

unsafe fn compressed_and_volume() {
    let mut names = [0; 3];
    h_glGenTextures(3, names.as_mut_ptr());
    let [bc, volume, dst] = names;
    if send!(g_dev,c"supportsBCTextureCompression";bool) {
        let blocks = pixels(100, 24);
        h_glBindTexture(GL_TEXTURE_2D, bc);
        h_glCompressedTexImage2D(
            GL_TEXTURE_2D,
            0,
            GL_COMPRESSED_RGBA_S3TC_DXT5,
            8,
            12,
            0,
            96,
            blocks.as_ptr().cast(),
        );
        let mut out = [0u32; 24];
        h_glGetCompressedTexImage(GL_TEXTURE_2D, 0, out.as_mut_ptr().cast());
        assert_eq!(out.as_slice(), blocks);

        // DXT1 with a red RGB565 endpoint and sixteen zero selectors exercises
        // the compute pipeline, including its level and region parameters.
        let red = [0x00u8, 0xf8, 0, 0, 0, 0, 0, 0];
        h_glCompressedTexImage2D(
            GL_TEXTURE_2D,
            0,
            0x83f1, // GL_COMPRESSED_RGBA_S3TC_DXT1
            4,
            4,
            0,
            8,
            red.as_ptr().cast(),
        );
        let mut decoded = [[0u8; 4]; 16];
        h_glGetTexImage(
            GL_TEXTURE_2D,
            0,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            decoded.as_mut_ptr().cast(),
        );
        assert_eq!(decoded, [[255, 0, 0, 255]; 16]);
    }
    h_glBindTexture(GL_TEXTURE_3D, volume);
    let planes = pixels(200, 3 * 5 * 7);
    h_glTexImage3D(
        GL_TEXTURE_3D,
        0,
        GL_RGBA8 as i32,
        5,
        7,
        3,
        0,
        GL_RGBA,
        GL_UNSIGNED_BYTE as u64,
        planes.as_ptr().cast(),
    );
    h_glBindTexture(GL_TEXTURE_2D, dst);
    h_glTexStorage2D(GL_TEXTURE_2D, 1, GL_RGBA8, 5, 7);
    for z in 0..3 {
        h_glCopyImageSubData(
            volume,
            GL_TEXTURE_3D,
            0,
            0,
            0,
            z,
            dst,
            GL_TEXTURE_2D,
            0,
            0,
            0,
            0,
            5,
            7,
            1,
        );
        let mut out = [0u32; 35];
        h_glGetTexImage(
            GL_TEXTURE_2D,
            0,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            out.as_mut_ptr().cast(),
        );
        let start = z as usize * 35;
        assert_eq!(out, planes[start..start + 35]);
    }
    h_glDeleteTextures(3, names.as_ptr());
    assert_eq!(h_glGetError(), GL_NO_ERROR);
}

unsafe fn mipmap_and_swizzle() {
    let mut t = 0;
    h_glGenTextures(1, &mut t);
    h_glBindTexture(GL_TEXTURE_2D, t);
    let constant = [0xff1c_38e2u32; 64];
    h_glTexImage2D(
        GL_TEXTURE_2D,
        0,
        GL_RGBA8 as i32,
        8,
        8,
        0,
        GL_RGBA,
        GL_UNSIGNED_BYTE,
        constant.as_ptr().cast(),
    );
    h_glGenerateTextureMipmap(t);
    let mut one = 0u32;
    h_glGetTexImage(
        GL_TEXTURE_2D,
        3,
        GL_RGBA,
        GL_UNSIGNED_BYTE,
        (&raw mut one).cast(),
    );
    assert_eq!(one, constant[0]);
    let bgra = pixels(999, 64);
    h_glTexImage2D(
        GL_TEXTURE_2D,
        0,
        GL_RGBA8 as i32,
        8,
        8,
        0,
        GL_BGRA,
        GL_UNSIGNED_BYTE,
        bgra.as_ptr().cast(),
    );
    let mut out = [0u32; 64];
    h_glGetTexImage(
        GL_TEXTURE_2D,
        0,
        GL_RGBA,
        GL_UNSIGNED_BYTE,
        out.as_mut_ptr().cast(),
    );
    for (&src, dst) in bgra.iter().zip(out) {
        let [b, g, r, a] = src.to_ne_bytes();
        assert_eq!(dst.to_ne_bytes(), [r, g, b, a]);
    }
    h_glDeleteTextures(1, &t);
    assert_eq!(h_glGetError(), GL_NO_ERROR);
}

// Consume an outstanding GPU pack write as an unpack source before the next
// frame. The CPU-side converter must wait for the right serial even when the
// pointer is a nonzero offset. Round-trip through a private renderbuffer too.
unsafe fn pixel_buffer_round(round: u32) {
    let _pool = Pool::new();
    let w = (round % 19 + 1) as i32;
    let h = (round / 19 + 1) as i32;
    let padding = (round as usize % 8 + 1) * 4;
    let n = (w * h) as usize;
    let expected = pixels(round + 300, n);
    let mut textures = [0; 2];
    h_glCreateTextures(GL_TEXTURE_2D, 2, textures.as_mut_ptr());
    let [source, texture] = textures;
    h_glBindTexture(GL_TEXTURE_2D, source);
    h_glTexImage2D(
        GL_TEXTURE_2D,
        0,
        GL_RGBA8 as i32,
        w,
        h,
        0,
        GL_RGBA,
        GL_UNSIGNED_BYTE,
        expected.as_ptr().cast(),
    );

    let mut pbo = 0;
    let mut guarded = vec![0x1cb3c502u32; n + padding + 1];
    let len = (guarded.len() * 4) as isize;
    let offset = ptr::without_provenance_mut::<c_void>(padding * 4);
    h_glGenBuffers(1, &mut pbo);
    h_glBindBuffer(GL_PIXEL_PACK_BUFFER, pbo);
    h_glBufferData(GL_PIXEL_PACK_BUFFER, len, guarded.as_ptr().cast(), 0x88e1); // GL_STREAM_READ
    h_glGetTexImage(GL_TEXTURE_2D, 0, GL_RGBA, GL_UNSIGNED_BYTE, offset);
    h_glBindBuffer(GL_PIXEL_PACK_BUFFER, 0);
    h_glBindTexture(GL_TEXTURE_2D, texture);
    h_glTexStorage2D(GL_TEXTURE_2D, 1, GL_RGBA8, w, h);
    h_glBindBuffer(GL_PIXEL_UNPACK_BUFFER, pbo);
    h_glTexSubImage2D(
        GL_TEXTURE_2D,
        0,
        0,
        0,
        w,
        h,
        GL_RGBA,
        GL_UNSIGNED_BYTE,
        offset,
    );
    h_glGetBufferSubData(GL_PIXEL_UNPACK_BUFFER, 0, len, guarded.as_mut_ptr().cast());
    assert!(guarded[..padding].iter().all(|&v| v == 0x1cb3c502));
    assert_eq!(guarded[padding + n], 0x1cb3c502);
    assert_eq!(&guarded[padding..padding + n], expected);
    h_glDeleteBuffers(1, &pbo);

    let mut rb = 0;
    let mut fb = 0;
    h_glGenRenderbuffers(1, &mut rb);
    h_glBindRenderbuffer(GL_RENDERBUFFER, rb);
    h_glRenderbufferStorage(GL_RENDERBUFFER, GL_RGBA8, w, h);
    let mut width = 0;
    h_glGetRenderbufferParameteriv(GL_RENDERBUFFER, GL_RENDERBUFFER_WIDTH, &mut width);
    assert_eq!(width, w);
    h_glGenFramebuffers(1, &mut fb);
    h_glBindFramebuffer(GL_FRAMEBUFFER, fb);
    h_glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, rb);
    assert_eq!(
        h_glCheckFramebufferStatus(GL_FRAMEBUFFER),
        GL_FRAMEBUFFER_COMPLETE
    );
    h_glCopyImageSubData(
        texture,
        GL_TEXTURE_2D,
        0,
        0,
        0,
        0,
        rb,
        GL_RENDERBUFFER,
        0,
        0,
        0,
        0,
        w.into(),
        h.into(),
        1,
    );
    let mut out = vec![0u32; n];
    h_glReadPixels(
        0,
        0,
        w,
        h,
        GL_RGBA,
        GL_UNSIGNED_BYTE,
        out.as_mut_ptr().cast(),
    );
    assert_eq!(out, expected, "pixel-buffer and renderbuffer round {round}");
    h_glDeleteRenderbuffers(1, &rb);
    h_glDeleteFramebuffers(1, &fb);
    h_glDeleteTextures(2, textures.as_ptr());
    assert_eq!(h_glGetError(), GL_NO_ERROR);
}

// Force the transient-buffer path with private, swizzled array textures.
// A nonzero source offset also checks the Metal buffer-to-texture ABI.
// Use a separate pair of byte views to exercise storage replacement.
unsafe fn private_arrays(queue: Id) {
    for i in 0..256usize {
        let _pool = Pool::new();
        let w = 1 + i % 17;
        let h = 1 + i / 17;
        let mut t: tex_t = zeroed();
        tex_init_params(&mut t, GL_TEXTURE_2D_ARRAY);
        t.w = w as u32;
        t.h = h as u32;
        t.fmt = F_RGBA8;
        t.sp.lodbias = (i % 20) as f32 - 10.;
        let state = tex_sampler(&mut t, null_mut());
        assert!(!state.is_null());
        assert_eq!(tex_sampler(&mut t, null_mut()), state);
        take(&raw mut t.smp, null_mut());
        if i % 2 == 1 {
            t.swz = [
                GL_BLUE as i32,
                GL_GREEN as i32,
                GL_RED as i32,
                GL_ALPHA as i32,
            ];
        }
        let channels = tex_swz(&t);
        let plan = feo_gl_texture_desc {
            r#type: MTLTextureType2DArray as u32,
            height: t.h,
            depth: 1,
            layers: 2,
            levels: 1,
            usage: MTLTextureUsageShaderRead as u32,
            is_private: 1,
            swizzled: (i % 2) as i32,
            channels,
        };
        assert_eq!(tex_allocate(&mut t, &plan, 0), 1);
        assert_eq!(send!(t.tex,c"swizzle";u32), channels);
        let pitch = w * 4;
        let bytes = pitch * h;
        let len = (bytes + 256).next_multiple_of(256);
        let src = Owned(send!(g_dev,c"newBufferWithLength:options:",usize=>len,usize=>0;Id));
        let dst = Owned(send!(g_dev,c"newBufferWithLength:options:",usize=>len,usize=>0;Id));
        let source = send!(src.0,c"contents";*mut u8);
        let output = send!(dst.0,c"contents";*mut u8);
        assert!(!source.is_null() && !output.is_null());
        for j in 0..bytes {
            source.add(j + 256).write((i + j * 23) as u8);
        }
        let cb = send!(queue,c"commandBuffer";Id);
        let b = send!(cb,c"blitCommandEncoder";Id);
        let view = TextureView::at(t.tex, i % 2, 0, 0, 0, 0);
        view.upload(
            b,
            plane(w, h),
            BufferView {
                buffer: src.0,
                offset: 256,
                pitch,
                bytes,
            },
        );
        view.read(
            b,
            plane(w, h),
            BufferView {
                buffer: dst.0,
                offset: 0,
                pitch,
                bytes,
            },
        );
        send!(b,c"endEncoding";());
        send!(cb,c"commit";());
        send!(cb,c"waitUntilCompleted";());
        assert_eq!(send!(cb,c"status";usize), MTLCommandBufferStatusCompleted);
        assert_eq!(
            std::slice::from_raw_parts(output, bytes),
            std::slice::from_raw_parts(source.add(256), bytes)
        );
        take(&raw mut t.tex, null_mut());
        // The local buffer keeps no reference after the second view is dropped.
        let mut buf: buf_t = zeroed();
        buf.size = len;
        buf.mb = src.0;
        t.target = GL_TEXTURE_BUFFER;
        t.buffer = &raw mut buf;
        t.fmt = F_RGBA32F;
        let first = texture_buffer(&mut t);
        assert!(!first.is_null());
        assert_eq!(send!(first,c"width";usize), len / 16);
        assert_eq!(send!(first,c"buffer";Id), src.0);
        buf.mb = dst.0;
        let second = texture_buffer(&mut t);
        assert_eq!(send!(second,c"buffer";Id), dst.0);
        take(&raw mut t.tex, null_mut());
    }
}

pub(super) unsafe fn run() {
    let _pool = Pool::new();
    assert!(!g_dev.is_null());
    h_glActiveTexture(GL_TEXTURE0);
    for i in 0..256 {
        transfer_round(i);
        pixel_buffer_round(i);
    }
    mipmap_and_swizzle();
    compressed_and_volume();
    private_arrays(g_q);
}
