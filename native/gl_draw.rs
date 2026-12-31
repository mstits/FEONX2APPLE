// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! OpenGL draw planning, index expansion and client vertex arrays. The host
//! invokes each span synchronously and keeps the encoder and arena alive.
use std::{ffi::c_void, mem::MaybeUninit, ptr, slice};

const UNSIGNED_SHORT: u32 = 0x1403;
const UNSIGNED_INT: u32 = 0x1405;

#[repr(C)]
struct Request {
    indices: *const u8,
    contents: *const u8,
    length: usize,
    mode: u32,
    base: i32,
    count: i32,
    instances: i32,
    ty: u32,
    restart_index: u32,
    indexed: u8,
    buffered: u8,
    restart: u8,
    fixed: u8,
}

// Metal primitive values are asserted against the SDK in the adapter.
#[repr(u32)]
#[derive(Clone, Copy)]
enum Conversion {
    Native,
    Loop,
    Fan,
    Quads,
}

#[repr(C)]
struct Span {
    src: *const u8,
    offset: usize,
    allocation: usize,
    lo: i64,
    hi: i64,
    mode: u32,
    base: i32,
    count: u32,
    instances: i32,
    primitive: u32,
    conversion: Conversion,
    width: usize,
}

impl Span {
    // A client index array or buffer offset need not be naturally aligned.
    #[inline]
    unsafe fn index(&self, i: usize) -> u32 {
        unsafe {
            match self.width {
                4 => self.src.cast::<u32>().add(i).read_unaligned(),
                2 => self.src.cast::<u16>().add(i).read_unaligned().into(),
                1 => self.src.add(i).read().into(),
                _ => (self.base as u32).wrapping_add(i as u32),
            }
        }
    }

    // Scan only for client attributes, once per draw even with many attributes.
    unsafe fn bounds(&mut self) -> (i64, i64) {
        if self.lo == self.hi {
            let (mut min, mut max) = (u32::MAX, 0);
            for i in 0..self.count as usize {
                let x = unsafe { self.index(i) };
                min = min.min(x);
                max = max.max(x);
            }
            self.lo = i64::from(self.base) + i64::from(min);
            self.hi = i64::from(self.base) + i64::from(max) + 1;
        }
        (self.lo, self.hi)
    }
}

type Emit = unsafe extern "C" fn(*mut c_void, *mut Span);

// The renderer lends a readable Request and valid client data until the last
// callback returns. Only live, non-empty runs reach setup or the encoder.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_draw_submit(
    request: *const Request,
    buffer: *mut c_void,
    emit: Emit,
) -> i32 {
    let req = unsafe { &*request };
    if req.count <= 0 || req.instances <= 0 {
        return 0;
    }
    let count = req.count as usize;
    let width = match (req.indexed, req.ty) {
        (0, _) => 0,
        (_, UNSIGNED_INT) => 4,
        (_, UNSIGNED_SHORT) => 2,
        _ => 1,
    };
    let offset = req.indices as usize;
    let src = if req.buffered != 0 {
        if req.contents.is_null() || offset > req.length || count * width > req.length - offset {
            return 1;
        }
        unsafe { req.contents.add(offset) }
    } else {
        if width != 0 && req.indices.is_null() {
            return 2;
        }
        req.indices
    };
    let (primitive, conversion) = match req.mode {
        0 => (0, Conversion::Native), // points
        1 => (1, Conversion::Native), // lines
        2 => (2, Conversion::Loop),
        3 => (2, Conversion::Native), // line strip
        4 => (3, Conversion::Native), // triangles
        5 => (4, Conversion::Native), // triangle strip
        6 => (3, Conversion::Fan),
        7 => (3, Conversion::Quads),
        _ => (u32::MAX, Conversion::Native),
    };
    let indices = Span {
        src,
        offset,
        allocation: 0,
        lo: 0,
        hi: 0,
        mode: req.mode,
        base: req.base,
        count: count as u32,
        instances: req.instances,
        primitive,
        conversion,
        width,
    };
    let submit = |first: usize, end: usize| {
        if primitive == u32::MAX {
            return 3;
        }
        let count = end - first;
        let delta = first * width;
        let offset = offset.wrapping_add(delta);
        let direct = width == 0 || (width > 1 && req.buffered != 0 && offset.is_multiple_of(4));
        let allocation = match conversion {
            Conversion::Native if direct => 0,
            Conversion::Native => count * 4 + 16,
            _ => count * 24 + 16,
        };
        // arena_alloc rounds to 256 and sizes Metal buffers in uint32_t.
        if allocation > u32::MAX as usize - 255 {
            return 4;
        }
        let mut span = Span {
            src: src.wrapping_add(delta),
            offset,
            allocation,
            lo: i64::from(req.base),
            hi: i64::from(req.base) + if width == 0 { count as i64 } else { 0 },
            count: count as u32,
            ..indices
        };
        unsafe {
            emit(buffer, &mut span);
        }
        0
    };
    if width == 0 || req.restart == 0 || req.fixed != 0 {
        return submit(0, count);
    }
    // Custom restart compares the original index, before adding baseVertex.
    let mut first = 0;
    for i in 0..count {
        if unsafe { indices.index(i) } == req.restart_index {
            if first < i {
                let status = submit(first, i);
                if status != 0 {
                    return status;
                }
            }
            first = i + 1;
        }
    }
    if first < count {
        submit(first, count)
    } else {
        0
    }
}

