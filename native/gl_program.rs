// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! GL program linking and reflection. The context guard serializes access to
//! shader rows and program storage. C owns every array, including the arrays
//! allocated here through its zeroing allocator, and releases them on relink.
use crate::{
    gl_shader::{Attr, Shader},
    gl_uniform::{Block, Member, Uniform, name, table},
};
use std::{
    ffi::{CStr, c_char, c_void},
    mem::offset_of,
    ptr, slice,
};

type Allocate = unsafe extern "C" fn(usize) -> *mut c_void;
const INVALID_VALUE: u32 = 0x501;
const OUT_OF_MEMORY: u32 = 0x505;
const UNITS: usize = 96;

unsafe extern "C" {
    fn realloc(p: *mut c_void, size: usize) -> *mut c_void;
    fn strdup(s: *const c_char) -> *mut c_char;
}

#[repr(C)]
struct Binding {
    name: *mut c_char,
    index: i32,
}

#[repr(C)]
struct Program {
    stages: [*const Shader; 2],
    uniforms: *mut Uniform,
    blocks: *mut Block,
    members: *mut Member,
    bindings: *mut Binding,
    map: *mut [i8; 16],
    log: *const c_char,
    nu: i32,
    nb: i32,
    nm: i32,
    nbind: i32,
    linked: i32,
    validated: i32,
    deleted: i32,
    attached: [u32; 3],
}

const _: () = {
    assert!(size_of::<Binding>() == 16 && offset_of!(Binding, index) == 8);
    assert!(size_of::<Program>() == 104 && offset_of!(Program, nu) == 64);
    assert!(offset_of!(Program, attached) == 92);
};

impl Program {
    fn attributes(&self) -> &[Attr] {
        if self.linked == 0 {
            return &[];
        }
        unsafe {
            let vs = &*self.stages[0];
            table(vs.a, vs.na)
        }
    }

    fn uniforms(&self) -> &[Uniform] {
        unsafe { table(self.uniforms, self.nu) }
    }
}

fn copy_name<const N: usize>(dst: &mut [u8; N], src: &[u8; N]) {
    let len = name(src).len().min(N - 1);
    dst[..len].copy_from_slice(&src[..len]);
    dst[len] = 0;
}

// Objective-C retains the encoder and all Metal objects. An encoder error
// leaves the program's first-stage tables available for queries and cleanup.
// Allow an Objective-C exception to propagate through this callback frame.
type Encoder = unsafe extern "C-unwind" fn(*mut c_void, usize, i32) -> i32;

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_gl_program_build(
    view: *mut Program,
    buffers: *mut *mut u8,
    context: *mut c_void,
    encoder: Encoder,
    alloc: Allocate,
    reason: *mut *const c_char,
) -> i32 {
    let p = unsafe { &mut *view };
    let stages = p.stages.map(|stage| unsafe { &*stage });
    // Each declaration can introduce at most one linked uniform. The
    // shader parser bounds the row counts and zalloc supplies zeroed rows.
    let capacity = stages
        .iter()
        .fold(1usize, |n, s| n + s.nu as usize + s.nt as usize);
    p.uniforms = unsafe { alloc(capacity * size_of::<Uniform>()).cast() };
    for (stage, info) in stages.into_iter().enumerate() {
        if info.nargs != 0 && unsafe { encoder(context, stage, info.arg_slot) } == 0 {
            unsafe { reason.write(info.key.as_ptr().cast()) };
            return 1;
        }
        let Ok(size) = usize::try_from(info.ub_size) else {
            unsafe { reason.write(info.key.as_ptr().cast()) };
            return 2;
        };
        unsafe {
            buffers.add(stage).write(alloc(size + 16).cast());
            p.nu = feo_gl_program_merge(p.uniforms, p.nu, info, stage);
        }
    }
    let conflict = unsafe { feo_gl_program_link(view, alloc) };
    if conflict.is_null() {
        0
    } else {
        unsafe { reason.write(conflict) };
        3
    }
}

