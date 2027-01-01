// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// Included only by the isolated renderer harness. Its active GLES 1.x
// context owns a 64x64 offscreen window and the real Metal shader library.

fn rgba(seed: u32) -> [u8; 4] {
    [
        seed as u8,
        seed.wrapping_mul(37) as u8,
        seed.wrapping_mul(127) as u8,
        255 - seed as u8,
    ]
}
fn srgb(byte: u8) -> u8 {
    let linear = f64::from(byte) / 255.;
    let encoded = if linear <= 0.0031308 {
        12.92 * linear
    } else {
        1.055 * linear.powf(1. / 2.4) - 0.055
    };
    (encoded * 255.).round() as u8
}
unsafe fn read_window() -> Vec<[u8; 4]> {
    let mut image = vec![[0; 4]; 64 * 64];
    h_glReadPixels(
        0,
        0,
        64,
        64,
        GL_RGBA,
        GL_UNSIGNED_BYTE,
        image.as_mut_ptr().cast(),
    );
    assert_eq!(h_glGetError(), GL_NO_ERROR);
    image
}

unsafe fn test_masked_clears() {
    let initial = [31u8, 79, 123, 233];
    let [r, g, b, a] = initial.map(|x| f32::from(x) / 255.);
    h_glClearColor(r, g, b, a);
    h_glClear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT | GL_STENCIL_BUFFER_BIT);
    h_glEnable(GL_SCISSOR_TEST);
    let mut expected = vec![initial; 64 * 64];
    for tile in 0..256u32 {
        let x = (tile % 16 * 4) as i32;
        let y = (tile / 16 * 4) as i32;
        let w = (tile / 16 % 4 + 1) as i32;
        let h = (tile / 64 + 1) as i32;
        let mask = tile % 16;
        let encode = (tile / 16) % 2 == 1;
        if encode {
            h_glEnable(GL_FRAMEBUFFER_SRGB)
        } else {
            h_glDisable(GL_FRAMEBUFFER_SRGB)
        }
        h_glScissor(x, y, w, h);
        h_glColorMask(mask & 1, mask >> 1 & 1, mask >> 2 & 1, mask >> 3 & 1);
        let color = rgba(tile);
        let v = color.map(|byte| f32::from(byte) / 255.);
        h_glClearBufferfv(GL_COLOR, 0, v.as_ptr());
        for dy in 0..h {
            for dx in 0..w {
                let p = &mut expected[((y + dy) * 64 + x + dx) as usize];
                for (i, &byte) in color.iter().enumerate() {
                    if mask & (1 << i) != 0 {
                        p[i] = if encode && i < 3 { srgb(byte) } else { byte }
                    }
                }
            }
        }
    }
    h_glDisable(GL_FRAMEBUFFER_SRGB);
    h_glDisable(GL_SCISSOR_TEST);
    h_glColorMask(1, 1, 1, 1);
    let image = read_window();
    for (i, (actual, expected)) in image.iter().zip(&expected).enumerate() {
        // Metal's float-to-sRGB rounding may differ by one code point.
        for (a, b) in actual.iter().zip(expected) {
            assert!(
                a.abs_diff(*b) <= 1,
                "masked clear at {},{} was {actual:?}, expected {expected:?}",
                i % 64,
                i / 64
            );
        }
    }
}

