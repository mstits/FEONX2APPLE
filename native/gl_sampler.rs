// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! OpenGL texture and sampler parameters. The renderer serializes access,
//! retains the Metal states and owns the share group's GL object table.
use std::{ffi::c_void, ptr};

const TEXTURE_BORDER_COLOR: u32 = 0x1004;
const SWIZZLE_R: u32 = 0x8e42;
const SWIZZLE_A: u32 = 0x8e45;
const SWIZZLE_RGBA: u32 = 0x8e46;
const NEAREST: i32 = 0x2600;
const LINEAR: i32 = 0x2601;
const NEAREST_MIPMAP_NEAREST: i32 = 0x2700;
const LINEAR_MIPMAP_NEAREST: i32 = 0x2701;
const NEAREST_MIPMAP_LINEAR: i32 = 0x2702;
const CLAMP_TO_EDGE: i32 = 0x812f;
const CUBE_MAP: u32 = 0x8513;
const UNITS: usize = 96;
const CAPACITY: usize = 256;

#[repr(C)]
struct Params {
    min_filter: i32,
    mag_filter: i32,
    wrap_s: i32,
    wrap_t: i32,
    wrap_r: i32,
    compare_mode: i32,
    compare_func: i32,
    aniso: f32,
    bias: f32,
    min_lod: f32,
    max_lod: f32,
    border: [f32; 4],
}

// A null texture view means glSamplerParameter*. No strong references cross
// this boundary. In particular, changing parameters never drops a Metal state.
#[repr(C)]
struct Texture {
    max_level: *mut i32,
    swizzle: *mut [i32; 4],
    dirty: *mut i32,
    generate: *mut i32,
    made: i32,
}

const INTEGER: u32 = 1;
const VECTOR: u32 = 2;

// The caller supplies one scalar, or four components for a vector border
// color or swizzle. Integer scalar calls round through GLfloat even for enums.
// An integer vector swizzle, however, preserves the raw component selectors.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_sampler_param(
    params: &mut Params,
    texture: *const Texture,
    p: u32,
    kind: u32,
    data: *const c_void,
) -> i32 {
    let texture = unsafe { texture.as_ref() };
    let vector = kind & VECTOR != 0;
    let integer = kind & INTEGER != 0;
    let int = |index| unsafe { data.cast::<i32>().add(index).read_unaligned() };
    let float = |index| unsafe { data.cast::<f32>().add(index).read_unaligned() };
    let f = if integer { int(0) as f32 } else { float(0) };
    let i = f as i32;
    match p {
        0x2801 => params.min_filter = i,
        0x2800 => params.mag_filter = i,
        0x2802 => params.wrap_s = i,
        0x2803 => params.wrap_t = i,
        0x8072 => params.wrap_r = i,
        0x84fe => params.aniso = f,
        0x884c => params.compare_mode = i32::from(i != 0),
        0x884d => params.compare_func = i,
        0x8501 => params.bias = f,
        0x813a => params.min_lod = f,
        0x813b => params.max_lod = f,
        TEXTURE_BORDER_COLOR => {
            params.border = if !vector {
                [f, 0., 0., 0.]
            } else if integer {
                std::array::from_fn(|c| (int(c) as f64 / i32::MAX as f64) as f32)
            } else {
                std::array::from_fn(float)
            }
        }
        _ => {
            let Some(t) = texture else { return 0 };
            match p {
                0x813d => unsafe { *t.max_level = i },
                0x813c => return 1, // BASE_LEVEL is accepted without changing the range.
                0x8191 => {
                    unsafe { *t.generate = i32::from(i != 0) };
                    return 1;
                }
                SWIZZLE_R..=SWIZZLE_A | SWIZZLE_RGBA => {
                    let old = unsafe { *t.swizzle };
                    let mut new = old;
                    if p != SWIZZLE_RGBA {
                        new[(p - SWIZZLE_R) as usize] = i;
                    } else if vector {
                        new =
                            std::array::from_fn(|c| if integer { int(c) } else { float(c) as i32 });
                    } else {
                        return 0;
                    }
                    unsafe { *t.swizzle = new };
                    // Existing textures keep the original Metal swizzle.
                    return if t.made != 0 && old != new { 2 } else { 1 };
                }
                _ => return 0,
            }
        }
    }
    if let Some(t) = texture {
        unsafe { *t.dirty = 1 };
    }
    1
}

