// Exercise the actual pinned and adapted GL entries, including name reuse
// with an unbound framebuffer still holding the previous renderbuffer.
#[cfg(adapted)]
#[path = "../gl_framebuffer.rs"]
mod gl_framebuffer;
#[cfg(adapted)]
#[path = "../gl_raster.rs"]
mod gl_raster;

const FRAME: u32 = 0x8d40;
const READ: u32 = 0x8ca8;
const DRAW: u32 = 0x8ca9;
const RENDER: u32 = 0x8d41;
const COLOR: u32 = 0x8ce0;
const DEPTH: u32 = 0x8d00;
const STENCIL: u32 = 0x8d20;
const BOTH: u32 = 0x821a;
const INVALID: u32 = u32::MAX;

unsafe extern "C" {
    fn h_glGenFramebuffers(n: i32, out: *mut u32);
    fn h_glCreateFramebuffers(n: i32, out: *mut u32);
    fn h_glBindFramebuffer(target: u32, name: u32);
    fn h_glDeleteFramebuffers(n: i32, names: *const u32);
    fn h_glIsFramebuffer(name: u32) -> u32;
    fn h_glGenRenderbuffers(n: i32, out: *mut u32);
    fn h_glBindRenderbuffer(target: u32, name: u32);
    fn h_glDeleteRenderbuffers(n: i32, names: *const u32);
    fn h_glIsRenderbuffer(name: u32) -> u32;
    fn h_glGetRenderbufferParameteriv(target: u32, p: u32, v: *mut i32);
    fn h_glFramebufferTexture1D(target: u32, att: u32, ty: u32, name: u32, level: i32);
    fn h_glFramebufferTexture2D(target: u32, att: u32, ty: u32, name: u32, level: i32);
    fn h_glFramebufferTexture3D(target: u32, att: u32, ty: u32, name: u32, level: i32, z: i32);
    fn h_glFramebufferTextureLayer(target: u32, att: u32, name: u32, level: i32, layer: i32);
    fn h_glNamedFramebufferTexture(fb: u32, att: u32, name: u32, level: i32);
    fn h_glFramebufferRenderbuffer(target: u32, att: u32, ty: u32, name: u32);
    fn h_glGetFramebufferAttachmentParameteriv(target: u32, att: u32, p: u32, v: *mut i32);
    fn prepare(round: u32, format: u32);
    fn storage(format: u32, internal: i32, w: u32, h: u32);
    fn pending(fb: u32);
    fn set_output(fb: u32, output: u32, index: u32);
    fn detach_texture(fb: u32, name: u32);
    fn snapshot(fb: u32);
    fn emit(value: u32);
}

fn query(target: u32, att: u32) {
    for param in [
        0x8cd0, 0x8cd1, 0x8cd2, 0x8210, 0x8211, 0x8212, 0x8213, 0x8214, 0x8215, 0x8216, 0x8217,
        INVALID,
    ] {
        let mut value = 0x345678;
        unsafe {
            h_glGetFramebufferAttachmentParameteriv(target, att, param, &mut value);
            emit(value as u32);
        }
    }
}

fn render_query() {
    for param in [
        0x8cab, 0x8d42, 0x8d43, 0x8d44, 0x8d50, 0x8d51, 0x8d52, 0x8d53, 0x8d54, 0x8d55, INVALID,
    ] {
        let mut value = 0x345678;
        unsafe {
            h_glGetRenderbufferParameteriv(RENDER, param, &mut value);
            emit(value as u32);
        }
    }
}