unsafe fn test_draw_queries() {
    // End-to-end vertex fetch, index conversion, rasterization and visibility.
    let mut queries = [0; 5];
    h_glGenQueries(5, queries.as_mut_ptr());
    assert!(queries.iter().all(|n| *n > 0));
    h_glClearColor(0., 0., 0., 0.);
    h_glClear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT | GL_STENCIL_BUFFER_BIT);
    h_glEnable(GL_SCISSOR_TEST);
    h_glScissor(0, 0, 32, 32);
    h_glBeginQuery(GL_SAMPLES_PASSED, queries[0]);
    h_glClear(GL_COLOR_BUFFER_BIT);
    h_glEndQuery(GL_SAMPLES_PASSED);
    let mut count = -1i64;
    h_glGetQueryObjecti64v(queries[0], GL_QUERY_RESULT, &mut count);
    assert_eq!(
        count, 0,
        "internal clear geometry contributed visible samples"
    );

    let vertices = [[-1f32, -1.], [3., -1.], [-1., 3.]];
    let indices8 = [0u8, 1, 2];
    let indices16 = [0u16, 1, 2];
    let indices32 = [0u32, 1, 2];
    h_glVertexPointer(2, GL_FLOAT, 0, vertices.as_ptr().cast());
    h_glEnableClientState(GL_VERTEX_ARRAY);
    h_glEnable(GL_DEPTH_TEST);
    h_glDepthFunc(0x207); // GL_ALWAYS
    h_glEnable(GL_STENCIL_TEST);
    h_glStencilFunc(0x207, 13, 255);
    h_glStencilOp(GL_KEEP, GL_KEEP, GL_REPLACE);
    h_glBlendFunc(GL_ONE, GL_ZERO);
    h_glBeginQuery(GL_SAMPLES_PASSED, queries[1]);
    h_glBeginQuery(GL_ANY_SAMPLES_PASSED, queries[2]);
    h_glBeginQuery(GL_ANY_SAMPLES_PASSED_CONSERVATIVE, queries[3]);
    let draws = g_n_draw.load(Ordering::Relaxed);
    for tile in 0..256u32 {
        let [r, g, b, a] = rgba(tile).map(u32::from);
        h_glColor4ub(r, g, b, a);
        h_glScissor((tile % 16 * 4) as i32, (tile / 16 * 4) as i32, 4, 4);
        if tile % 32 == 16 {
            // Exercise visibility accumulation on both sides of a masked clear.
            h_glClear(GL_COLOR_BUFFER_BIT);
        }
        if tile % 2 == 0 {
            h_glEnable(GL_BLEND)
        } else {
            h_glDisable(GL_BLEND)
        }
        match tile % 8 {
            0 => h_glDrawArrays(GL_TRIANGLES, 0, 3),
            1 => h_glDrawArraysInstanced(GL_TRIANGLES, 0, 3, 2),
            2 => h_glDrawElements(GL_TRIANGLES, 3, GL_UNSIGNED_BYTE, indices8.as_ptr().cast()),
            3 => h_glDrawRangeElements(
                GL_TRIANGLES,
                0,
                2,
                3,
                GL_UNSIGNED_SHORT,
                indices16.as_ptr().cast(),
            ),
            4 => h_glDrawRangeElementsBaseVertex(
                GL_TRIANGLES,
                0,
                2,
                3,
                GL_UNSIGNED_INT,
                indices32.as_ptr().cast(),
                0,
            ),
            5 => h_glDrawElementsBaseVertex(
                GL_TRIANGLES,
                3,
                GL_UNSIGNED_BYTE,
                indices8.as_ptr().cast(),
                0,
            ),
            6 => h_glDrawElementsInstanced(
                GL_TRIANGLES,
                3,
                GL_UNSIGNED_SHORT,
                indices16.as_ptr().cast(),
                2,
            ),
            _ => h_glDrawElementsInstancedBaseVertex(
                GL_TRIANGLES,
                3,
                GL_UNSIGNED_INT,
                indices32.as_ptr().cast(),
                2,
                0,
            ),
        }
    }
    assert_eq!(g_n_draw.load(Ordering::Relaxed) - draws, 256);
    h_glEndQuery(GL_ANY_SAMPLES_PASSED_CONSERVATIVE);
    h_glEndQuery(GL_ANY_SAMPLES_PASSED);
    h_glEndQuery(GL_SAMPLES_PASSED);
    // Polling an unsubmitted pass must submit once and report unavailable.
    let old = g_serial;
    let mut ready = 1;
    h_glGetQueryObjectuiv(queries[1], GL_QUERY_RESULT_AVAILABLE, &mut ready);
    assert_eq!((ready, g_serial), (0, old + 1));
    h_glQueryCounter(queries[4], GL_TIMESTAMP);
    h_glGetQueryObjecti64v(queries[1], GL_QUERY_RESULT, &mut count);
    assert!(count > 0, "draws did not contribute any visible samples");
    for &id in &queries[2..4] {
        h_glGetQueryObjecti64v(id, GL_QUERY_RESULT, &mut count);
        assert_eq!(count, 1);
    }
    h_glGetQueryObjecti64v(queries[4], GL_QUERY_RESULT, &mut count);
    assert!(count >= 0);
    let mut repeated = -1;
    h_glGetQueryObjecti64v(queries[4], GL_QUERY_RESULT, &mut repeated);
    assert_eq!(count, repeated);
    h_glDeleteQueries(5, queries.as_ptr());

    let image = read_window();
    for (i, &actual) in image.iter().enumerate() {
        let tile = (i / 64 / 4) * 16 + (i % 64 / 4);
        assert_eq!(
            actual,
            rgba(tile as u32),
            "fixed draw at {},{}",
            i % 64,
            i / 64
        );
    }
    h_glDisableClientState(GL_VERTEX_ARRAY);
    h_glDisable(GL_BLEND);
    h_glDisable(GL_DEPTH_TEST);
    h_glDisable(GL_STENCIL_TEST);
    h_glDisable(GL_SCISSOR_TEST);
}

