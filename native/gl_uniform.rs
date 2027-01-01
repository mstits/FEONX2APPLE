// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! GL uniform reflection and transfers. Program storage belongs to the
//! renderer. The GL context guard keeps a program and its arrays live and
//! exclusively accessible until the call returns. No pointers are retained.
use std::{
    ffi::{CStr, c_char, c_void},
    mem::{offset_of, size_of},
    ptr, slice,
};

const INVALID_ENUM: u32 = 0x500;
const INVALID_VALUE: u32 = 0x501;
const INVALID_OPERATION: u32 = 0x502;
const UNSUPPORTED: u32 = u32::MAX;
const INT: u32 = 0x1404;
const FLOAT: u32 = 0x1406;

#[repr(C)]
pub(crate) struct Uniform {
    pub(crate) name: [u8; 48],
    pub(crate) kind: u8,
    pub(crate) count: u16,
    pub(crate) offset: [i32; 2],
    pub(crate) stride: [u16; 2],
    pub(crate) slot: [i32; 2],
    pub(crate) sampler: [i32; 2],
    pub(crate) sampler_count: [u16; 2],
    pub(crate) unit: i32,
    pub(crate) units: *mut i32,
    pub(crate) location: i32,
}

#[repr(C)]
pub(crate) struct Block {
    pub(crate) name: [u8; 48],
    pub(crate) slot: [i32; 2],
    pub(crate) size: u32,
    pub(crate) binding: i32,
}

#[repr(C)]
pub(crate) struct Member {
    pub(crate) name: [u8; 96],
    pub(crate) block: i32,
    pub(crate) offset: u32,
    pub(crate) count: u16,
    pub(crate) stride: u16,
    pub(crate) matrix_stride: u16,
    pub(crate) kind: u8,
    pub(crate) row_major: u8,
}

// Pass only the plain data needed here. In particular, Rust never borrows
// the Objective-C objects or assumes the layout of prog_t or shinfo.
#[repr(C)]
struct Program {
    uniforms: *mut Uniform,
    blocks: *mut Block,
    members: *const Member,
    types: *const [u32; 30],
    buffers: [*mut u8; 2],
    generation: *mut u64,
    linked: i32,
    nu: i32,
    nb: i32,
    nm: i32,
    size: [i32; 2],
}

const _: () = {
    assert!(size_of::<Program>() == 80 && offset_of!(Program, size) == 72);
    assert!(size_of::<Uniform>() == 104 && offset_of!(Uniform, location) == 96);
    assert!(offset_of!(Uniform, offset) == 52 && offset_of!(Uniform, unit) == 84);
    assert!(size_of::<Block>() == 64 && offset_of!(Block, binding) == 60);
    assert!(size_of::<Member>() == 112 && offset_of!(Member, count) == 104);
};

pub(crate) fn name(bytes: &[u8]) -> &[u8] {
    &bytes[..bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len())]
}

/// The renderer can supply NULL for an empty or unlinked table.
///
/// # Safety
/// For a positive count, the renderer keeps that many initialized records
/// alive and immutable for the duration of the returned borrow.
pub(crate) unsafe fn table<'a, T>(ptr: *const T, count: i32) -> &'a [T] {
    if count <= 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(ptr, count as usize) }
    }
}

struct Active<'a> {
    name: &'a [u8],
    count: u16,
    kind: u8,
    member: Option<&'a Member>,
}

impl Program {
    fn buffer_len(&self, stage: usize) -> Option<usize> {
        // shinfo stores the reflected byte count as a signed int. Reject
        // oversized rows before adding the renderer's trailing 16 bytes.
        usize::try_from(self.size[stage]).ok()?.checked_add(16)
    }

    fn uniforms(&self) -> &[Uniform] {
        unsafe { table(self.uniforms, self.nu) }
    }

    fn members(&self) -> &[Member] {
        unsafe { table(self.members, self.nm) }
    }

    fn blocks(&self) -> &[Block] {
        unsafe { table(self.blocks, self.nb) }
    }

    fn gl_type(&self, kind: u8) -> u32 {
        unsafe { (*self.types)[kind as usize] }
    }

    fn active(&self, index: u32) -> Option<Active<'_>> {
        if self.linked == 0 {
            return None;
        }
        if let Some(u) = self.uniforms().get(index as usize) {
            return Some(Active {
                name: name(&u.name),
                count: u.count,
                kind: u.kind,
                member: None,
            });
        }
        let m = self.members().get(index as usize - self.nu as usize)?;
        Some(Active {
            name: name(&m.name),
            count: m.count,
            kind: m.kind,
            member: Some(m),
        })
    }

    fn find(&self, location: i32) -> Option<(usize, usize)> {
        if self.linked == 0 || location < 1 {
            return None;
        }
        self.uniforms().iter().enumerate().find_map(|(i, u)| {
            let element = location.wrapping_sub(u.location) as usize;
            (element < u.count.max(1) as usize).then_some((i, element))
        })
    }
}