// Specialize once on the source width. Every expansion writes directly into
// the arena, with no widened scratch allocation or per-index dispatch.
fn expand(
    conversion: Conversion,
    n: usize,
    dst: &mut [MaybeUninit<u32>],
    index: impl Fn(usize) -> u32,
) -> u32 {
    match conversion {
        Conversion::Native | Conversion::Loop => {
            for (i, slot) in dst[..n].iter_mut().enumerate() {
                slot.write(index(i));
            }
            if matches!(conversion, Conversion::Loop) {
                dst[n].write(index(0));
                return n as u32 + 1;
            }
            n as u32
        }
        Conversion::Fan => {
            let len = n.saturating_sub(2) * 3;
            let first = index(0);
            for (i, triangle) in dst[..len].as_chunks_mut::<3>().0.iter_mut().enumerate() {
                *triangle = [first, index(i + 1), index(i + 2)].map(MaybeUninit::new);
            }
            len as u32
        }
        Conversion::Quads => {
            let len = n / 4 * 6;
            for (group, quad) in dst[..len].as_chunks_mut::<6>().0.iter_mut().enumerate() {
                let i = group * 4;
                let (a, c) = (index(i), index(i + 2));
                *quad = [a, index(i + 1), c, a, c, index(i + 3)].map(MaybeUninit::new);
            }
            len as u32
        }
    }
}

// The caller supplies span.allocation bytes separate from src. Byte arrays
// have alignment one, including for unaligned 16- and 32-bit element offsets.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_draw_write(span: *const Span, dst: *mut u32) -> u32 {
    let span = unsafe { &*span };
    let n = span.count as usize;
    let conv = span.conversion;
    let dst = unsafe { slice::from_raw_parts_mut(dst.cast(), span.allocation / 4) };
    match span.width {
        4 => {
            let src = unsafe { slice::from_raw_parts(span.src.cast::<[u8; 4]>(), n) };
            expand(conv, n, dst, |i| u32::from_ne_bytes(src[i]))
        }
        2 => {
            let src = unsafe { slice::from_raw_parts(span.src.cast::<[u8; 2]>(), n) };
            expand(conv, n, dst, |i| u16::from_ne_bytes(src[i]).into())
        }
        1 => {
            let src = unsafe { slice::from_raw_parts(span.src, n) };
            expand(conv, n, dst, |i| src[i].into())
        }
        _ => expand(conv, n, dst, |i| (span.base as u32).wrapping_add(i as u32)),
    }
}

#[repr(C)]
struct Attribute {
    enabled: u8,
    size: u8,
    normalized: u8,
    binding: u8,
    ty: u32,
    relative: u32,
}

#[repr(C)]
struct Buffer {
    name: u32,
    object: *mut c_void,
}

#[repr(C)]
struct Binding {
    buffer: Buffer,
    stride: i32,
    divisor: u8,
    client: u8,
    offset: u64,
}

#[repr(C)]
struct VertexArray {
    attributes: [Attribute; 16],
    bindings: [Binding; 16],
    elements: Buffer,
    bound: u8,
}

#[repr(C)]
struct ClientCopy {
    lo: i64,
    hi: i64,
    len: usize,
    src: *const u8,
    src_stride: usize,
    dst_stride: usize,
    element: usize,
}

const _: () = {
    assert!(size_of::<Request>() == 56 && size_of::<Span>() == 72);
    assert!(size_of::<Attribute>() == 12 && size_of::<Binding>() == 32);
    assert!(size_of::<VertexArray>() == 728 && size_of::<ClientCopy>() == 56);
};