unsafe fn test_uniform_ranges() {
    let source = Owned(
        send!(g_dev,c"newBufferWithLength:options:",usize=>1024,usize=>MTLResourceStorageModeShared;Id),
    );
    assert!(!source.0.is_null());
    let data = std::array::from_fn::<_, 1024, _>(|i| (i % 251 + 1) as u8);
    ptr::copy_nonoverlapping(data.as_ptr(), buffer_bytes(source.0), data.len());
    let mut buffer = buf_t {
        mb: source.0,
        size: data.len(),
        ..zeroed()
    };
    S.ubo[0].buf.obj = &mut buffer;
    for i in 0..256usize {
        let off = i * 89 % 1088;
        let size = i * 79 % 193;
        let n = i * 103 % 224 + 1;
        S.ubo[0].off = off as isize;
        S.ubo[0].size = size as isize;
        let block = pblk_t {
            binding: 0,
            size: n as u32,
            ..zeroed()
        };
        let (bound, offset) = blk_buffer(&block);
        let available = data.get(off..).unwrap_or_default();
        let copy = available.len().min(if size == 0 { n } else { size.min(n) });
        assert_eq!(bound == source.0, copy == n);
        let bytes = std::slice::from_raw_parts(buffer_bytes(bound).add(offset), n);
        assert_eq!(&bytes[..copy], &available[..copy]);
        assert!(bytes[copy..].iter().all(|b| *b == 0));
    }
    S.ubo[0] = zeroed();
}

pub(super) unsafe fn hardware_tests() {
    let _pool = Pool::new();
    clears_flush();
    pass_end();
    assert_eq!((g_win.w, g_win.h), (64, 64));
    assert!(g_ctx_fixed != 0);
    let saved = (S, F, g_vao0, g_gl_error);
    S = GL_STATE_DEFAULT;
    ff_init(&raw mut F);
    g_vao0 = zeroed();
    g_gl_error = 0;
    h_glViewport(0, 0, 64, 64);
    test_masked_clears();
    test_draw_queries();
    test_buffered_textures();
    test_uniform_ranges();
    test_argument_buffers();
    h_glFinish();
    assert_eq!(h_glGetError(), GL_NO_ERROR);
    (S, F, g_vao0, g_gl_error) = saved;
    eprintln!(
        "GL Metal readback passed 256 masked/sRGB clears, 256 client draws with visibility queries, 256 MRT clears, 256 buffered texture draws, 256 UBO ranges and 256 argument-buffer binds"
    );
}