// Report the copied length, excluding the terminator. Uniform and member
// names fit with the optional suffix in the original 128-byte scratch buffer.
unsafe fn output_name(src: &[u8], array: bool, size: i32, len: *mut i32, dst: *mut c_char) {
    let mut copied = 0;
    if size > 0 && !dst.is_null() {
        let capacity = size as usize - 1;
        copied = capacity.min(src.len());
        unsafe { ptr::copy_nonoverlapping(src.as_ptr(), dst.cast(), copied) };
        if array {
            let extra = (capacity - copied).min(3);
            unsafe { ptr::copy_nonoverlapping(b"[0]".as_ptr(), dst.add(copied).cast(), extra) };
            copied += extra;
        }
        unsafe { dst.add(copied).write(0) };
    }
    if !len.is_null() {
        unsafe { len.write_unaligned(copied as i32) };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_uniform_active(
    program: Program,
    index: u32,
    size: i32,
    len: *mut i32,
    count: *mut i32,
    kind: *mut u32,
    dst: *mut c_char,
    name_only: i32,
) -> u32 {
    if name_only != 0 && size < 0 {
        return INVALID_VALUE;
    }
    let Some(row) = program.active(index) else {
        if name_only != 0 {
            return INVALID_VALUE;
        }
        unsafe { output_name(&[], false, size, len, dst) };
        return 0;
    };
    unsafe {
        output_name(row.name, row.count != 0, size, len, dst);
        if !count.is_null() {
            count.write_unaligned(i32::from(row.count.max(1)));
        }
        if !kind.is_null() {
            kind.write_unaligned(program.gl_type(row.kind));
        }
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_uniform_indices(
    program: Program,
    count: i32,
    names: *const *const c_char,
    indices: *mut u32,
) -> u32 {
    if count < 0 {
        return INVALID_VALUE;
    }
    for k in 0..count as usize {
        unsafe { indices.add(k).write_unaligned(u32::MAX) };
        if program.linked == 0 || names.is_null() {
            continue;
        }
        let key = unsafe { names.add(k).read_unaligned() };
        if key.is_null() {
            continue;
        }
        let bytes = unsafe { CStr::from_ptr(key) }.to_bytes();
        let key = &bytes[..bytes.len().min(127)];
        let base = key.strip_suffix(b"[0]");
        let found = (0..(program.nu + program.nm) as u32).find(|&i| {
            program.active(i).is_some_and(|row| {
                row.name == base.unwrap_or(key) && (base.is_none() || row.count != 0)
            })
        });
        if let Some(i) = found {
            unsafe { indices.add(k).write_unaligned(i) };
        }
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_uniform_properties(
    program: Program,
    count: i32,
    indices: *const u32,
    property: u32,
    out: *mut i32,
) -> u32 {
    if count < 0 {
        return INVALID_VALUE;
    }
    if !(0x8a37..=0x8a3e).contains(&property) {
        // Atomic counter buffers are unsupported but are a valid GL query.
        return if property == 0x92da {
            UNSUPPORTED
        } else {
            INVALID_ENUM
        };
    }
    let row = |i: usize| program.active(unsafe { indices.add(i).read_unaligned() });
    // Any invalid index rejects the entire query before writing output.
    if (0..count as usize).any(|i| row(i).is_none()) {
        return INVALID_VALUE;
    }
    for i in 0..count as usize {
        let Some(row) = row(i) else {
            return INVALID_VALUE;
        };
        let m = row.member;
        let value = match property {
            0x8a37 => program.gl_type(row.kind) as i32,
            0x8a38 => i32::from(row.count.max(1)),
            0x8a39 => row.name.len() as i32 + if row.count != 0 { 4 } else { 1 },
            0x8a3a => m.map_or(-1, |m| m.block),
            0x8a3b => m.map_or(-1, |m| m.offset as i32),
            0x8a3c => m.map_or(-1, |m| if m.count == 0 { 0 } else { i32::from(m.stride) }),
            0x8a3d => m.map_or(-1, |m| i32::from(m.matrix_stride)),
            _ => m.map_or(0, |m| i32::from(m.row_major)),
        };
        unsafe { out.add(i).write_unaligned(value) };
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_uniform_precision(precision: u32, range: *mut i32, bits: *mut i32) {
    let float = precision <= 0x8df2;
    unsafe {
        if !range.is_null() {
            range.write_unaligned(if float { 127 } else { 31 });
            range.add(1).write_unaligned(if float { 127 } else { 30 });
        }
        if !bits.is_null() {
            bits.write_unaligned(if float { 23 } else { 0 });
        }
    }
}

unsafe extern "C" {
    fn atoi(text: *const c_char) -> i32;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_uniform_location(program: Program, key: *const c_char) -> i32 {
    if program.linked == 0 || key.is_null() {
        return -1;
    }
    let bytes = unsafe { CStr::from_ptr(key) }.to_bytes();
    let mut field = &bytes[..bytes.len().min(63)];
    let mut element = 0;
    // Only a final subscript selects an array element. Keep lights[1].color
    // intact and preserve atoi's treatment of malformed numeric prefixes.
    if field.ends_with(b"]")
        && let Some(i) = field.iter().rposition(|&b| b == b'[')
    {
        element = unsafe { atoi(key.add(i + 1)) };
        field = &field[..i];
    }
    program
        .uniforms()
        .iter()
        .find(|u| name(&u.name) == field)
        .filter(|u| (0..i32::from(u.count.max(1))).contains(&element))
        .map_or(-1, |u| u.location.wrapping_add(element))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_uniform_block_index(program: Program, key: *const c_char) -> u32 {
    if program.linked == 0 || key.is_null() {
        return u32::MAX;
    }
    let key = unsafe { CStr::from_ptr(key) }.to_bytes();
    program
        .blocks()
        .iter()
        .position(|b| name(&b.name) == key)
        .map_or(u32::MAX, |i| i as u32)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_uniform_bind(program: Program, index: u32, binding: u32) -> u32 {
    if index >= program.nb as u32 || binding >= 72 {
        return INVALID_VALUE;
    }
    unsafe { (*program.blocks.add(index as usize)).binding = binding as i32 };
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_uniform_block_name(
    program: Program,
    index: u32,
    size: i32,
    len: *mut i32,
    dst: *mut c_char,
) -> u32 {
    let Some(block) = program.blocks().get(index as usize) else {
        return INVALID_VALUE;
    };
    if size < 0 {
        return INVALID_VALUE;
    }
    unsafe { output_name(name(&block.name), false, size, len, dst) };
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_uniform_block_property(
    program: Program,
    index: u32,
    property: u32,
    out: *mut i32,
) -> u32 {
    let Some(block) = program.blocks().get(index as usize) else {
        return INVALID_VALUE;
    };
    let value = match property {
        0x8a3f => block.binding,
        0x8a40 => block.size as i32,
        0x8a41 => name(&block.name).len() as i32 + 1,
        0x8a42 | 0x8a43 => {
            let mut n = 0;
            for (j, member) in program.members().iter().enumerate() {
                if member.block == index as i32 {
                    if property == 0x8a43 {
                        unsafe { out.add(n).write_unaligned(program.nu + j as i32) };
                    }
                    n += 1;
                }
            }
            if property == 0x8a43 {
                return 0;
            }
            n as i32
        }
        0x8a44 => i32::from(block.slot[0] >= 0),
        0x8a46 => i32::from(block.slot[1] >= 0),
        _ => return UNSUPPORTED,
    };
    unsafe { out.write_unaligned(value) };
    0
}

impl Uniform {
    pub(crate) fn sampler(&self) -> bool {
        matches!(self.kind, 22..=28)
    }

    fn integer(&self) -> bool {
        matches!(self.kind, 4..=12)
    }

    fn shape(&self) -> (usize, usize) {
        // Columns, rows in the pinned linked shader table's type order.
        match self.kind {
            0..=11 => (1, (self.kind % 4 + 1) as usize),
            13 => (2, 2),
            14 => (3, 3),
            15 => (4, 4),
            16 => (2, 3),
            17 => (2, 4),
            18 => (3, 2),
            19 => (3, 4),
            20 => (4, 2),
            21 => (4, 3),
            _ => (1, 1),
        }
    }

    fn step(&self, stage: usize, width: usize) -> usize {
        match self.stride[stage] {
            0 => width,
            n => usize::from(n),
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_uniform_write(
    program: Program,
    location: i32,
    count: i32,
    src: *const c_void,
    components: usize,
    input: u32,
    transpose: i32,
    columns: usize,
    checked: i32,
) -> u32 {
    // Only glProgramUniform* reports invalid targets. The ordinary setters
    // silently ignore missing locations and nonpositive counts.
    if checked != 0 {
        if program.linked == 0 {
            return INVALID_OPERATION;
        }
        if count < 0 {
            return INVALID_VALUE;
        }
        if location == -1 {
            return 0;
        }
    }
    let Some((i, first)) = program.find(location) else {
        return if checked != 0 { INVALID_OPERATION } else { 0 };
    };
    if count <= 0 || src.is_null() {
        return 0;
    }
    let u = unsafe { &mut *program.uniforms.add(i) };
    let mut count = (count as usize).min(u.count.max(1) as usize - first);
    if u.sampler() {
        if input != FLOAT && components == 1 {
            let units = if u.count == 0 {
                &raw mut u.unit
            } else {
                u.units
            };
            unsafe {
                ptr::copy_nonoverlapping(src.cast::<u8>(), units.add(first).cast(), count * 4)
            };
        }
        return 0;
    }

    // Signed vector setters coerce to the declared class, up to the
    // original 64-scalar limit. Unsigned setters and matrices copy bits.
    let mut converted;
    let mut src = src.cast::<u8>();
    if columns == 0 && ((input == INT && !u.integer()) || (input == FLOAT && u.integer())) {
        converted = [0u32; 64];
        count = count.min(converted.len() / components);
        for (k, value) in converted[..count * components].iter_mut().enumerate() {
            let bits = unsafe { src.cast::<u32>().add(k).read_unaligned() };
            *value = if input == INT {
                (bits as i32 as f32).to_bits()
            } else {
                f32::from_bits(bits) as i32 as u32
            };
        }
        src = converted.as_ptr().cast();
    }

    let width = columns.max(1) * 16;
    let rows = components / columns.max(1);
    let (cols, height) = u.shape();
    let bytes = components.min(cols * height) * 4;
    for stage in 0..2 {
        let Ok(offset) = usize::try_from(u.offset[stage]) else {
            continue;
        };
        let step = u.step(stage, width);
        let Some(limit) = program.buffer_len(stage) else {
            continue;
        };
        for k in 0..count {
            let start = offset + (first + k) * step;
            if start + width > limit {
                break;
            }
            unsafe {
                let dst = program.buffers[stage].add(start);
                let data = src.add(k * components * 4);
                if columns == 0 {
                    ptr::copy_nonoverlapping(data, dst, bytes);
                } else {
                    // std140 stores even short matrix columns 16 bytes apart.
                    for c in 0..columns {
                        let column = dst.add(c * 16);
                        if transpose == 0 {
                            ptr::copy_nonoverlapping(data.add(c * rows * 4), column, rows * 4);
                        } else {
                            for r in 0..rows {
                                let bits = data.cast::<u32>().add(r * columns + c).read_unaligned();
                                column.cast::<u32>().add(r).write_unaligned(bits);
                            }
                        }
                    }
                }
            }
        }
        // Even a present stage whose entire write was clipped is dirty.
        let generation = unsafe { program.generation.add(stage) };
        unsafe { generation.write(generation.read().wrapping_add(1)) };
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_uniform_read(
    program: Program,
    location: i32,
    dst: *mut c_void,
    integer: i32,
) {
    let Some((i, element)) = program.find(location) else {
        return;
    };
    let u = &program.uniforms()[i];
    let integer = integer != 0;
    let dst = dst.cast::<u32>();
    if u.sampler() {
        let unit = if u.count == 0 {
            u.unit
        } else {
            unsafe { u.units.add(element).read() }
        };
        unsafe {
            dst.write_unaligned(if integer {
                unit as u32
            } else {
                (unit as f32).to_bits()
            })
        };
        return;
    }
    let Some(stage) = u.offset.iter().position(|&off| off >= 0) else {
        return;
    };
    let (columns, rows) = u.shape();
    let start = u.offset[stage] as usize + element * u.step(stage, columns * 16);
    let Some(limit) = program.buffer_len(stage) else {
        return;
    };
    if start + (columns - 1) * 16 + rows * 4 > limit {
        return;
    }
    for c in 0..columns {
        let column = unsafe { program.buffers[stage].add(start + c * 16).cast::<u32>() };
        for r in 0..rows {
            let word = unsafe { column.add(r).read_unaligned() };
            let value = if integer == u.integer() {
                word
            } else if integer {
                f32::from_bits(word) as i32 as u32
            } else {
                (word as i32 as f32).to_bits()
            };
            unsafe { dst.add(c * rows + r).write_unaligned(value) };
        }
    }
}