fn run(n: u32) {
    let format = n % 52;
    let level = (n % 19) as i32 - 1;
    let slot = n % 8;
    let color = COLOR + slot;
    let ty = if n.is_multiple_of(7) {
        0xde1
    } else {
        0x8515 + n % 6
    };
    let mut f = [0; 3];
    let mut r = [0; 2];
    let sparse = 257 + n;
    // GL calls borrow only the initialized arrays or scalar outputs below.
    unsafe {
        prepare(n, format);
        emit(n);
        h_glCreateFramebuffers(-1, f.as_mut_ptr());
        h_glGenFramebuffers(-1, f.as_mut_ptr());
        h_glGenFramebuffers(2, f.as_mut_ptr());
        h_glCreateFramebuffers(1, &mut f[2]);
        h_glGenRenderbuffers(2, r.as_mut_ptr());
        for name in f {
            emit(name);
            emit(h_glIsFramebuffer(name));
        }
        for name in r {
            emit(name);
            emit(h_glIsRenderbuffer(name));
        }
        h_glBindFramebuffer(FRAME, INVALID);
        h_glBindRenderbuffer(RENDER, INVALID);
        h_glBindFramebuffer(FRAME, 0);
        h_glBindRenderbuffer(RENDER, 0);
        h_glFramebufferTextureLayer(FRAME, color, 4, level, 0);
        h_glNamedFramebufferTexture(f[0], color, 3, 1);
        query(
            FRAME,
            [0x400, 0x402, 0x404, 0x405, 0x1801, 0x1802, INVALID][n as usize % 7],
        );
        render_query();
        snapshot(0);

        h_glBindFramebuffer(FRAME, f[0]);
        h_glBindFramebuffer(READ, f[1]);
        h_glBindRenderbuffer(RENDER, r[0]);
        emit(h_glIsFramebuffer(f[0]));
        emit(h_glIsRenderbuffer(r[0]));
        render_query();
        storage(
            format,
            0x8000 + n as i32,
            if n.is_multiple_of(13) { 0 } else { n + 1 },
            n + 2,
        );
        render_query();
        set_output(f[0], (slot + 1) % 8, slot + 1);
        pending(f[0]);
        h_glFramebufferTexture2D(DRAW, color, ty, 1, level);
        pending(f[0]);
        h_glFramebufferTexture2D(DRAW, color, ty, 1, level);
        snapshot(f[0]);
        query(DRAW, color);
        h_glFramebufferTexture2D(FRAME, color, ty, 0, level);
        snapshot(f[0]);
        h_glFramebufferTextureLayer(FRAME, color, 3, level, n as i32);
        h_glFramebufferTexture3D(READ, color, 0x806f, 4, level, -(n as i32));
        query(FRAME, color);
        query(READ, color);
        query(INVALID, color);
        query(DRAW, INVALID);
        h_glFramebufferTexture1D(DRAW, color, 0xde0, 3, level);
        h_glFramebufferTexture1D(READ, color, 0xde0, 0, level);
        h_glFramebufferTextureLayer(FRAME, INVALID, 5, level, 0);
        h_glFramebufferTextureLayer(FRAME, color, INVALID, level, 0);
        h_glFramebufferRenderbuffer(FRAME, color, RENDER, INVALID);
        h_glNamedFramebufferTexture(f[2], color, 2, level);
        h_glNamedFramebufferTexture(f[2], INVALID, 3, 0);
        h_glNamedFramebufferTexture(f[2], color, INVALID, level);
        h_glNamedFramebufferTexture(f[2], color, 5, level);
        h_glNamedFramebufferTexture(f[2], BOTH, 3, level);
        h_glNamedFramebufferTexture(f[2], color, 0, level);
        snapshot(f[2]);

        h_glFramebufferTextureLayer(DRAW, BOTH, 3, level, 2);
        query(DRAW, BOTH);
        h_glFramebufferTextureLayer(DRAW, STENCIL, 4, level, 2);
        query(DRAW, BOTH);
        query(DRAW, STENCIL);
        pending(f[0]);
        detach_texture(f[0], 3);
        snapshot(f[0]);
        detach_texture(f[0], 3);
        detach_texture(INVALID, 2);
        h_glFramebufferRenderbuffer(READ, BOTH, RENDER, r[0]);
        h_glFramebufferRenderbuffer(DRAW, DEPTH, RENDER, r[0]);
        h_glFramebufferRenderbuffer(DRAW, color, RENDER, r[0]);
        query(READ, BOTH);
        query(DRAW, DEPTH);
        query(DRAW, color);
        snapshot(f[0]);

        // The deleted renderbuffer remains attached to f[1]. Reusing its
        // name must not replace that object or its queried component sizes.
        h_glBindFramebuffer(READ, f[2]);
        h_glFramebufferRenderbuffer(READ, BOTH, RENDER, r[0]);
        pending(f[0]);
        let deleted = [r[0], r[0], 0, INVALID];
        h_glDeleteRenderbuffers(4, deleted.as_ptr());
        for name in f {
            snapshot(name);
        }
        h_glBindRenderbuffer(RENDER, r[0]);
        storage((format + 1) % 52, 0, 1, 1);
        h_glBindFramebuffer(READ, f[1]);
        query(READ, DEPTH);
        h_glFramebufferRenderbuffer(READ, BOTH, RENDER, r[0]);
        query(READ, DEPTH);
        snapshot(f[1]);
        h_glBindFramebuffer(FRAME, sparse);
        h_glBindRenderbuffer(RENDER, sparse);
        h_glFramebufferRenderbuffer(FRAME, BOTH, RENDER, sparse);
        emit(h_glIsFramebuffer(sparse));
        emit(h_glIsRenderbuffer(sparse));
        pending(sparse);
        let render = [sparse, r[0], r[1]];
        h_glDeleteRenderbuffers(3, render.as_ptr());
        pending(sparse);
        let frames = [f[0], f[1], f[2], f[0], sparse, INVALID, 0];
        h_glDeleteFramebuffers(7, frames.as_ptr());
        snapshot(0);
    }
}

#[unsafe(no_mangle)]
extern "C" fn run_cases() {
    for n in 0..512 {
        run(n);
    }
}
