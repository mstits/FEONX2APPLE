// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! GL 1.x fixed-function state and uniform generation. The GL entry guard
//! serializes access to the active context. No guest pointers are retained.
use std::{ffi::c_void, mem::offset_of};

const DEPTH: usize = 32;
const UNITS: usize = 8;
const INVALID_ENUM: i32 = 0x500;
const INVALID_VALUE: i32 = 0x501;
const STACK_OVERFLOW: i32 = 0x503;
const STACK_UNDERFLOW: i32 = 0x504;
const UNSUPPORTED_UNIT: i32 = -1;

const MODELVIEW: u32 = 0x1700;
const PROJECTION: u32 = 0x1701;
const TEXTURE: u32 = 0x1702;
const NEVER: u32 = 0x200;
const MODULATE: u32 = 0x2100;
const REPLACE: u32 = 0x1e01;
const DECAL: u32 = 0x2101;
const BLEND: u32 = 0xbe2;
const ADD: u32 = 0x104;

type Matrix = [f32; 16];
#[rustfmt::skip]
const IDENTITY: Matrix = [
    1., 0., 0., 0.,
    0., 1., 0., 0.,
    0., 0., 1., 0.,
    0., 0., 0., 1.,
];

#[repr(C)]
struct Stack {
    matrices: [Matrix; DEPTH],
    top: i32,
}

#[repr(C)]
struct Fixed {
    modelview: Stack,
    projection: Stack,
    texture: [Stack; UNITS],
    mode: u32,
    color: [f32; 4],
    client_unit: i32,
    tex2d: u32,
    env: [u32; UNITS],
    envc: [[f32; 4]; UNITS],
    atest: u8,
    afunc: u32,
    aref: f32,
}