// p->u is zero initialized and has room for every declaration across both
// stages. Merging the stages separately preserves the vertex-only partial
// state when creating the second Metal argument encoder fails.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_program_merge(
    uniforms: *mut Uniform,
    count: i32,
    info: *const Shader,
    stage: usize,
) -> i32 {
    let info = unsafe { &*info };
    let fields = unsafe { table(info.u, info.nu) };
    let samplers = unsafe { table(info.t, info.nt) };
    let mut n = count as usize;
    let rows = unsafe { slice::from_raw_parts_mut(uniforms, n + fields.len() + samplers.len()) };
    for (i, key) in fields
        .iter()
        .map(|f| &f.name)
        .chain(samplers.iter().map(|s| &s.name))
        .enumerate()
    {
        let key_bytes = name(key);
        let row = match rows[..n].iter().position(|u| name(&u.name) == key_bytes) {
            Some(index) => &mut rows[index],
            None => {
                let row = &mut rows[n];
                n += 1;
                copy_name(&mut row.name, key);
                row.offset = [-1; 2];
                row.slot = [-1; 2];
                row.sampler = [-1; 2];
                row.unit = -1;
                row
            }
        };
        if let Some(f) = fields.get(i) {
            row.kind = f.ty;
            row.count = f.count;
            row.offset[stage] = i32::from(f.off);
            row.stride[stage] = f.stride;
        } else {
            let s = &samplers[i - fields.len()];
            row.kind = s.ty;
            row.slot[stage] = i32::from(s.slot);
            row.sampler[stage] = s.sampler;
            row.sampler_count[stage] = s.count.max(1);
            row.count = row.count.max(s.count);
            if s.unit >= 0 {
                row.unit = s.unit;
            }
        }
    }
    n as i32
}

fn assign_locations(uniforms: &mut [Uniform], alloc: Allocate) {
    let mut next = 1i32;
    for row in uniforms {
        row.location = next;
        next = next.wrapping_add(i32::from(row.count.max(1)));
        if !row.sampler() {
            continue;
        }
        if row.count != 0 {
            let n = usize::from(row.count);
            row.units = unsafe { alloc(n * size_of::<i32>()).cast() };
            if row.unit >= 0 {
                for k in 0..n {
                    unsafe { row.units.add(k).write(row.unit.wrapping_add(k as i32)) };
                }
            }
        }
        row.unit = row.unit.max(0);
    }
}