#[repr(C)]
struct Channels([u8; 4]);

#[unsafe(no_mangle)]
extern "C" fn feo_gl_sampler_swizzle(format: Channels, gl: &[i32; 4]) -> u32 {
    // Clang returns this four-byte Metal aggregate in w0. Use the exact scalar width.
    u32::from_ne_bytes(gl.map(|c| match c {
        0x1903..=0x1906 => format.0[(c - 0x1903) as usize],
        1 => 1,
        _ => 0,
    }))
}

// Keep all 44 original key bytes, including signed zero and NaN payloads.
// An open-addressed index holds one-based slots into the parallel key and
// ARC state arrays. With 256 slots and 512 buckets every probe terminates.
#[repr(C)]
struct Cache {
    keys: [[u32; 11]; CAPACITY],
    index: [u16; CAPACITY * 2],
    count: i32,
}

impl Cache {
    fn slot(&mut self, key: [u32; 11]) -> (i32, bool) {
        // The existing teardown hook resets the count after releasing ARC states.
        if self.count == 0 {
            self.index.fill(0);
        }
        let hash = key.iter().fold(0u32, |h, word| h.rotate_left(7) ^ word);
        let mut bucket = (hash.wrapping_mul(0x9e37_79b9) >> 23) as usize;
        loop {
            let id = self.index[bucket];
            if id == 0 {
                if self.count as usize == CAPACITY {
                    return (-1, true);
                }
                let slot = self.count as usize;
                self.keys[slot] = key;
                self.count += 1;
                self.index[bucket] = self.count as u16;
                return (slot as i32, true);
            }
            let slot = id as usize - 1;
            if self.keys[slot] == key {
                return (slot as i32, false);
            }
            bucket = (bucket + 1) & (self.index.len() - 1);
        }
    }
}

#[repr(C)]
#[derive(Default)]
struct Plan {
    slot: i32,
    create: i32,
    attach: i32,
    min_filter: u32,
    mag_filter: u32,
    mip_filter: u32,
    address: [u32; 3],
    border: u32,
    anisotropy: u32,
    compare_enabled: i32,
    compare_func: i32,
    lo: f32,
    hi: f32,
    bias: f32,
}

const _: () = {
    assert!(size_of::<Params>() == 60 && size_of::<Texture>() == 40);
    assert!(size_of::<Cache>() == 12292 && size_of::<Plan>() == 64);
};

fn address_mode(wrap: i32) -> u32 {
    match wrap {
        0x2900 | CLAMP_TO_EDGE => 0,
        0x8370 => 3,
        0x812d => 5,
        _ => 2,
    }
}

impl Params {
    fn select(
        &self,
        cache: &mut Cache,
        target: u32,
        levels: i32,
        max_level: i32,
        attach: bool,
    ) -> Plan {
        let mips = levels > 1;
        let top = if mips {
            (max_level as u32).min(levels as u32 - 1) as f32
        } else {
            0.
        };
        // fminf/fmaxf select the numeric operand for NaN, unlike clamp().
        let lod = |v| 0f32.max(top.min(v));
        let lo = lod(self.min_lod);
        let hi = lod(self.max_lod);
        let bias = (-15f32).max(15f32.min(self.bias));
        let wrap_r = if target == CUBE_MAP {
            CLAMP_TO_EDGE
        } else {
            self.wrap_r
        };
        let compare = if self.compare_mode != 0 {
            self.compare_func
        } else {
            0
        };
        let border = if self.border[3] > 0.5 {
            1 + u32::from(self.border[0] > 0.5)
        } else {
            0
        };
        let (slot, create) = cache.slot([
            self.min_filter as u32,
            self.mag_filter as u32,
            self.wrap_s as u32,
            self.wrap_t as u32,
            wrap_r as u32,
            compare as u32,
            lo.to_bits(),
            hi.to_bits(),
            self.aniso.to_bits(),
            (border as f32).to_bits(),
            bias.to_bits(),
        ]);
        let mut plan = Plan {
            slot,
            attach: attach.into(),
            create: create.into(),
            ..Plan::default()
        };
        if create {
            plan.min_filter = u32::from(!matches!(
                self.min_filter,
                NEAREST | NEAREST_MIPMAP_NEAREST | NEAREST_MIPMAP_LINEAR
            ));
            plan.mag_filter = u32::from(self.mag_filter != NEAREST);
            plan.mip_filter = match self.min_filter {
                NEAREST | LINEAR => 0,
                _ if !mips => 0,
                NEAREST_MIPMAP_NEAREST | LINEAR_MIPMAP_NEAREST => 1,
                _ => 2,
            };
            plan.address = [self.wrap_s, self.wrap_t, wrap_r].map(address_mode);
            plan.border = border;
            plan.anisotropy = 1f32.max(16f32.min(self.aniso)) as u32;
            plan.compare_enabled = (compare != 0).into();
            plan.compare_func = compare.wrapping_sub(0x200); // GL_NEVER
            plan.lo = lo;
            plan.hi = hi;
            plan.bias = bias;
        }
        plan
    }
}