const _: () = {
    assert!(size_of::<Stack>() == 2052 && size_of::<Fixed>() == 20720);
    assert!(offset_of!(Fixed, mode) == 20520 && offset_of!(Fixed, tex2d) == 20544);
    assert!(offset_of!(Fixed, envc) == 20580 && offset_of!(Fixed, afunc) == 20712);
};

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_fixed_init(dst: *mut Fixed) {
    // Initialize in place, including padding. GL calls can have a small stack.
    unsafe { dst.write_bytes(0, 1) };
    let f = unsafe { &mut *dst };
    f.mode = MODELVIEW;
    f.afunc = NEVER + 7;
    f.color = [1.; 4];
    f.modelview.matrices[0] = IDENTITY;
    f.projection.matrices[0] = IDENTITY;
    f.env.fill(MODULATE);
    for stack in &mut f.texture {
        stack.matrices[0] = IDENTITY;
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_fixed_mode(f: &mut Fixed, mode: u32) -> i32 {
    if !(MODELVIEW..=TEXTURE).contains(&mode) {
        return INVALID_ENUM;
    }
    f.mode = mode;
    0
}

impl Fixed {
    fn stack(&mut self, unit: i32) -> Option<&mut Stack> {
        match self.mode {
            MODELVIEW => Some(&mut self.modelview),
            PROJECTION => Some(&mut self.projection),
            _ => self.texture.get_mut(unit as usize),
        }
    }
}

impl Stack {
    fn current(&self) -> &Matrix {
        &self.matrices[self.top as usize]
    }

    fn apply(&mut self, rhs: &Matrix) {
        self.matrices[self.top as usize] = multiply(self.current(), rhs);
    }
}

// Column-major. Match Apple Clang's contraction order, accumulating each
// column in four lanes before overwriting any input.
fn multiply(a: &Matrix, b: &Matrix) -> Matrix {
    let mut out = [0.; 16];
    for col in (0..16).step_by(4) {
        for row in 0..4 {
            let p = a[row].mul_add(b[col], a[4 + row] * b[col + 1]);
            let q = a[8 + row].mul_add(b[col + 2], p);
            out[col + row] = a[12 + row].mul_add(b[col + 3], q);
        }
    }
    out
}

fn rotation([degrees, x, y, z]: [f32; 4]) -> Option<Matrix> {
    let len = z.mul_add(z, x.mul_add(x, y * y)).sqrt();
    if len == 0. {
        return None;
    }
    let (x, y, z) = (x / len, y / len, z / len);
    let (s, c) = (degrees * std::f32::consts::PI / 180.).sin_cos();
    let k = 1. - c;
    #[rustfmt::skip]
    let r = [
        (x*x).mul_add(k, c),    (y*x).mul_add(k, z*s),  (x*z).mul_add(k, -y*s), 0.,
        (x*y).mul_add(k, -z*s), (y*y).mul_add(k, c),    (y*z).mul_add(k, x*s),  0.,
        (x*z).mul_add(k, y*s),  (y*z).mul_add(k, -x*s), (z*z).mul_add(k, c),    0.,
        0., 0., 0., 1.,
    ];
    Some(r)
}

// Operation numbers match the GL entry shims. Only LOAD and MULTIPLY read
// guest data. They must ignore it on unsupported texture units.
const LOAD_IDENTITY: u32 = 0;
const LOAD: u32 = 1;
const MULTIPLY: u32 = 2;
const PUSH: u32 = 3;
const POP: u32 = 4;
const ROTATE: u32 = 5;
const TRANSLATE: u32 = 6;
const SCALE: u32 = 7;

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_fixed_matrix(
    f: &mut Fixed,
    unit: i32,
    op: u32,
    data: *const f32,
) -> i32 {
    if op == ROTATE {
        // A zero axis is a no-op even on unsupported texture units.
        let Some(r) = rotation(unsafe { data.cast::<[f32; 4]>().read_unaligned() }) else {
            return 0;
        };
        let Some(s) = f.stack(unit) else {
            return UNSUPPORTED_UNIT;
        };
        s.apply(&r);
        return 0;
    }
    let Some(s) = f.stack(unit) else {
        return UNSUPPORTED_UNIT;
    };
    let i = s.top as usize;
    match op {
        LOAD_IDENTITY => s.matrices[i] = IDENTITY,
        LOAD | MULTIPLY => {
            let m = unsafe { data.cast::<Matrix>().read_unaligned() };
            if op == LOAD {
                s.matrices[i] = m;
            } else {
                s.apply(&m);
            }
        }
        PUSH if i + 1 >= DEPTH => return STACK_OVERFLOW,
        PUSH => {
            s.matrices[i + 1] = s.matrices[i];
            s.top += 1;
        }
        POP if i == 0 => return STACK_UNDERFLOW,
        POP => s.top -= 1,
        TRANSLATE | SCALE => {
            let v = unsafe { data.cast::<[f32; 3]>().read_unaligned() };
            let mut m = IDENTITY;
            if op == SCALE {
                [m[0], m[5], m[10]] = v;
            } else {
                m[12..15].copy_from_slice(&v);
            }
            s.apply(&m);
        }
        _ => return INVALID_ENUM,
    }
    0
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_fixed_projection(
    state: &mut Fixed,
    unit: i32,
    perspective: i32,
    left: f64,
    right: f64,
    bottom: f64,
    top: f64,
    near: f64,
    far: f64,
) -> i32 {
    if left == right
        || bottom == top
        || near == far
        || (perspective != 0 && (near <= 0. || far <= 0.))
    {
        return INVALID_VALUE;
    }
    let Some(stack) = state.stack(unit) else {
        return UNSUPPORTED_UNIT;
    };
    let (w, h, d) = (right - left, top - bottom, far - near);
    let mut m = [0.; 16];
    if perspective != 0 {
        m[0] = (2. * near / w) as f32;
        m[5] = (2. * near / h) as f32;
        m[8] = ((right + left) / w) as f32;
        m[9] = ((top + bottom) / h) as f32;
        m[10] = (-(far + near) / d) as f32;
        m[11] = -1.;
        m[14] = (-2. * far * near / d) as f32;
    } else {
        m[0] = (2. / w) as f32;
        m[5] = (2. / h) as f32;
        m[10] = (-2. / d) as f32;
        m[12] = (-(right + left) / w) as f32;
        m[13] = (-(top + bottom) / h) as f32;
        m[14] = (-(far + near) / d) as f32;
        m[15] = 1.;
    }
    stack.apply(&m);
    0
}

const TEXTURE0: u32 = 0x84c0;
const VERTEX_ARRAY: u32 = 0x8074;
const NORMAL_ARRAY: u32 = 0x8075;
const COLOR_ARRAY: u32 = 0x8076;
const TEXTURE_COORD_ARRAY: u32 = 0x8078;
const FLOAT: u32 = 0x1406;
const DOUBLE: u32 = 0x140a;
const HALF_FLOAT: u32 = 0x140b;
const BGRA: i32 = 0x80e1;

#[unsafe(no_mangle)]
extern "C" fn feo_gl_fixed_client(f: &mut Fixed, unit: u32) -> i32 {
    let i = unit.wrapping_sub(TEXTURE0);
    if i >= UNITS as u32 {
        return INVALID_ENUM;
    }
    f.client_unit = i as i32;
    0
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_fixed_array(f: &Fixed, array: u32) -> i32 {
    match array {
        VERTEX_ARRAY => 0,
        NORMAL_ARRAY => 2,
        COLOR_ARRAY => 3,
        TEXTURE_COORD_ARRAY if (0..UNITS as i32).contains(&f.client_unit) => 8 + f.client_unit,
        _ => -1,
    }
}

#[repr(C)]
struct Pointer {
    index: i32,
    normalize: u32,
    bgra: i32,
    doubles: i32,
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_fixed_pointer(
    f: &Fixed,
    array: u32,
    size: i32,
    ty: u32,
    stride: i32,
) -> Pointer {
    let mut index = feo_gl_fixed_array(f, array);
    if index >= 0 && (stride < 0 || !(1..=4).contains(&size) && size != BGRA) {
        index = -2;
    }
    Pointer {
        index,
        normalize: (matches!(array, NORMAL_ARRAY | COLOR_ARRAY)
            && !matches!(ty, FLOAT | HALF_FLOAT | DOUBLE)) as u32,
        bgra: (size == BGRA) as i32,
        doubles: (ty == DOUBLE) as i32,
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_fixed_color(f: &mut Fixed, rgba: *const [f32; 4]) {
    f.color = unsafe { rgba.read_unaligned() };
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_fixed_color_bytes(f: &mut Fixed, r: u32, g: u32, b: u32, a: u32) {
    f.color = [r, g, b, a].map(|v| (v & 255) as f32 / 255.);
}

const TEXTURE_ENV: u32 = 0x2300;
const ENV_MODE: u32 = 0x2200;
const ENV_COLOR: u32 = 0x2201;
const COMBINE: f64 = 0x8570 as f64;
const UNSUPPORTED_COMBINE: i32 = -2;
const INVALID_MODE: i32 = -3;

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_fixed_env(
    f: &mut Fixed,
    unit: i32,
    target: u32,
    param: u32,
    vector: i32,
    ty: u32,
    data: *const c_void,
) -> i32 {
    if target != TEXTURE_ENV || (param != ENV_MODE && (vector == 0 || param != ENV_COLOR)) {
        return INVALID_ENUM;
    }
    let i = unit as usize;
    if i >= UNITS {
        return UNSUPPORTED_UNIT;
    }
    if param == ENV_MODE {
        let mode = if ty == FLOAT {
            unsafe { data.cast::<f32>().read_unaligned() as f64 }
        } else {
            unsafe { data.cast::<i32>().read_unaligned() as f64 }
        };
        if mode == COMBINE {
            return UNSUPPORTED_COMBINE;
        }
        let m = mode as u32;
        if mode != f64::from(m) || !matches!(m, MODULATE | REPLACE | DECAL | BLEND | ADD) {
            return INVALID_MODE;
        }
        f.env[i] = m;
    } else if ty == FLOAT {
        let color = unsafe { data.cast::<[f32; 4]>().read_unaligned() };
        // GL uses fminf(1, fmaxf(0, v)), including NaN and signed zero.
        f.envc[i] = color.map(|v| if v > 0. { v.min(1.) } else { 0. });
    } else {
        let color = unsafe { data.cast::<[i32; 4]>().read_unaligned() };
        f.envc[i] = color.map(|v| ((2. * f64::from(v) + 1.) / f64::from(u32::MAX)).max(0.) as f32);
    }
    0
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_fixed_alpha(f: &mut Fixed, func: u32, value: f32) -> i32 {
    if !(NEVER..=NEVER + 7).contains(&func) {
        return INVALID_ENUM;
    }
    f.afunc = func;
    f.aref = value.clamp(0., 1.);
    0
}

#[repr(C)]
struct Image {
    fmt: i32,
    w: u32,
    h: u32,
    defined: u32,
    slevels: i32,
    made: i32,
    levels: i32,
    maxlv: i32,
    minf: i32,
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_fixed_complete(t: Image) -> i32 {
    if t.fmt < 0 || t.w == 0 || t.h == 0 || (t.defined & 1 == 0 && t.slevels == 0) {
        return 0;
    }
    if matches!(t.minf, 0x2600 | 0x2601) {
        // GL_NEAREST, GL_LINEAR
        return 1;
    }
    let limit = (t.maxlv as u32).wrapping_add(1).clamp(1, 16);
    let needed = (t.w.max(t.h).ilog2() + 1).min(limit);
    let mask = (1 << needed) - 1;
    if t.made != 0 {
        (t.levels >= needed as i32) as i32
    } else if t.slevels != 0 {
        (t.slevels >= needed as i32) as i32
    } else {
        (t.defined & mask == mask) as i32
    }
}

#[repr(C)]
struct Vertex {
    mvp: Matrix,
    tm: Matrix,
    point_size: f32,
    pad: [f32; 3],
}

#[repr(C)]
#[derive(Default)]
struct Fragment {
    tex: i32,
    env: i32,
    has_c: i32,
    has_a: i32,
    atest: i32,
    afunc: i32,
    aref: f32,
    pad: f32,
    envc: [f32; 4],
}

const _: () = {
    assert!(size_of::<Image>() == 36 && size_of::<Pointer>() == 16);
    assert!(size_of::<Vertex>() == 144 && size_of::<Fragment>() == 48);
};
const F_L8: i32 = 5;
const F_A8: i32 = 6;
const F_BC1_RGB: i32 = 21;
const RGB: i32 = 0x1907;
const RGB8: i32 = 0x8051;
const RGB565: i32 = 0x8d62;

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_fixed_bind(
    f: &Fixed,
    point_size: f32,
    fmt: i32,
    internal: i32,
    vertex: *mut Vertex,
    fragment: *mut Fragment,
) {
    let v = Vertex {
        mvp: multiply(f.projection.current(), f.modelview.current()),
        tm: *f.texture[0].current(),
        point_size,
        pad: [0.; 3],
    };
    let mut frag = Fragment::default();
    if fmt >= 0 {
        frag.tex = 1;
        frag.env = match f.env[0] {
            REPLACE => 1,
            DECAL => 2,
            BLEND => 3,
            ADD => 4,
            _ => 0,
        };
        frag.has_c = (fmt != F_A8) as i32;
        frag.has_a = (!matches!(fmt, F_L8 | F_BC1_RGB)
            && !matches!(internal, RGB | RGB8 | RGB565 | 3)) as i32;
        frag.envc = f.envc[0];
    }
    if f.atest != 0 {
        frag.atest = 1;
        frag.afunc = f.afunc.wrapping_sub(NEVER) as i32;
        frag.aref = f.aref;
    }
    unsafe {
        vertex.write(v);
        fragment.write(frag);
    }
}