// Change attachments during masked clears, then sample one of the same
// images through buffered positions/coordinates and both index paths.
unsafe fn test_buffered_textures() {
    let mut names = [0; 2];
    h_glCreateTextures(GL_TEXTURE_2D, 2, names.as_mut_ptr());
    h_glTextureStorage2D(names[0], 1, GL_RGBA8, 64, 64);
    h_glTextureStorage2D(names[1], 1, GL_SRGB8_ALPHA8, 64, 64);
    let mut fb = 0;
    h_glCreateFramebuffers(1, &mut fb);
    let outputs = [GL_COLOR_ATTACHMENT0, GL_COLOR_ATTACHMENT0 + 1];
    for (&name, &output) in names.iter().zip(&outputs) {
        h_glNamedFramebufferTexture(fb, output, name, 0);
    }
    h_glBindFramebuffer(GL_FRAMEBUFFER, fb);
    h_glDrawBuffers(2, outputs.as_ptr());
    h_glClearColor(0., 0., 0., 0.);
    h_glClear(GL_COLOR_BUFFER_BIT);
    h_glEnable(GL_SCISSOR_TEST);
    for tile in 0..256u32 {
        h_glScissor((tile % 16 * 4) as i32, (tile / 16 * 4) as i32, 4, 4);
        let color = rgba(tile).map(|x| f32::from(x) / 255.);
        h_glClearColor(color[0], color[1], color[2], color[3]);
        h_glColorMaski(1, tile & 1, tile >> 1 & 1, tile >> 2 & 1, tile >> 3 & 1);
        h_glClear(GL_COLOR_BUFFER_BIT);
    }
    h_glColorMask(1, 1, 1, 1);
    h_glDisable(GL_SCISSOR_TEST);
    for (i, &output) in outputs.iter().enumerate() {
        h_glReadBuffer(output);
        let image = read_window();
        for (pos, &actual) in image.iter().enumerate() {
            let tile = (pos / 64 / 4) * 16 + pos % 64 / 4;
            let mut expected = rgba(tile as u32);
            if i == 1 {
                for (channel, c) in expected.iter_mut().enumerate() {
                    if tile & (1 << channel) == 0 {
                        *c = 0
                    }
                }
            }
            assert_eq!(actual, expected, "attachment {i} tile {tile}");
        }
    }
    h_glBindFramebuffer(GL_FRAMEBUFFER, 0);
    h_glDeleteFramebuffers(1, &fb);

    let mut buffers = [0; 2];
    h_glGenBuffers(2, buffers.as_mut_ptr());
    let vertices = [
        [-1f32, -1., 0., 0.],
        [1., -1., 1., 0.],
        [1., 1., 1., 1.],
        [-1., 1., 0., 1.],
    ];
    let indices = [0u16, 1, 2, 0, 2, 3];
    const STATIC_DRAW: u32 = 0x88e4;
    h_glBindBuffer(GL_ARRAY_BUFFER, buffers[0]);
    h_glBufferData(
        GL_ARRAY_BUFFER,
        size_of_val(&vertices) as isize,
        vertices.as_ptr().cast(),
        STATIC_DRAW,
    );
    h_glVertexPointer(2, GL_FLOAT, 16, null());
    h_glTexCoordPointer(2, GL_FLOAT, 16, ptr::without_provenance(8));
    h_glEnableClientState(GL_VERTEX_ARRAY);
    h_glEnableClientState(GL_TEXTURE_COORD_ARRAY);
    h_glBindBuffer(GL_ELEMENT_ARRAY_BUFFER, buffers[1]);
    h_glBufferData(
        GL_ELEMENT_ARRAY_BUFFER,
        size_of_val(&indices) as isize,
        indices.as_ptr().cast(),
        STATIC_DRAW,
    );
    h_glBindTexture(GL_TEXTURE_2D, names[0]);
    h_glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST as i32);
    h_glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST as i32);
    h_glEnable(GL_TEXTURE_2D);
    h_glColor4f(1., 1., 1., 1.);
    h_glClearColor(0., 0., 0., 0.);
    h_glClear(GL_COLOR_BUFFER_BIT);
    h_glEnable(GL_SCISSOR_TEST);
    for tile in 0..256u32 {
        h_glScissor((tile % 16 * 4) as i32, (tile / 16 * 4) as i32, 4, 4);
        match tile % 3 {
            0 => h_glDrawElements(GL_TRIANGLES, 6, GL_UNSIGNED_SHORT, null()),
            1 => h_glDrawArrays(GL_TRIANGLE_FAN, 0, 4),
            _ => h_glDrawArrays(GL_QUADS, 0, 4),
        }
    }
    let image = read_window();
    for (pos, &actual) in image.iter().enumerate() {
        let tile = (pos / 64 / 4) * 16 + pos % 64 / 4;
        assert_eq!(actual, rgba(tile as u32), "textured tile {tile}");
    }
    h_glDisable(GL_SCISSOR_TEST);
    h_glDisable(GL_TEXTURE_2D);
    h_glDisableClientState(GL_TEXTURE_COORD_ARRAY);
    h_glDisableClientState(GL_VERTEX_ARRAY);
    h_glDeleteTextures(2, names.as_ptr());
    h_glDeleteBuffers(2, buffers.as_ptr());
}