#[unsafe(no_mangle)]
extern "C" fn feo_gl_draw_bytes(ty: u32) -> i32 {
    match ty {
        0x1404..=0x1406 => 4, // int, unsigned int, float
        0x1402 | UNSIGNED_SHORT | 0x140b => 2,
        _ => 1, // packed 2:10:10:10 uses four components of one byte
    }
}

// Setup lends the active binding and attribute, and a writable plan. Preserve
// the prefix before lo so the original indices and base vertex remain valid.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_draw_layout(
    span: *mut Span,
    attr: *const Attribute,
    binding: *const Binding,
    stride: u16,
    out: *mut ClientCopy,
) -> i32 {
    let (span, a, b) = unsafe { (&mut *span, &*attr, &*binding) };
    let (lo, hi) = if b.divisor == 0 {
        unsafe { span.bounds() }
    } else {
        (
            0,
            i64::from((span.instances as u32).div_ceil(u32::from(b.divisor))),
        )
    };
    let element = usize::from(a.size) * feo_gl_draw_bytes(a.ty) as usize;
    let dst_stride = usize::from(stride);
    let len = if lo < 0 {
        0
    } else {
        (hi as usize - 1) * dst_stride + element
    };
    let src = b.offset.wrapping_add(u64::from(a.relative)) as *const u8;
    unsafe {
        out.write(ClientCopy {
            lo,
            hi,
            len,
            src,
            src_stride: b.stride as usize,
            dst_stride,
            element,
        });
    }
    i32::from(!src.is_null() && element != 0 && lo >= 0 && len <= 128 << 20)
}

// The host allocates plan.len writable bytes and holds the source through
// this call. Do not read padding after the last client element.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_draw_copy(plan: *const ClientCopy, dst: *mut u8) {
    let p = unsafe { &*plan };
    let lo = p.lo as usize;
    unsafe {
        if p.src_stride == p.dst_stride {
            let start = lo * p.dst_stride;
            ptr::copy_nonoverlapping(p.src.add(start), dst.add(start), p.len - start);
        } else {
            for i in lo..p.hi as usize {
                ptr::copy_nonoverlapping(
                    p.src.add(i * p.src_stride),
                    dst.add(i * p.dst_stride),
                    p.element,
                );
            }
        }
    }
}

// All setters borrow the current VAO exclusively. Buffer retain/release is
// performed by the ObjC caller only on successful validation.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_draw_format(
    attr: *mut Attribute,
    size: i32,
    ty: u32,
    norm: u32,
    rel: u32,
) {
    let a = unsafe { &mut *attr };
    a.size = if size == 0x80e1 { 4 } else { size as u8 };
    a.ty = ty;
    a.normalized = u8::from(norm as u8 != 0);
    a.relative = rel;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_draw_pointer(
    vao: *mut VertexArray,
    index: u32,
    size: i32,
    ty: u32,
    norm: u32,
    stride: i32,
    data: *const c_void,
    name: u32,
) -> i32 {
    if index >= 16 || stride < 0 {
        return 0;
    }
    let v = unsafe { &mut *vao };
    let i = index as usize;
    let a = &mut v.attributes[i];
    unsafe {
        feo_gl_draw_format(a, size, ty, norm, 0);
    }
    a.binding = 0;
    let b = &mut v.bindings[i];
    b.client = u8::from(name == 0);
    b.offset = data as u64;
    b.stride = if stride == 0 {
        i32::from(a.size) * feo_gl_draw_bytes(ty)
    } else {
        stride
    };
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_draw_divisor(
    vao: *mut VertexArray,
    index: u32,
    divisor: u32,
    rebind: i32,
) -> i32 {
    if index >= 16 {
        return 0;
    }
    let v = unsafe { &mut *vao };
    let i = index as usize;
    if rebind != 0 {
        v.attributes[i].binding = 0;
    }
    v.bindings[i].divisor = divisor.min(255) as u8;
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_draw_binding(vao: *mut VertexArray, index: u32, binding: u32) -> i32 {
    if index >= 16 || binding >= 16 {
        return 0;
    }
    unsafe {
        (*vao).attributes[index as usize].binding = binding as u8 + 1;
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_draw_buffer(
    vao: *mut VertexArray,
    binding: u32,
    offset: isize,
    stride: i32,
) -> i32 {
    if binding >= 16 || offset < 0 || stride < 0 {
        return 0;
    }
    let b = unsafe { &mut (*vao).bindings[binding as usize] };
    b.client = 0;
    b.offset = offset as u64;
    b.stride = stride; // Unlike VertexAttribPointer, zero is a literal stride.
    1
}