fn attribute_map(attrs: &[Attr], bindings: &[Binding]) -> [i8; 16] {
    let mut map = std::array::from_fn(|i| i as i8);
    let mut used = 0u16;
    // Reserve every explicitly selected location before assigning the
    // remaining inputs. An unbound input starts at its Metal slot.
    let binding = |a: &Attr| {
        let key = name(&a.name);
        bindings
            .iter()
            .find(|b| unsafe { CStr::from_ptr(b.name) }.to_bytes() == key)
    };
    for attr in attrs {
        if let Some(b) = binding(attr) {
            map[attr.slot as usize] = b.index as i8;
            used |= 1 << b.index;
        }
    }
    for attr in attrs {
        if binding(attr).is_some() {
            continue;
        }
        let mut slot = attr.slot;
        for _ in 0..16 {
            if used & (1 << slot) == 0 {
                break;
            }
            slot = (slot + 1) % 16;
        }
        map[attr.slot as usize] = slot as i8;
        used |= 1 << slot;
    }
    map
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_program_link(view: *mut Program, alloc: Allocate) -> *const c_char {
    let p = unsafe { &mut *view };
    let stages = p.stages.map(|s| unsafe { &*s });
    assign_locations(
        unsafe { slice::from_raw_parts_mut(p.uniforms, p.nu as usize) },
        alloc,
    );
    unsafe {
        p.map.write(attribute_map(
            table(stages[0].a, stages[0].na),
            table(p.bindings, p.nbind),
        ));
    }

    // A block has one binding even when its stage-local argument slots
    // differ. Preserve partial output on conflicts for post-link queries.
    let capacity = stages[0].nb as usize + stages[1].nb as usize + 1;
    p.blocks = unsafe { alloc(capacity * size_of::<Block>()).cast() };
    let blocks = unsafe { slice::from_raw_parts_mut(p.blocks, capacity) };
    for (stage, s) in stages.iter().enumerate() {
        for b in unsafe { table(s.b, s.nb) } {
            let n = p.nb as usize;
            let key = name(&b.name);
            let row = match blocks[..n].iter().position(|x| name(&x.name) == key) {
                Some(index) => &mut blocks[index],
                None => {
                    let row = &mut blocks[n];
                    p.nb += 1;
                    copy_name(&mut row.name, &b.name);
                    row.slot = [-1; 2];
                    row.binding = -1;
                    row
                }
            };
            if b.binding >= 0 {
                if row.binding >= 0 && row.binding != b.binding {
                    return b.name.as_ptr().cast();
                }
                row.binding = b.binding;
            }
            row.slot[stage] = i32::from(b.slot);
            row.size = row.size.max(b.size);
        }
    }
    let blocks = &mut blocks[..p.nb as usize];
    for row in &mut *blocks {
        row.binding = row.binding.max(0);
    }

    let capacity = stages[0].nm as usize + stages[1].nm as usize + 1;
    p.members = unsafe { alloc(capacity * size_of::<Member>()).cast() };
    let members = unsafe { slice::from_raw_parts_mut(p.members, capacity) };
    for (stage, s) in stages.iter().enumerate() {
        for m in unsafe { table(s.m, s.nm) } {
            let Some(block) = blocks
                .iter()
                .rposition(|b| b.slot[stage] == i32::from(m.slot))
            else {
                continue;
            };
            let n = p.nm as usize;
            let key = name(&m.name);
            if members[..n]
                .iter()
                .any(|x| x.block == block as i32 && name(&x.name) == key)
            {
                continue;
            }
            let row = &mut members[n];
            copy_name(&mut row.name, &m.name);
            row.block = block as i32;
            row.offset = m.off;
            row.count = m.count;
            row.stride = m.stride;
            row.matrix_stride = m.matrix_stride;
            row.kind = m.ty;
            row.row_major = m.row_major;
            p.nm += 1;
        }
    }
    ptr::null()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_program_bind(
    bindings: *mut *mut Binding,
    n: *mut i32,
    capacity: *mut i32,
    index: u32,
    key: *const c_char,
) -> u32 {
    if index >= 16 {
        return INVALID_VALUE;
    }
    if key.is_null() {
        return 0;
    }
    // Location count is bounded, but the number of names bound before
    // linking is not. Use the renderer's C allocator for later prog_free.
    unsafe {
        let n = &mut *n;
        let capacity = &mut *capacity;
        let bindings = &mut *bindings;
        let key = CStr::from_ptr(key);
        if let Some(i) = table(*bindings, *n)
            .iter()
            .position(|b| CStr::from_ptr(b.name) == key)
        {
            (*(*bindings).add(i)).index = index as i32;
            return 0;
        }
        if *n == *capacity {
            let Some(cap) = n.checked_mul(2) else {
                return OUT_OF_MEMORY;
            };
            let cap = cap.max(8);
            let storage = realloc((*bindings).cast(), cap as usize * size_of::<Binding>());
            if storage.is_null() {
                return OUT_OF_MEMORY;
            }
            *bindings = storage.cast();
            *capacity = cap;
        }
        let key = strdup(key.as_ptr());
        if key.is_null() {
            return OUT_OF_MEMORY;
        }
        (*bindings).add(*n as usize).write(Binding {
            name: key,
            index: index as i32,
        });
        *n += 1;
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_program_validate(p: Program) -> *const c_char {
    if p.linked == 0 {
        return c"program has no linked executable".as_ptr();
    }
    let mut types = [0_u8; UNITS];
    let mut counts = [0_usize; 2];
    for row in p.uniforms().iter().filter(|row| row.sampler()) {
        let units = if row.count == 0 {
            slice::from_ref(&row.unit)
        } else {
            unsafe { table(row.units, i32::from(row.count)) }
        };
        for unit in units {
            let Some(kind) = types.get_mut(*unit as usize) else {
                return c"sampler unit is outside GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS".as_ptr();
            };
            if *kind != 0 && *kind != row.kind {
                return c"samplers of different types use the same texture unit".as_ptr();
            }
            *kind = row.kind;
        }
        for (count, n) in counts.iter_mut().zip(row.sampler_count) {
            *count += usize::from(n);
        }
    }
    if counts[0] > 16 || counts[1] > 32 || counts.iter().sum::<usize>() > UNITS {
        return c"active samplers exceed the texture image unit limits".as_ptr();
    }
    ptr::null()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_program_query(
    p: Program,
    capture: i32,
    property: u32,
    out: *mut i32,
) -> i32 {
    let mut known = 1;
    let value = match property {
        0x8b82 => i32::from(capture == 0 || p.linked != 0), // LINK_STATUS
        0x8b83 => p.validated,
        0x8b84 => {
            let len = unsafe { CStr::from_ptr(p.log) }.to_bytes().len();
            if len == 0 { 0 } else { len as i32 + 1 }
        }
        0x8b85 => p.attached.iter().filter(|&&id| id != 0).count() as i32,
        0x8b86 => p.nu + p.nm,
        0x8b87 => {
            let size = |n: &[u8], count| name(n).len() + if count == 0 { 1 } else { 4 };
            let fields = p.uniforms().iter().map(|u| size(&u.name, u.count));
            let members = unsafe { table(p.members, p.nm) }
                .iter()
                .map(|m| size(&m.name, m.count));
            fields.chain(members).max().unwrap_or(0) as i32
        }
        0x8a35 => unsafe { table(p.blocks, p.nb) }
            .iter()
            .map(|b| name(&b.name).len() + 1)
            .max()
            .unwrap_or(0) as i32,
        0x8a36 => p.nb,
        0x8b89 => p.attributes().len() as i32,
        0x8b8a => p
            .attributes()
            .iter()
            .map(|a| name(&a.name).len() + 1)
            .max()
            .unwrap_or(0) as i32,
        0x8b80 => p.deleted,
        _ => {
            known = 0;
            0
        }
    };
    unsafe { out.write_unaligned(value) };
    known
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_program_location(p: Program, key: *const c_char) -> i32 {
    if p.linked == 0 || key.is_null() {
        return -1;
    }
    let key = unsafe { CStr::from_ptr(key) }.to_bytes();
    p.attributes()
        .iter()
        .find(|a| name(&a.name) == key)
        .map_or(-1, |a| i32::from(unsafe { (*p.map)[a.slot as usize] }))
}

unsafe fn text(bytes: &[u8], size: i32, len: *mut i32, dst: *mut c_char) {
    let n = if size > 0 && !dst.is_null() {
        let n = bytes.len().min(size as usize - 1);
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), dst.cast(), n);
            dst.add(n).write(0);
        }
        n as i32
    } else {
        0
    };
    if !len.is_null() {
        unsafe { len.write_unaligned(n) };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_program_attribute(
    p: Program,
    index: u32,
    size: i32,
    len: *mut i32,
    count: *mut i32,
    kind: *mut u32,
    dst: *mut c_char,
    enums: *const u32,
) -> u32 {
    let Some(attr) = p.attributes().get(index as usize) else {
        return INVALID_VALUE;
    };
    if size < 0 {
        return INVALID_VALUE;
    }
    unsafe {
        text(name(&attr.name), size, len, dst);
        if !count.is_null() {
            count.write_unaligned(1);
        }
        if !kind.is_null() {
            kind.write_unaligned(enums.add(attr.ty as usize).read());
        }
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_program_shader_query(
    kind: u32,
    len: usize,
    compiled: i32,
    deleted: i32,
    capture: i32,
    property: u32,
    out: *mut i32,
) -> i32 {
    let mut known = 1;
    let value = match property {
        0x8b81 => i32::from(capture == 0 || compiled != 0),
        0x8b84 => 0,
        0x8b4f => kind as i32,
        0x8b88 => {
            if len == 0 {
                0
            } else {
                (len as i32).wrapping_add(1)
            }
        }
        0x8b80 => deleted,
        _ => {
            known = 0;
            0
        }
    };
    unsafe { out.write_unaligned(value) };
    known
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_program_text(
    src: *const c_char,
    size: i32,
    len: *mut i32,
    dst: *mut c_char,
) -> u32 {
    if size < 0 {
        return INVALID_VALUE;
    }
    let bytes = if src.is_null() || size == 0 || dst.is_null() {
        &[][..]
    } else {
        unsafe { CStr::from_ptr(src) }.to_bytes()
    };
    unsafe { text(bytes, size, len, dst) };
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_program_source(
    count: i32,
    strings: *const *const c_char,
    lengths: *const i32,
    len: *mut usize,
    alloc: Allocate,
) -> *mut c_char {
    let part = |i: usize| unsafe {
        let src = strings.add(i).read_unaligned();
        let n = if lengths.is_null() {
            -1
        } else {
            lengths.add(i).read_unaligned()
        };
        let size = usize::try_from(n).unwrap_or_else(|_| CStr::from_ptr(src).to_bytes().len());
        (src, size)
    };
    // Explicit lengths can include embedded NUL bytes. Keep the concatenated
    // storage but expose only the prefix that the compiler will consume.
    let Some(size) = (0..count as usize).try_fold(1usize, |n, i| n.checked_add(part(i).1)) else {
        return ptr::null_mut();
    };
    if size > isize::MAX as usize {
        return ptr::null_mut();
    }
    let data = unsafe { alloc(size).cast::<c_char>() };
    let mut at = 0;
    for i in 0..count as usize {
        let (src, n) = part(i);
        if n > 0 {
            unsafe { ptr::copy_nonoverlapping(src, data.add(at), n) };
            at += n;
        }
    }
    unsafe { len.write(CStr::from_ptr(data).to_bytes().len()) };
    data
}