// Zero means reuse the texture's existing state. A bound sampler overrides
// all sampling parameters, but it never replaces the texture's own state.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_sampler_select(
    cache: &mut Cache,
    own: &Params,
    bound: *const Params,
    target: u32,
    levels: i32,
    max_level: i32,
    dirty: i32,
    has_state: i32,
    out: *mut Plan,
) -> i32 {
    let params = match unsafe { bound.as_ref() } {
        Some(p) => p,
        None if dirty == 0 && has_state != 0 => return 0,
        None => own,
    };
    unsafe { out.write(params.select(cache, target, levels, max_level, bound.is_null())) };
    1
}

// Each binding owns a reference to its sampler. The host's shared helpers
// handle refcounts and destruction, including references from other contexts.
#[repr(C)]
struct Binding {
    name: u32,
    object: *mut c_void,
}
#[repr(C)]
struct Objects {
    names: *mut *mut c_void,
    count: u32,
    first: *mut Binding,
    stride: usize,
    assign: unsafe extern "C" fn(*mut Binding, u32, *mut c_void),
    release: unsafe extern "C" fn(*mut c_void),
}
impl Objects {
    unsafe fn get(&self, name: u32) -> *mut c_void {
        if name > 0 && name < self.count {
            unsafe { *self.names.add(name as usize) }
        } else {
            ptr::null_mut()
        }
    }
    unsafe fn unit(&self, index: usize) -> *mut Binding {
        unsafe { self.first.byte_add(index * self.stride) }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_sampler_bind(objects: Objects, unit: u32, name: u32) -> i32 {
    if unit >= UNITS as u32 {
        return -1;
    }
    let object = unsafe { objects.get(name) };
    if object.is_null() && name != 0 {
        return 0;
    }
    unsafe { (objects.assign)(objects.unit(unit as usize), name, object) };
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_sampler_delete(objects: Objects, count: i32, names: *const u32) {
    unsafe { objects.delete::<1>(count, names, |_| {}) };
}

// Textures use the same name and binding ABI, but have five contiguous
// target slots before the sampler slot on each unit. The adapter asserts
// the offsets. Only the first word (target) of a texture is inspected.
const TARGETS: usize = 5;
const INVALID_ENUM: i32 = 0x500;
const INVALID_VALUE: i32 = 0x501;
const INVALID_OPERATION: i32 = 0x502;

const _: () = {
    assert!(size_of::<Binding>() == 16 && std::mem::offset_of!(Binding, object) == 8);
    assert!(size_of::<Objects>() == 48);
};

impl Objects {
    // A GL name owns one reference. Remove it before releasing this context's
    // references. An object retained by a different context may outlive its name.
    unsafe fn delete<const N: usize>(
        &self,
        count: i32,
        names: *const u32,
        detach: impl Fn(*mut c_void),
    ) {
        for i in 0..count {
            let name = unsafe { names.add(i as usize).read_unaligned() };
            let object = unsafe { self.get(name) };
            if object.is_null() {
                continue;
            }
            unsafe {
                *self.names.add(name as usize) = ptr::null_mut();
                for unit in 0..UNITS {
                    for index in 0..N {
                        let binding = self.unit(unit).add(index);
                        if (*binding).object == object {
                            (self.assign)(binding, 0, ptr::null_mut());
                        }
                    }
                }
                detach(object);
                (self.release)(object);
            }
        }
    }
}

fn target_slot(target: u32) -> Option<usize> {
    match target {
        0x0de1 => Some(0), // 2D
        CUBE_MAP => Some(1),
        0x806f => Some(2), // 3D
        0x8c1a => Some(3), // 2D array
        0x8c2a => Some(4), // buffer
        _ => None,
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_texture_create(target: u32, count: i32) -> i32 {
    let unimplemented = matches!(target, 0x0de0 | 0x8c18 | 0x84f5 | 0x9009 | 0x9100 | 0x9102);
    if !unimplemented && target_slot(target).is_none() {
        INVALID_ENUM
    } else if count < 0 {
        INVALID_VALUE
    } else if unimplemented {
        -1
    } else {
        0
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_texture_delete(
    objects: Objects,
    count: i32,
    names: *const u32,
    draw: u32,
    read: u32,
    detach: unsafe extern "C" fn(u32, i32, *const c_void),
) {
    unsafe {
        objects.delete::<TARGETS>(count, names, |object| {
            if draw != 0 {
                detach(draw, 1, object);
            }
            if read != 0 && read != draw {
                detach(read, 1, object);
            }
        });
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_texture_bind(
    objects: Objects,
    unit: u32,
    target: u32,
    name: u32,
    allocate: unsafe extern "C" fn(u32) -> *mut c_void,
    init: unsafe extern "C" fn(*mut c_void, u32),
) -> i32 {
    let Some(index) = target_slot(target).filter(|_| unit < UNITS as u32) else {
        return -1;
    };
    let mut object = unsafe { objects.get(name) };
    if name != 0 && object.is_null() {
        if name > 1 << 20 {
            return 0;
        }
        // Allocation may relocate the name table. Do not use objects.names again.
        object = unsafe { allocate(name) };
    }
    unsafe {
        if !object.is_null() && *object.cast::<u32>() == 0 {
            init(object, target);
        }
        (objects.assign)(objects.unit(unit as usize).add(index), name, object);
    }
    1
}

// Multi-bind validates the range before any mutation. An invalid individual
// name reports an error in sequence but does not cancel the rest of the call.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_texture_bind_many(
    objects: Objects,
    first: u32,
    count: i32,
    names: *const u32,
    report: unsafe extern "C" fn(i32, u32, *const std::ffi::c_char),
    function: *const std::ffi::c_char,
) {
    if count < 0 {
        unsafe { report(INVALID_VALUE, 0, function) };
        return;
    }
    if first >= UNITS as u32 || count as u32 > UNITS as u32 - first {
        unsafe { report(INVALID_OPERATION, 0, function) };
        return;
    }
    for i in 0..count as usize {
        let name = if names.is_null() {
            0
        } else {
            unsafe { names.add(i).read_unaligned() }
        };
        let unit = unsafe { objects.unit(first as usize + i) };
        if name == 0 {
            for index in 0..TARGETS {
                unsafe { (objects.assign)(unit.add(index), 0, ptr::null_mut()) };
            }
            continue;
        }
        let object = unsafe { objects.get(name) };
        let target = if object.is_null() {
            0
        } else {
            unsafe { *object.cast::<u32>() }
        };
        let slot = match target {
            0x8515..=0x851a => Some(1), // A cube face selects the cube binding.
            _ => target_slot(target),
        };
        unsafe {
            match slot {
                Some(index) => (objects.assign)(unit.add(index), name, object),
                None if target == 0 => report(INVALID_OPERATION, 0, function),
                None => report(0, target, function),
            }
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_texture_buffer(
    has_texture: i32,
    format: u32,
    name: u32,
    has_buffer: i32,
) -> i32 {
    if has_texture == 0 || (name != 0 && has_buffer == 0) {
        return -INVALID_OPERATION;
    }
    match format {
        0x822e => 12, // R32F
        0x8230 => 13, // RG32F
        0x8814 => 9,  // RGBA32F
        _ => -INVALID_ENUM,
    }
}
