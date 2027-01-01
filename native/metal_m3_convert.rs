// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Vertex fetch routing and CPU conversion for Metal. Pipeline creation and
//! draw replay must choose the same shadow inputs. The replay thread owns
//! the conversion caches, while vertex library publication is lock-protected.

use core::{
    ffi::{CStr, c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr::{self, null_mut},
    sync::atomic::{AtomicI32, Ordering::Relaxed},
};
use std::sync::OnceLock;

type Id = *mut c_void;
type Text = *const c_char;
type Opaque<const N: usize> = [MaybeUninit<u8>; N];
const NATIVE_I2F: i32 = 2;
const SHADOW: i32 = 1;
const MAX_STREAMS: usize = 16;
const MAX_ATTRS: usize = 32;
const MAX_SLOTS: usize = 12;
const MAX_KEPT: i32 = 1024;
const MAX_BYTES: u64 = 256 << 20;
const MAX_STAGED: u64 = 64 << 20;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Input {
    location: u8,
    class: u8,
    attribute: u8,
    shadows: [u8; 3],
}
#[repr(C)]
struct Pipeline {
    header: Opaque<136>,
    low: [u32; 16],
    state: Opaque<152>,
    high: [u32; 16],
    flags: Opaque<8>,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Stream {
    stride: u32,
    divisor: u32,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Buffer {
    address: u64,
    size: u64,
}
#[repr(C)]
struct VertexState {
    attrs: *const u32,
    len: *const i32,
    streams: *const Stream,
    buffers: *const Buffer,
    restart: *const c_void,
}
#[repr(C)]
#[derive(Default)]
struct Draw {
    primitive: i32,
    first: i32,
    count: i32,
    instances: i32,
    base: i32,
    indirect: u64,
    multi: u64,
    extra: u64,
}
#[repr(C)]
#[derive(Default)]
struct Indexed {
    primitive: i32,
    kind: i32,
    count: i32,
    base_vertex: i32,
    base_instance: i32,
    instances: i32,
    buffer: u64,
    indirect: u64,
    multi: u64,
    extra: u64,
}
#[repr(C)]
struct Indices {
    address: u64,
    count: i32,
    kind: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct Key {
    addr: u64,
    size: u64,
    start: u64,
    count: u64,
    total: u64,
    format: u32,
    offset: u32,
    stride: u32,
    zero: u32,
}
#[repr(C)]
struct Entry {
    key: Key,
    buffer: Id,
    gpu: u64,
    bytes: u64,
    lo: u64,
    len: u64,
    page: u64,
    protected: u64,
    stamp: u64,
    seen: u64,
    ok: u64,
    used: u64,
    kept: u64,
    retry: u64,
    span: *const c_void,
    edge: *mut u8,
    signature: u64,
    strikes: u32,
    index: i32,
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Recent {
    addr: u64,
    size: u64,
    serial: u64,
    start: u64,
    count: u64,
    total: u64,
    format: u32,
    offset: u32,
    stride: u32,
    gpu: u64,
}
#[repr(C)]
struct State {
    vertex: *const VertexState,
    serial: *const u64,
    prefix_mask: *const u32,
    prefix: *const u64,
    warnings: *const AtomicI32,
    index: Id,
    map: Id,
    list: *mut *mut Entry,
    len: *mut i32,
    bytes: *mut u64,
    lo: *mut u64,
    hi: *mut u64,
    swept: *mut u64,
    reused: *mut u64,
    made: *mut u64,
    dropped: *mut u64,
    reasons: *mut u64,
    recent: *mut Recent,
    next: *mut u32,
    sub: *mut u64,
    converted: *mut u64,
    whole: *mut u64,
    pending: unsafe extern "C" fn(u64, u64) -> i32,
    gpu_write: unsafe extern "C" fn(u64, u64) -> i32,
    statistics: unsafe extern "C-unwind" fn(),
    bind: unsafe extern "C-unwind" fn(Id, usize, u64),
}
#[repr(C)]
struct Variant {
    lock: *mut u32,
    status: *mut i8,
    entry: *mut Id,
    wide: *mut Id,
    key: Text,
    loaded: *mut u64,
    failed: *mut u64,
    argument_len: usize,
    bindings: i32,
    abi: i32,
}

const _: () = {
    assert!(size_of::<Input>() == 6 && size_of::<VertexState>() == 40);
    assert!(size_of::<Pipeline>() == 424 && offset_of!(Pipeline, high) == 352);
    assert!(size_of::<Draw>() == 48 && size_of::<Indexed>() == 56 && size_of::<Indices>() == 16);
    assert!(size_of::<Recent>() == 72 && offset_of!(Recent, gpu) == 64);
    assert!(size_of::<Key>() == 56 && size_of::<Entry>() == 192);
    assert!(
        offset_of!(Entry, lo) == 80
            && offset_of!(Entry, span) == 160
            && offset_of!(Entry, strikes) == 184
    );
    assert!(size_of::<State>() == 208 && size_of::<Variant>() == 72);
};

type Retire = unsafe extern "C" fn(*mut Entry, i32, i32);
unsafe extern "C" {
    static feo_m3_conversion: State;
    fn dm_log(format: Text, ...);
    fn getenv(key: Text) -> *mut c_char;
    fn atoi(value: Text) -> i32;
    fn malloc(n: usize) -> Id;
    fn free(p: Id);
    fn getpagesize() -> i32;
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn feo_vertex_format(metal: usize, class: i32, format: i32, warning: *mut i32) -> usize;
    fn feo_vertex_class(input: &Input, format: i32, flags: i32) -> i32;
    fn feo_vertex_convert(input: &Input, format: i32, flags: i32) -> i32;
    fn feo_vertex_last(
        state: *const VertexState,
        stream: i32,
        draw: *const Draw,
        indexed: *const Indexed,
        last: *mut u64,
    ) -> i32;
    fn feo_ir_range(
        cache: Id,
        key: Indices,
        width: i32,
        min: *mut u32,
        max: *mut u32,
        check: extern "C" fn() -> i32,
    ) -> i32;
    fn feo_vertex_keep(
        map: Id,
        key: *const Key,
        src: u64,
        len: u64,
        serial: u64,
        full: i32,
        reused: *mut u64,
        gpu: *mut u64,
        retire: Retire,
    ) -> *mut Entry;
    fn feo_vertex_invalidate(
        entries: *const *mut Entry,
        len: i32,
        lo: *const u64,
        hi: *const u64,
        n: i32,
        retire: Retire,
    );
    fn feo_vertex_sweep(map: Id, serial: u64, release: unsafe extern "C" fn(Id));
    fn vk_edges_same(entry: *const Entry) -> i32;
    fn vconv_fill(format: i32, source: u64, stride: u32, count: u64, data: *mut f32);
    fn vconv_size(format: i32) -> i32;
    fn vconv_i2f(format: i32, bits: *mut i32, signed: *mut i32) -> i32;
    fn vconv_ncomp(format: i32) -> i32;
    fn nvn_sparse_gen() -> u64;
    fn nvn_dirty_span(source: usize, len: usize) -> *const c_void;
    fn nvn_dirty_now() -> u64;
    fn nvn_dirty_protect(addr: usize, len: usize);
}

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_msgSend();
    fn sel_registerName(name: Text) -> Id;
    fn objc_release(obj: Id);
    fn objc_storeStrong(slot: *mut Id, obj: Id);
}
unsafe extern "C-unwind" {
    fn feo_m3_load_side(shader: Id, pull: i32, error: *mut Id) -> Id;
    fn feo_m3_side_entry(shader: Id, library: Id, kind: i32, error: *mut Id) -> Id;
    fn feo_m3_shadow(shader: Id) -> i32;
    fn feo_m3_create_conversion(bytes: usize, data: *mut *mut f32) -> Id;
    fn feo_m3_stage_conversion(bytes: usize, gpu: *mut u64) -> *mut f32;
    fn feo_m3_keep_conversion(buffer: Id) -> u64;
    fn feo_m3_release_conversion(buffer: Id);
}

#[inline]
fn state() -> &'static State {
    unsafe { &feo_m3_conversion }
}
macro_rules! log {
    ($message:literal $(,$arg:expr)* $(,)?) => {
        dm_log(concat!("[dm] [nvn-mtl] ",$message,"\0").as_ptr().cast() $(,$arg)*)
    };
}
fn first(which: usize) -> bool {
    unsafe { (*state().warnings.add(which)).fetch_add(1, Relaxed) == 0 }
}

#[unsafe(no_mangle)]
extern "C" fn vfmt_for_ct(metal: usize, class: i32, format: i32) -> usize {
    let mut warning = 0;
    unsafe {
        let result = feo_vertex_format(metal, class, format, &mut warning);
        let label = match class {
            1 => c"uint",
            2 => c"int",
            _ => c"float",
        };
        match warning {
            91 if first(91) => log!(
                "[RED] vertex attribute format %#x feeds a %s input: Metal does not allow it and the conversion slots are full; the raw bytes are read with the integer format of the same layout (the bit pattern differs from Maxwell's converted one)",
                format,
                label.as_ptr()
            ),
            66 if first(66) => log!(
                "[RED] vertex attribute format %#x does not match shader input type %s; the bit pattern is not preserved (original format kept)",
                format,
                label.as_ptr()
            ),
            _ => {}
        }
        result
    }
}

#[unsafe(no_mangle)]
extern "C" fn vin_cpu() -> i32 {
    static VALUE: OnceLock<bool> = OnceLock::new();
    i32::from(*VALUE.get_or_init(|| unsafe {
        let env=getenv(c"DM_NVN_VCONV_CPU".as_ptr());
        let enabled=!env.is_null() && CStr::from_ptr(env)==c"1";
        if enabled {log!("DM_NVN_VCONV_CPU=1: vertex format class changes and integer-to-float fetch use CPU conversion (no shadow inputs, no pulling)");}
        enabled
    }))
}
fn setting(name: &CStr) -> Option<i32> {
    unsafe {
        let env = getenv(name.as_ptr());
        if env.is_null() || *env == 0 {
            None
        } else {
            Some(atoi(env))
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn vc_check() -> i32 {
    static VALUE: OnceLock<bool> = OnceLock::new();
    i32::from(*VALUE.get_or_init(|| setting(c"DM_NVN_VCONV_CHECK").unwrap_or(0) != 0))
}
fn ranged() -> bool {
    static VALUE: OnceLock<bool> = OnceLock::new();
    *VALUE.get_or_init(|| {
        let Some(value) = setting(c"DM_NVN_VCONV_RANGE") else {
            return true;
        };
        let what = if value != 0 { c"on" } else { c"off" };
        unsafe {
            log!(
                "vertex conversion of the draw's vertices only: %s",
                what.as_ptr()
            )
        };
        value != 0
    })
}
fn minimum() -> u64 {
    static VALUE: OnceLock<u64> = OnceLock::new();
    *VALUE.get_or_init(|| {
        let n = setting(c"DM_NVN_VCONV_KEEP").unwrap_or(4096).max(0);
        if n == 0 {
            unsafe {
                log!("DM_NVN_VCONV_KEEP=0: vertex conversions are made again every submission")
            };
        }
        if n == 1 { 4096 } else { n as u64 }
    })
}

struct Unlock(*mut u32);
impl Drop for Unlock {
    fn drop(&mut self) {
        unsafe { os_unfair_lock_unlock(self.0) };
    }
}
struct Owned(Id);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { objc_release(self.0) };
    }
}
macro_rules! send {
    ($receiver:expr,$name:literal $(,$ty:ty => $arg:expr)* ; $out:ty) => {{
        let message:unsafe extern "C-unwind" fn(Id, Id $(,$ty)*)->$out =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        message($receiver,sel_registerName($name.as_ptr()) $(,$arg)*)
    }};
}

// Prefetch owns the unpublished shader. Other callers hold its shared
// loader lock from the first status read through the strong publication.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m3_variant(shader: Id, v: &Variant, prefetch: i32) -> Id {
    static PULL_ERRORS: AtomicI32 = AtomicI32::new(0);
    unsafe {
        let _lock = if prefetch == 0 {
            os_unfair_lock_lock(v.lock);
            Some(Unlock(v.lock))
        } else {
            None
        };
        if prefetch != 0 || *v.status == 0 {
            *v.status = 2;
            let pull = !v.wide.is_null();
            let mut error = null_mut();
            let library = feo_m3_load_side(shader, pull.into(), &mut error);
            let function = feo_m3_side_entry(shader, library, pull.into(), &mut error);
            let mismatch = if !function.is_null() && v.bindings != 0 {
                let encoder = Owned(
                    send!(function,c"newArgumentEncoderWithBufferIndex:",usize=>v.abi as usize;Id),
                );
                send!(encoder.0,c"encodedLength";usize) != v.argument_len
            } else {
                false
            };
            if !function.is_null() && !mismatch {
                objc_storeStrong(v.entry, function);
                *v.status = 1;
                if pull {
                    let wide = feo_m3_side_entry(shader, library, 2, &mut error);
                    objc_storeStrong(v.wide, wide);
                } else {
                    *v.loaded = (*v.loaded).wrapping_add(1);
                }
            } else {
                let report = if pull {
                    PULL_ERRORS.fetch_add(1, Relaxed) < 8
                } else {
                    let n = *v.failed;
                    *v.failed = n.wrapping_add(1);
                    n < 8
                };
                if report {
                    let why = if mismatch {
                        c"its argument buffer differs from the base library's"
                    } else if library.is_null() {
                        c"no library"
                    } else {
                        c"no entry point"
                    };
                    let (sep, detail) = if error.is_null() {
                        (c"".as_ptr(), c"".as_ptr())
                    } else {
                        let message = send!(error,c"localizedDescription";Id);
                        (c": ".as_ptr(), send!(message,c"UTF8String";Text))
                    };
                    if pull {
                        log!(
                            "[RED] pulling library of %s not usable (%s%s%s): its draws wait for their pipelines",
                            v.key,
                            why.as_ptr(),
                            sep,
                            detail
                        );
                    } else {
                        log!(
                            "[RED] shadow-input library of %s not usable (%s%s%s): its integer inputs keep the CPU conversion",
                            v.key,
                            why.as_ptr(),
                            sep,
                            detail
                        );
                    }
                }
            }
        }
        if *v.status == 1 { *v.entry } else { null_mut() }
    }
}

impl VertexState {
    unsafe fn attr(&self, a: usize) -> Option<u32> {
        unsafe {
            if a >= MAX_ATTRS || a as i32 >= *self.len {
                return None;
            }
            Some(self.attrs.add(a).read())
        }
    }
}
impl Pipeline {
    fn format(&self, a: usize) -> i32 {
        let value = match a {
            0..16 => self.low[a],
            16..32 => self.high[a - 16],
            _ => 0,
        };
        (value & 255) as i32
    }
}
unsafe fn format(input: &Input, key: *const Pipeline) -> i32 {
    let a = input.attribute as usize;
    unsafe {
        if let Some(pipeline) = key.as_ref() {
            pipeline.format(a)
        } else {
            ((*state().vertex).attr(a).unwrap_or(0) & 255) as i32
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_wanted(v: &Input, key: *const Pipeline, flags: i32) -> i32 {
    unsafe { feo_vertex_convert(v, format(v, key), flags) }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m3_route(
    shader: Id,
    inputs: *const Input,
    n: i32,
    key: *const Pipeline,
    shadow: i32,
    tf: i32,
    pulling: i32,
) -> i32 {
    if tf != 0 || vin_cpu() != 0 {
        return 0;
    }
    let mut flags = NATIVE_I2F;
    unsafe {
        let inputs = core::slice::from_raw_parts(inputs, n.max(0) as usize);
        if shadow != 0
            && inputs
                .iter()
                .any(|v| feo_vertex_class(v, format(v, key), SHADOW) != v.class as i32)
            && feo_m3_shadow(shader) != 0
        {
            flags |= SHADOW;
        }
        if pulling != 0 {
            i32::from(inputs.iter().any(|v| feo_m3_wanted(v, key, flags) != 0))
        } else {
            flags
        }
    }
}

impl Indexed {
    fn index_range(&self) -> Option<(Indices, i32, u64)> {
        if self.indirect != 0 || self.multi != 0 || self.count <= 0 || self.buffer == 0 {
            return None;
        }
        let width = match self.kind {
            0 => 1,
            1 => 2,
            _ => 4,
        };
        let bytes = self.count as u64 * width as u64;
        self.buffer.checked_add(bytes)?;
        Some((
            Indices {
                address: self.buffer,
                count: self.count,
                kind: self.kind,
            },
            width,
            bytes,
        ))
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn ix_range(draw: &Indexed, lo: *mut u32, hi: *mut u32) -> i32 {
    let Some((key, width, bytes)) = draw.index_range() else {
        return 0;
    };
    let s = state();
    unsafe {
        if (s.pending)(key.address, bytes) != 0 {
            return 0;
        }
        feo_ir_range(s.index, key, width, lo, hi, vc_check)
    }
}

impl Draw {
    fn range(&self) -> Option<(i64, i64)> {
        if self.indirect != 0 || self.multi != 0 || self.count <= 0 {
            return None;
        }
        Some((self.first as i64, self.first as i64 + self.count as i64 - 1))
    }
}

unsafe fn draw_range(draw: *const Draw, indexed: *const Indexed) -> Option<(i64, i64)> {
    unsafe {
        if let Some(d) = draw.as_ref() {
            return d.range();
        }
        let d = indexed.as_ref()?;
        let (mut min, mut max) = (0, 0);
        if ix_range(d, &mut min, &mut max) == 0 {
            return None;
        }
        Some((
            min as i64 + d.base_vertex as i64,
            max as i64 + d.base_vertex as i64,
        ))
    }
}

// A conversion is retained only after the source has stayed stable across
// submissions. Whole pages can be protected, but bytes in shared edge pages
// must be copied and compared before publication and on later reuse.
#[derive(Debug, Clone, Copy)]
struct Edges {
    page: u64,
    protected: u64,
    head: u64,
    tail: u64,
}
impl Edges {
    fn split(source: u64, len: u64, page_size: u64) -> Self {
        let mask = page_size - 1;
        let page = source.wrapping_add(mask) & !mask;
        let end = source.wrapping_add(len);
        let last = end & !mask;
        let protected = last.saturating_sub(page);
        if protected == 0 {
            Self {
                page,
                protected,
                head: len,
                tail: 0,
            }
        } else {
            Self {
                page,
                protected,
                head: page.wrapping_sub(source),
                tail: end - last,
            }
        }
    }
}

unsafe extern "C" fn drop_kept(entry: *mut Entry, strike: i32, why: i32) {
    let s = state();
    unsafe {
        let buf = (*entry).buffer;
        if !buf.is_null() {
            let count = s.reasons.add(why as usize);
            *count = (*count).wrapping_add(1);
            (*entry).buffer = null_mut();
            feo_m3_release_conversion(buf);
            *s.bytes -= (*entry).bytes;
            *s.len -= 1;
            let last = s.list.add(*s.len as usize).read();
            let index = (*entry).index;
            s.list.add(index as usize).write(last);
            (*last).index = index;
            *s.dropped = (*s.dropped).wrapping_add(1);
            if *s.len == 0 {
                *s.lo = u64::MAX;
                *s.hi = 0;
            }
        }
        free((*entry).edge.cast());
        (*entry).edge = null_mut();
        if strike != 0 {
            if (*entry).strikes < 10 {
                (*entry).strikes += 1;
            }
            (*entry).retry = (*s.serial).wrapping_add(16 << (*entry).strikes);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn vk_free(value: Id) {
    unsafe {
        drop_kept(value.cast(), 0, 3);
        free(value);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn vk_gpu_write_ranges(lo: *const u64, hi: *const u64, n: i32) {
    let s = state();
    unsafe {
        if *s.len != 0 && n > 0 && *hi.add(n as usize - 1) > *s.lo && *lo < *s.hi {
            feo_vertex_invalidate(s.list, *s.len, lo, hi, n, drop_kept);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_vk_write(dst: u64, len: u64) {
    let s = state();
    unsafe {
        if *s.len == 0 {
            return;
        }
        if len == 0 {
            for _ in 0..*s.len {
                drop_kept(*s.list, 1, 2);
            }
        } else if let Some(end) = dst.checked_add(len) {
            vk_gpu_write_ranges(&dst, &end, 1);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn vk_sweep() {
    let s = state();
    unsafe {
        let serial = *s.serial;
        if serial.wrapping_sub(*s.swept) >= 64 {
            *s.swept = serial;
            feo_vertex_sweep(s.map, serial, vk_free);
        }
    }
}

impl Key {
    fn source(&self) -> u64 {
        self.addr
            .wrapping_add(self.offset as u64)
            .wrapping_add(self.start.wrapping_mul(self.stride as u64))
    }
    unsafe fn fill(&self, source: u64, data: *mut f32) {
        static ZEROS: [u8; 16] = [0; 16];
        unsafe {
            if self.count != 0 {
                vconv_fill(self.format as i32, source, self.stride, self.count, data);
            }
            if self.total > self.count {
                vconv_fill(
                    self.format as i32,
                    ZEROS.as_ptr() as u64,
                    0,
                    self.total - self.count,
                    data.add(4 * self.count as usize),
                );
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn vk_get(key: &Key, src: u64, element: u64) -> u64 {
    let min = minimum();
    if min == 0 || key.total < min || key.count == 0 || key.stride == 0 {
        return 0;
    }
    let Some(len) = (key.count - 1)
        .checked_mul(key.stride as u64)
        .and_then(|n| n.checked_add(element))
    else {
        return 0;
    };
    let Some(end) = src.checked_add(len) else {
        return 0;
    };
    let Some(bytes) = key.total.checked_mul(16) else {
        return 0;
    };
    let s = state();
    unsafe {
        let serial = *s.serial;
        let mut gpu = 0;
        let full = *s.len >= MAX_KEPT || bytes > MAX_BYTES.saturating_sub(*s.bytes);
        let e = feo_vertex_keep(
            s.map,
            key,
            src,
            len,
            serial,
            full.into(),
            s.reused,
            &mut gpu,
            drop_kept,
        );
        if e.is_null() {
            return gpu;
        }
        if nvn_sparse_gen() != 0 || (s.pending)(src, len) != 0 || (s.gpu_write)(src, end) != 0 {
            drop_kept(e, 1, 2);
            return 0;
        }
        let span = nvn_dirty_span(src as usize, len as usize);
        if span.is_null() {
            (*e).retry = u64::MAX;
            return 0;
        }
        let mut data = null_mut();
        let buffer = Owned(feo_m3_create_conversion(bytes as usize, &mut data));
        if buffer.0.is_null() {
            return 0;
        }
        let edges = Edges::split(src, len, getpagesize() as u64);
        let edge = malloc((edges.head + edges.tail + 1) as usize).cast::<u8>();
        if edge.is_null() {
            (*e).retry = serial.wrapping_add(1);
            return 0;
        }
        (*e).edge = edge;
        (*e).lo = src;
        (*e).len = len;
        (*e).page = edges.page;
        (*e).protected = edges.protected;
        (*e).span = span;
        let stamp = nvn_dirty_now();
        (*e).stamp = stamp;
        (*e).seen = stamp;
        if edges.protected > 0 {
            nvn_dirty_protect(edges.page as usize, edges.protected as usize);
        }
        ptr::copy_nonoverlapping(src as *const u8, edge, edges.head as usize);
        if edges.tail > 0 {
            ptr::copy_nonoverlapping(
                (end - edges.tail) as *const u8,
                edge.add(edges.head as usize),
                edges.tail as usize,
            );
        }
        key.fill(src, data);
        if vk_edges_same(e) == 0 {
            free(edge.cast());
            (*e).edge = null_mut();
            (*e).retry = serial.wrapping_add(1);
            return 0;
        }
        gpu = feo_m3_keep_conversion(buffer.0);
        (*e).gpu = gpu;
        (*e).bytes = bytes;
        (*e).buffer = buffer.0;
        core::mem::forget(buffer);
        (*e).ok = serial;
        (*e).kept = serial;
        (*e).index = *s.len;
        s.list.add(*s.len as usize).write(e);
        *s.len += 1;
        *s.bytes += bytes;
        *s.made = (*s.made).wrapping_add(1);
        *s.lo = (*s.lo).min(src);
        *s.hi = (*s.hi).max(end);
        gpu
    }
}

#[cold]
fn note(format: i32, class: u8) {
    static ANNOUNCED: AtomicI32 = AtomicI32::new(0);
    if format == 0x3e {
        return;
    }
    unsafe {
        let (mut bits, mut sign) = (0, 0);
        if vconv_i2f(format, &mut bits, &mut sign) != 0 {
            if ANNOUNCED.fetch_add(1, Relaxed) == 0 {
                log!(
                    "vertex attribute format %#x (integers read as floats): CPU fallback converted at replay and bound separately",
                    format
                );
            }
        } else if class == 0 {
            if first(99) {
                log!(
                    "[RED] vertex attribute format %#x (8 / 16-bit integer) feeds a float input: the 32-bit register values Maxwell's fetch makes are bound as float bit patterns, converted on the CPU at replay",
                    format
                );
            }
        } else if vconv_ncomp(format) != 0 {
            if first(89) {
                log!(
                    "[RED] vertex attribute format %#x feeds an integer input: converted to float32 bit patterns on the CPU at replay and bound separately (the conversion Maxwell does on vertex fetch)",
                    format
                );
            }
        } else if first(96) {
            log!(
                "[RED] vertex attribute format %#x (8 / 16-bit integer) feeds an integer input of the opposite signedness: extended to 32 bits with the format's own signedness on the CPU at replay and bound separately",
                format
            );
        }
    }
}

impl Recent {
    fn matches(&self, key: &Key, serial: u64) -> bool {
        self.serial == serial
            && self.addr == key.addr
            && self.size == key.size
            && self.start == key.start
            && self.count == key.count
            && self.total == key.total
            && self.format == key.format
            && self.offset == key.offset
            && self.stride == key.stride
    }
    fn remember(k: &Key, serial: u64, gpu: u64) -> Self {
        Self {
            addr: k.addr,
            size: k.size,
            serial,
            start: k.start,
            count: k.count,
            total: k.total,
            format: k.format,
            offset: k.offset,
            stride: k.stride,
            gpu,
        }
    }
}
impl Key {
    fn from_stream(attr: u32, stream: Stream, buffer: Buffer, element: u64) -> Self {
        let offset = (attr >> 8) & 0x7ffff;
        let count = buffer
            .size
            .checked_sub(offset as u64 + element)
            .map_or(0, |avail| {
                avail.checked_div(stream.stride as u64).unwrap_or(0) + 1
            });
        Self {
            addr: buffer.address,
            size: buffer.size,
            start: 0,
            count,
            total: count,
            format: attr & 255,
            offset,
            stride: stream.stride,
            zero: 0,
        }
    }
    fn restrict(&mut self, lo: i64, hi: i64) {
        let lo = lo.max(0);
        let hi = hi.min(self.count as i64 - 1);
        if lo <= hi {
            self.start = lo as u64;
            self.count = (hi - lo + 1) as u64;
            self.total = self.count;
        }
    }
    fn pad(&mut self, last: u64) {
        self.total = self
            .total
            .max(last.wrapping_add(1).saturating_sub(self.start));
    }
    unsafe fn gpu(&self, element: u64, class: u8, whole: u64) -> u64 {
        let s = state();
        unsafe {
            let serial = *s.serial;
            for slot in core::slice::from_raw_parts(s.recent, 64) {
                if slot.matches(self, serial) && slot.gpu != 0 {
                    return slot.gpu;
                }
            }
            if self.addr == 0 || self.total == 0 {
                return 0;
            }
            if self.total > MAX_STAGED / 16 {
                if first(90) {
                    log!(
                        "[RED] vertex attribute conversion: a range of %llu vertices exceeds the per-frame staging (format %#x)",
                        self.total,
                        self.format
                    );
                }
                return 0;
            }
            let source = self.source();
            let mut gpu = vk_get(self, source, element);
            if gpu == 0 {
                let dst = feo_m3_stage_conversion((self.total * 16) as usize, &mut gpu);
                self.fill(source, dst);
                *s.converted = (*s.converted).wrapping_add(self.count);
                let index = *s.next;
                *s.next = index.wrapping_add(1);
                s.recent
                    .add(index as usize & 63)
                    .write(Recent::remember(self, serial, gpu));
            }
            *s.whole = (*s.whole).wrapping_add(whole);
            note(self.format as i32, class);
            gpu
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m3_bind_conversions(
    encoder: Id,
    shader: Id,
    inputs: *const Input,
    n: i32,
    shadow: i32,
    tf: i32,
    draw: *const Draw,
    indexed: *const Indexed,
    cached: i32,
) -> i32 {
    let s = state();
    unsafe {
        if *s.sub != *s.serial {
            *s.sub = *s.serial;
            (s.statistics)();
            vk_sweep();
        }
        if cached != 0 {
            return 0;
        }
        let per_draw = ranged();
        let flags = feo_m3_route(shader, inputs, n, ptr::null(), shadow, tf, 0);
        let state = &*s.vertex;
        let mut slot = 0;
        // Cache even an unknown result. Never rescan indirect or pending
        // indices for a second attribute of the same draw.
        let mut bounds = None;
        for input in core::slice::from_raw_parts(inputs, n.max(0) as usize) {
            if slot == MAX_SLOTS {
                break;
            }
            let Some(attr) = state.attr(input.attribute as usize) else {
                continue;
            };
            if feo_vertex_convert(input, (attr & 255) as i32, flags) == 0 {
                continue;
            }
            slot += 1;
            let index = (attr >> 27) as usize;
            let (stream, mut buffer) = if index < MAX_STREAMS {
                (
                    state.streams.add(index).read(),
                    state.buffers.add(index).read(),
                )
            } else {
                (Stream::default(), Buffer::default())
            };
            if index < MAX_STREAMS && (*s.prefix_mask >> index) & 1 != 0 {
                buffer.size = s.prefix.add(index).read();
            }
            let element = vconv_size((attr & 255) as i32) as u64;
            let mut key = Key::from_stream(attr, stream, buffer, element);
            let whole = key.count;
            let per_vertex = stream.stride != 0 && stream.divisor == 0;
            if per_draw
                && whole != 0
                && per_vertex
                && let Some((lo, hi)) = *bounds.get_or_insert_with(|| draw_range(draw, indexed))
            {
                key.restrict(lo, hi);
            }
            let mut last = 0;
            if feo_vertex_last(s.vertex, index as i32, draw, indexed, &mut last) != 0 {
                key.pad(last);
            } else if per_vertex
                && let Some(Some((_, hi))) = bounds
                && hi >= 0
            {
                key.pad(hi as u64);
            }
            let gpu = key.gpu(element, input.class, whole);
            if gpu != 0 {
                (s.bind)(encoder, slot, gpu.wrapping_sub(key.start * 16));
            }
        }
        i32::from(slot != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_edges_are_disjoint_and_cover_the_source() {
        for i in 1..=1024u64 {
            let source = 0x8000 + i * 73;
            let len = 1 + i * 83;
            for page in [4096, 16384] {
                let e = Edges::split(source, len, page);
                assert_eq!(e.head + e.protected + e.tail, len);
                assert_eq!(e.protected % page, 0);
                if e.protected > 0 {
                    assert_eq!(e.page, source + e.head);
                    assert_eq!(e.page % page, 0);
                    assert!(e.head < page && e.tail < page);
                } else {
                    assert_eq!(e.head, len);
                }
            }
        }
    }

    #[test]
    fn stream_ranges_distinguish_copied_from_padded_elements() {
        for n in 1..=512u64 {
            let stride = 1 + n % 28;
            let stream = Stream {
                stride: stride as u32,
                divisor: 0,
            };
            let buffer = Buffer {
                address: 0x10000,
                size: n * stride + 13,
            };
            let mut key = Key::from_stream((9 << 8) | 0x52, stream, buffer, 4);
            assert_eq!(key.count, n + 1);
            key.restrict((n / 3) as i64, (n + 7) as i64);
            assert_eq!((key.start, key.count), (n / 3, n + 1 - n / 3));
            key.pad(n + 5);
            assert_eq!(key.total, key.count + 5);
            let recent = Recent::remember(&key, n, 42);
            assert!(recent.matches(&key, n));
            assert!(!recent.matches(&key, n + 1));
        }
    }
}