// Exercise both Metal argument encoders without game shaders. The first two
// slots point at the default and explicitly bound uniform blocks. The last
// two hold the fallback texture and its sampler.
unsafe fn argument_encoder() -> Owned {
    const POINTER: usize = 60; // MTLDataTypePointer
    const TEXTURE: usize = 58; // MTLDataTypeTexture
    const SAMPLER: usize = 59; // MTLDataTypeSampler
    let args = Owned(send!(class(c"NSMutableArray"),c"new";Id));
    for (index, kind) in [POINTER, POINTER, TEXTURE, SAMPLER].into_iter().enumerate() {
        let arg = send!(class(c"MTLArgumentDescriptor"),c"argumentDescriptor";Id);
        send!(arg,c"setIndex:",usize=>index;());
        send!(arg,c"setDataType:",usize=>kind;());
        if kind == TEXTURE {
            send!(arg,c"setTextureType:",usize=>MTLTextureType2D;());
        }
        send!(args.0,c"addObject:",Id=>arg;());
    }
    let encoder = Owned(send!(g_dev,c"newArgumentEncoderWithArguments:",Id=>args.0;Id));
    assert!(!encoder.0.is_null());
    encoder
}
unsafe fn test_argument_buffers() {
    let [vertex, fragment] = [argument_encoder(), argument_encoder()];
    let si = shinfo {
        ub_size: 16,
        ub_slot: 0,
        arg_slot: 0,
        ..zeroed()
    };
    let mut uniforms = [[0u8; 16]; 2];
    let mut sampler = puni_t {
        r#type: T_SAMP2D,
        slot: [2; 2],
        sampler: [3; 2],
        samp_count: [1; 2],
        ..zeroed()
    };
    let mut block = pblk_t {
        binding: 0,
        size: 16,
        slot: [1; 2],
        ..zeroed()
    };
    let storage = Owned(
        send!(g_dev,c"newBufferWithLength:options:",usize=>256,usize=>MTLResourceStorageModeShared;Id),
    );
    assert!(!storage.0.is_null());
    let mut buffer = buf_t {
        mb: storage.0,
        size: 256,
        ..zeroed()
    };
    S.ubo[0].buf.obj = &mut buffer;
    let mut p = prog_t {
        si: [&si, &si],
        ae: [vertex.0, fragment.0],
        u: &mut sampler,
        nu: 1,
        blk: &mut block,
        nblk: 1,
        ..zeroed()
    };
    for step in 0..256u64 {
        let _pool = Pool::new();
        assert!(pass_ensure());
        // Stagger changes to exercise reuse in only one stage at a time.
        for (st, bytes) in uniforms.iter_mut().enumerate() {
            if step % (st as u64 + 2) == 0 {
                bytes.fill((step as u8).wrapping_add(st as u8));
                p.ub_gen[st] += 1;
            }
            p.ub[st] = bytes.as_mut_ptr();
        }
        let serial = g_serial;
        let previous = (p.ub_serial, p.ub_gen, p.ub_written_gen, p.ub_off);
        S.ubo[0].size = if step % 2 == 0 { 8 } else { 16 };
        bind_uniforms_textures(&mut p);
        for (st, bytes) in uniforms.iter().enumerate() {
            assert_eq!(p.ub_serial[st], serial);
            assert_eq!(p.ub_gen[st], p.ub_written_gen[st]);
            if previous.0[st] == serial {
                assert_eq!(
                    p.ub_off[st] == previous.3[st],
                    previous.1[st] == previous.2[st]
                );
            }
            let snapshot = buffer_bytes(p.ub_buf[st]).add(p.ub_off[st]);
            assert_eq!(std::slice::from_raw_parts(snapshot, 16), bytes);
        }
        assert_eq!((g_cb_smp_n, send!(g_cb_samplers,c"count";usize)), (1, 1));
        if step % 32 == 31 {
            h_glFinish();
            assert!(g_cb_samplers.is_null() && g_cb_smp_n == 0);
        }
    }
    for mb in p.ub_buf {
        objc_release(mb);
    }
    S.ubo[0] = zeroed();
}
