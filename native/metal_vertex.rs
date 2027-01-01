// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! NVN vertex fetch on Apple silicon. A single format table serves the Metal
//! descriptor, shader input routing, stream bounds and CPU conversion paths.

use core::{
    arch::aarch64::{float16x4_t, vcvt_f32_f16},
    mem::transmute,
    ptr, slice,
};

const FLOAT: u8 = 0;
const UINT: u8 = 1;
const INT: u8 = 2;
const SHADOW: i32 = 1;
const NATIVE_I2F: i32 = 2;

// MTLVertexFormat values, ordered by NVN component type, then vector length.
// The single-component Metal formats are not adjacent to their vectors.
const METAL: [[u8; 4]; 12] = [
    [47, 7, 8, 9],    // unorm8
    [48, 10, 11, 12], // snorm8
    [45, 1, 2, 3],    // uint8
    [46, 4, 5, 6],    // sint8
    [53, 25, 26, 27], // half
    [51, 19, 20, 21], // unorm16
    [52, 22, 23, 24], // snorm16
    [49, 13, 14, 15], // uint16
    [50, 16, 17, 18], // sint16
    [28, 29, 30, 31], // float
    [36, 37, 38, 39], // uint32
    [32, 33, 34, 35], // sint32
];
const WIDTH: [u8; 12] = [1, 1, 1, 1, 2, 2, 2, 2, 2, 4, 4, 4];
const RGB10A2UI: i32 = 0x3e;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fetch {
    Direct,
    Float,
    Integer,
    Numeric,
}

#[derive(Clone, Copy)]
struct Format {
    metal: u8,
    bytes: u8,
    lanes: u8,
    bits: u8,
    signed: bool,
    fetch: Fetch,
}

impl Format {
    const NONE: Self = Self {
        metal: 0,
        bytes: 0,
        lanes: 0,
        bits: 0,
        signed: false,
        fetch: Fetch::Direct,
    };

    const fn decode(f: usize) -> Self {
        if f >= 1 && f <= 0x30 {
            let k = (f - 1) % 12;
            let n = (f - 1) / 12;
            // Float4 can pass its bits straight through. Shorter float
            // vectors need the floating-point 1.0 in the missing w lane.
            let fetch = match k {
                2 | 3 | 7 | 8 => Fetch::Integer,
                10 | 11 => Fetch::Direct,
                9 if n == 3 => Fetch::Direct,
                _ => Fetch::Float,
            };
            return Self {
                metal: METAL[k][n],
                bytes: WIDTH[k] * (n as u8 + 1),
                lanes: n as u8 + 1,
                bits: WIDTH[k] * 8,
                signed: matches!(k, 3 | 8),
                fetch,
            };
        }
        if f >= 0x51 && f <= 0x68 {
            let i = f - 0x51;
            let n = i / 6;
            let k = [2, 3, 7, 8, 10, 11][i % 6];
            return Self {
                metal: METAL[k][n],
                bytes: WIDTH[k] * (n as u8 + 1),
                lanes: n as u8 + 1,
                bits: WIDTH[k] * 8,
                signed: i & 1 != 0,
                fetch: Fetch::Numeric,
            };
        }
        let (metal, lanes) = match f {
            0x3d => (41, 4),
            0x3e => {
                return Self {
                    bytes: 4,
                    ..Self::NONE
                };
            }
            0x3f => (54, 3),
            0x69 => (40, 4),
            0x9a => (42, 4),
            _ => return Self::NONE,
        };
        Self {
            metal,
            lanes,
            bytes: 4,
            fetch: Fetch::Float,
            ..Self::NONE
        }
    }

    fn of(f: i32) -> Self {
        static TABLE: [Format; 256] = {
            let mut table = [Format::NONE; 256];
            let mut i = 0;
            while i < table.len() {
                table[i] = Format::decode(i);
                i += 1;
            }
            table
        };
        TABLE.get(f as usize).copied().unwrap_or(Self::NONE)
    }

    unsafe fn integer_info(self, kind: Fetch, bits: *mut i32, sign: *mut i32) -> i32 {
        if self.fetch != kind {
            return 0;
        }
        unsafe {
            bits.write(self.bits.into());
            sign.write(self.signed.into());
        }
        self.lanes.into()
    }
}

#[unsafe(no_mangle)]
extern "C" fn vfmt(f: i32) -> usize {
    Format::of(f).metal.into()
}

#[unsafe(no_mangle)]
extern "C" fn vattr_bytes(f: i32) -> i32 {
    Format::of(f).bytes.into()
}

#[unsafe(no_mangle)]
extern "C" fn vconv_size(f: i32) -> i32 {
    let fmt = Format::of(f);
    if fmt.fetch == Fetch::Direct {
        4
    } else {
        fmt.bytes.into()
    }
}

#[unsafe(no_mangle)]
extern "C" fn vconv_ncomp(f: i32) -> i32 {
    let fmt = Format::of(f);
    if fmt.fetch == Fetch::Float {
        fmt.lanes.into()
    } else {
        0
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn vconv_i2f(f: i32, bits: *mut i32, sign: *mut i32) -> i32 {
    unsafe { Format::of(f).integer_info(Fetch::Numeric, bits, sign) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn vconv_int(f: i32, bits: *mut i32, sign: *mut i32) -> i32 {
    unsafe { Format::of(f).integer_info(Fetch::Integer, bits, sign) }
}

// Map any Metal source class to the same-sized integer layout. Only the
// renderer emits RED_ONCE diagnostics, using its shared counters.
#[unsafe(no_mangle)]
extern "C" fn feo_vertex_format(metal: usize, ct: i32, f: i32, warning: &mut i32) -> usize {
    let integer = ct == i32::from(INT) || ct == i32::from(UINT);
    let layout = match metal {
        45 | 46 => Some((2, 0)),
        1..=6 => Some((2, (metal - 1) % 3 + 1)),
        49 | 50 => Some((7, 0)),
        13..=18 => Some((7, (metal - 13) % 3 + 1)),
        32..=39 => Some((10, metal % 4)),
        _ => None,
    };
    let signed = usize::from(ct == i32::from(INT));
    if let Some((k, n)) = layout {
        if integer {
            return METAL[k + signed][n].into();
        }
        let source = Format::of(f);
        if source.fetch == Fetch::Numeric && source.bits < 32 {
            return metal;
        }
        if k == 10 {
            return METAL[9][n].into();
        }
    } else if !integer {
        return metal;
    } else {
        let fallback = match metal {
            28..=31 => return METAL[10 + signed][metal - 28].into(),
            47 | 48 => Some((2, 0)),
            7..=12 => Some((2, (metal - 7) % 3 + 1)),
            42 => Some((2, 3)),
            51..=53 => Some((7, 0)),
            19..=27 => Some((7, (metal - 19) % 3 + 1)),
            40 | 41 | 54 => Some((10, 0)),
            _ => None,
        };
        if let Some((k, n)) = fallback {
            *warning = 91;
            return METAL[k + signed][n].into();
        }
    }
    *warning = 66;
    metal
}

#[repr(C)]
struct Input {
    location: u8,
    class: u8,
    attribute: u8,
    shadows: [u8; 3],
}

impl Input {
    fn class(&self, fmt: Format, flags: i32) -> u8 {
        if flags & SHADOW == 0 {
            return self.class;
        }
        let desired = match fmt.fetch {
            Fetch::Float => FLOAT,
            Fetch::Numeric if fmt.bits < 32 => FLOAT,
            Fetch::Integer => {
                if fmt.signed {
                    INT
                } else {
                    UINT
                }
            }
            _ => return self.class,
        };
        if self.shadows[desired as usize] == 0xff {
            self.class
        } else {
            desired
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_vertex_class(v: &Input, f: i32, flags: i32) -> i32 {
    v.class(Format::of(f), flags).into()
}

#[unsafe(no_mangle)]
extern "C" fn feo_vertex_convert(v: &Input, f: i32, flags: i32) -> i32 {
    if v.attribute >= 32 {
        return 0;
    }
    if f == RGB10A2UI {
        return 1;
    }
    let fmt = Format::of(f);
    let class = v.class(fmt, flags);
    i32::from(match fmt.fetch {
        Fetch::Numeric => fmt.bits == 32 || flags & NATIVE_I2F == 0 || class != FLOAT,
        Fetch::Float => matches!(v.class, UINT | INT) && class == v.class,
        Fetch::Integer => {
            class == v.class
                && match class {
                    FLOAT => true,
                    UINT => fmt.signed,
                    INT => !fmt.signed,
                    _ => false,
                }
        }
        Fetch::Direct => false,
    })
}

const ONE: u32 = 1.0f32.to_bits();

// Unsigned packed 11/11/10 floats share binary16's exponent bias.
// The pinned decoder canonicalizes NaNs instead of propagating payloads.
fn small_float(v: u32, mantissa: u32) -> u32 {
    let exponent = (v >> mantissa) & 31;
    let fraction = v & ((1 << mantissa) - 1);
    match exponent {
        0 => ((fraction as f32) * f32::from_bits((127 - 14 - mantissa) << 23)).to_bits(),
        31 if fraction != 0 => f32::NAN.to_bits(),
        31 => f32::INFINITY.to_bits(),
        _ => ((exponent + 112) << 23) | (fraction << (23 - mantissa)),
    }
}

fn normalized_signed(value: i32, scale: f32) -> u32 {
    (value as f32 / scale).max(-1.0).to_bits()
}

struct Batch {
    src: *const u8,
    stride: usize,
    dst: *mut [u32; 4],
    count: usize,
}

impl Batch {
    // The caller guarantees exactly the input bytes for each attribute and
    // 16 writable bytes per vertex. Source streams may be unaligned.
    #[inline]
    unsafe fn write(&self, read: impl Fn(*const u8) -> [u32; 4]) {
        unsafe {
            if self.stride == 0 && self.count != 0 {
                let row = read(self.src);
                for i in 0..self.count {
                    self.dst.add(i).write_unaligned(row);
                }
                return;
            }
            for i in 0..self.count {
                let row = read(self.src.add(i * self.stride));
                self.dst.add(i).write_unaligned(row);
            }
        }
    }

    // Dispatch once per stream. Fixed-size loads give the compiler the
    // exact guest width, including short vectors at the end of an allocation.
    #[inline]
    unsafe fn components<T: Copy>(&self, n: u8, w: u32, convert: impl Fn(T) -> u32) {
        unsafe {
            match n {
                1 => self.write(|p| [convert(p.cast::<T>().read_unaligned()), 0, 0, w]),
                2 => self.write(|p| {
                    let [x, y] = p.cast::<[T; 2]>().read_unaligned().map(&convert);
                    [x, y, 0, w]
                }),
                3 => self.write(|p| {
                    let [x, y, z] = p.cast::<[T; 3]>().read_unaligned().map(&convert);
                    [x, y, z, w]
                }),
                _ => self.write(|p| p.cast::<[T; 4]>().read_unaligned().map(&convert)),
            }
        }
    }

    #[inline]
    unsafe fn halves<const N: usize>(&self) {
        unsafe {
            self.write(|p| {
                let mut lanes = [0, 0, 0, 0x3c00u16];
                lanes[..N].copy_from_slice(&p.cast::<[u16; N]>().read_unaligned());
                // One Apple silicon widening conversion, including signed
                // zero and the hardware's quieting of signaling NaNs.
                transmute(vcvt_f32_f16(transmute::<[u16; 4], float16x4_t>(lanes)))
            });
        }
    }

    unsafe fn fill(&self, f: i32) {
        let fmt = Format::of(f);
        let n = fmt.lanes;
        unsafe {
            match fmt.fetch {
                Fetch::Integer => match (fmt.bits, fmt.signed) {
                    (8, false) => self.components(n, 1, u32::from as fn(u8) -> u32),
                    (8, true) => self.components(n, 1, |v: i8| v as u32),
                    (16, false) => self.components(n, 1, u32::from as fn(u16) -> u32),
                    _ => self.components(n, 1, |v: i16| v as u32),
                },
                Fetch::Numeric => match (fmt.bits, fmt.signed) {
                    (8, false) => self.components(n, ONE, |v: u8| (v as f32).to_bits()),
                    (8, true) => self.components(n, ONE, |v: i8| (v as f32).to_bits()),
                    (16, false) => self.components(n, ONE, |v: u16| (v as f32).to_bits()),
                    (16, true) => self.components(n, ONE, |v: i16| (v as f32).to_bits()),
                    (32, false) => self.components(n, ONE, |v: u32| (v as f32).to_bits()),
                    _ => self.components(n, ONE, |v: i32| (v as f32).to_bits()),
                },
                Fetch::Direct if f == RGB10A2UI => self.write(|p| {
                    let v = p.cast::<u32>().read_unaligned();
                    [v & 1023, (v >> 10) & 1023, (v >> 20) & 1023, v >> 30]
                }),
                Fetch::Direct => self.write(|_| [0, 0, 0, ONE]),
                Fetch::Float => match f {
                    0x3f => self.write(|p| {
                        let v = p.cast::<u32>().read_unaligned();
                        [
                            small_float(v, 6),
                            small_float(v >> 11, 6),
                            small_float(v >> 22, 5),
                            ONE,
                        ]
                    }),
                    0x3d => self.write(|p| {
                        let v = p.cast::<u32>().read_unaligned();
                        [
                            ((v & 1023) as f32 / 1023.).to_bits(),
                            (((v >> 10) & 1023) as f32 / 1023.).to_bits(),
                            (((v >> 20) & 1023) as f32 / 1023.).to_bits(),
                            ((v >> 30) as f32 / 3.).to_bits(),
                        ]
                    }),
                    0x69 => self.write(|p| {
                        let v = p.cast::<i32>().read_unaligned();
                        [
                            normalized_signed(v << 22 >> 22, 511.),
                            normalized_signed(v << 12 >> 22, 511.),
                            normalized_signed(v << 2 >> 22, 511.),
                            normalized_signed(v >> 30, 1.),
                        ]
                    }),
                    0x9a => self.write(|p| {
                        let [b, g, r, a] = p.cast::<[u8; 4]>().read_unaligned();
                        [r, g, b, a].map(|x| (x as f32 / 255.).to_bits())
                    }),
                    _ => match (f - 1) % 12 {
                        0 => self.components(n, ONE, |v: u8| (v as f32 / 255.).to_bits()),
                        1 => self.components(n, ONE, |v: i8| normalized_signed(v.into(), 127.)),
                        4 => match n {
                            1 => self.halves::<1>(),
                            2 => self.halves::<2>(),
                            3 => self.halves::<3>(),
                            _ => self.halves::<4>(),
                        },
                        5 => self.components(n, ONE, |v: u16| (v as f32 / 65535.).to_bits()),
                        6 => self.components(n, ONE, |v: i16| normalized_signed(v.into(), 32767.)),
                        _ => self.components(n, ONE, |v: u32| v),
                    },
                },
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn vconv_fill(f: i32, src: u64, stride: u32, count: u64, dst: *mut f32) {
    let batch = Batch {
        src: src as *const u8,
        stride: stride as usize,
        count: count as usize,
        dst: dst.cast(),
    };
    unsafe { batch.fill(f) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn vconv_elem(f: i32, src: *const u8, dst: *mut f32) {
    unsafe { vconv_fill(f, src as u64, 0, 1, dst) }
}

// Sample the same offsets as the renderer's kept-conversion cache.
#[unsafe(no_mangle)]
unsafe extern "C" fn vk_sig(src: u64, len: u64) -> u64 {
    let p = src as *const u8;
    if len < 8 {
        let mut bytes = [0u8; 8];
        if len != 0 {
            unsafe { ptr::copy_nonoverlapping(p, bytes.as_mut_ptr(), len as usize) };
        }
        return u64::from_le_bytes(bytes) + 1;
    }
    let mut h = len;
    let step = (len - 8) / 63;
    for i in 0..64 {
        let word = unsafe { p.add((i * step) as usize).cast::<u64>().read_unaligned() };
        h = (h ^ word).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        h ^= h >> 29;
    }
    h
}

// The state object borrows the renderer's existing arrays, including the
// packed va_st words. The renderer serializes their mutation between calls.
#[repr(C)]
struct State {
    attrs: *const [Attr; 32],
    len: *const i32,
    streams: *const [Stream; 16],
    buffers: *const [Buffer; 16],
    restart: *const Restart,
}

#[repr(transparent)]
#[derive(Clone, Copy)]
struct Attr(u32);
impl Attr {
    fn format(self) -> i32 {
        (self.0 & 255) as i32
    }
    fn stream(self) -> usize {
        (self.0 >> 27) as usize
    }
    fn offset(self) -> u32 {
        (self.0 >> 8) & 0x7ffff
    }
    fn biased(self, low: u32) -> u32 {
        (self.0 & !(0x7ffff << 8)) | (((self.offset() + low) & 0x7ffff) << 8)
    }
}

#[repr(C)]
struct Stream {
    stride: u32,
    divisor: u32,
}
#[repr(C)]
struct Buffer {
    address: u64,
    size: u64,
}
#[repr(C)]
struct Restart {
    on: u32,
    index: u32,
}
#[repr(C)]
struct Draw {
    prim: i32,
    first: i32,
    count: i32,
    instances: i32,
    base_instance: i32,
    indirect: u64,
    multi: u64,
    index: i32,
    pad: i32,
}
#[repr(C)]
struct Indexed {
    prim: i32,
    itype: i32,
    count: i32,
    base_vertex: i32,
    base_instance: i32,
    instances: i32,
    buffer: u64,
    indirect: u64,
    multi: u64,
    index: i32,
    pad: i32,
}

struct View<'a> {
    attrs: &'a [Attr],
    streams: &'a [Stream; 16],
    buffers: &'a [Buffer; 16],
}

impl State {
    unsafe fn view(&self) -> View<'_> {
        unsafe {
            View {
                attrs: &(&*self.attrs)[..(*self.len).clamp(0, 32) as usize],
                streams: &*self.streams,
                buffers: &*self.buffers,
            }
        }
    }
}

impl View<'_> {
    unsafe fn inputs(&self, inputs: *const Input, n: i32) -> impl Iterator<Item = Attr> {
        let v = if n <= 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(inputs, n as usize) }
        };
        v.iter()
            .filter_map(|item| self.attrs.get(item.attribute as usize).copied())
            .filter(|attr| attr.format() != 0 && attr.stream() < 16)
    }
}

impl Stream {
    fn last(&self, draw: Option<&Draw>, indexed: Option<&Indexed>) -> Option<u64> {
        if draw.is_some_and(|d| d.indirect != 0 || d.multi != 0)
            || indexed.is_some_and(|d| d.indirect != 0 || d.multi != 0)
        {
            return None;
        }
        let (instances, base) = if let Some(d) = draw {
            (d.instances, d.base_instance)
        } else {
            let d = indexed?;
            (d.instances, d.base_instance)
        };
        if self.stride == 0 {
            return Some(0);
        }
        if let Some(last) = ((instances.max(1) - 1) as u32).checked_div(self.divisor) {
            return Some(u64::try_from(base).ok()? + u64::from(last));
        }
        let d = draw?;
        if d.first < 0 || d.count <= 0 {
            return None;
        }
        Some(d.first as u64 + d.count as u64 - 1)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vertex_last(
    state: &State,
    st: i32,
    dw: *const Draw,
    di: *const Indexed,
    out: *mut u64,
) -> i32 {
    let view = unsafe { state.view() };
    let Some(stream) = view.streams.get(st as usize) else {
        return 0;
    };
    let Some(last) = stream.last(unsafe { dw.as_ref() }, unsafe { di.as_ref() }) else {
        return 0;
    };
    unsafe { out.write(last) };
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vertex_used(state: &State, inputs: *const Input, n: i32) -> u32 {
    let view = unsafe { state.view() };
    unsafe { view.inputs(inputs, n) }.fold(0, |used, a| used | (1 << a.stream()))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vertex_need(
    state: &State,
    inputs: *const Input,
    n: i32,
    dw: *const Draw,
    di: *const Indexed,
    needs: &mut [u64; 16],
    mask: &mut u32,
) -> u32 {
    let view = unsafe { state.view() };
    while *mask != 0 {
        needs[mask.trailing_zeros() as usize] = 0;
        *mask &= *mask - 1;
    }
    let mut used = 0;
    for attr in unsafe { view.inputs(inputs, n) } {
        let i = attr.stream();
        used |= 1 << i;
        let width = Format::of(attr.format()).bytes;
        if width == 0 || view.buffers[i].address == 0 {
            continue;
        }
        let stream = &view.streams[i];
        if let Some(last) = stream.last(unsafe { dw.as_ref() }, unsafe { di.as_ref() }) {
            let end = last
                .wrapping_mul(stream.stride.into())
                .wrapping_add(attr.offset() as u64 + u64::from(width));
            if end > view.buffers[i].size && end > needs[i] {
                needs[i] = end;
                *mask |= 1 << i;
            }
        }
    }
    used
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vertex_bias(state: &State, inputs: *const Input, n: i32, st: u32) -> u32 {
    let v = unsafe { state.view() };
    let Some(buffer) = v.buffers.get(st as usize) else {
        return 0;
    };
    let rem = buffer.address as u32 & 3;
    if rem == 0 || buffer.size == 0 || buffer.address.checked_add(buffer.size).is_none() {
        return 0;
    }
    for a in unsafe { v.inputs(inputs, n) }.filter(|a| a.stream() == st as usize) {
        if a.offset() >= (1 << 19) - rem {
            return 0;
        }
        if a.format() == 0x9a {
            continue;
        }
        let kind = (a.format() - 1) % 12;
        if a.format() > 0x30
            || kind >= 9
            || (kind >= 4 && (rem != 2 || (a.offset() | v.streams[st as usize].stride) & 1 != 0))
        {
            return 0;
        }
    }
    rem
}

unsafe fn non_restart<T: Copy + Into<u32>>(p: *const T, count: usize, marker: u32) -> (u32, u32) {
    let (mut lo, mut hi) = (u32::MAX, 0);
    for i in 0..count {
        let x = unsafe { p.add(i).read_unaligned() }.into();
        if x != marker {
            lo = lo.min(x);
            hi = hi.max(x);
        }
    }
    (lo, hi)
}

type CpuView = unsafe extern "C" fn(*const Indexed) -> *const u8;
type Minmax = unsafe extern "C" fn(*const u8, i32, i32, *mut u32, *mut u32);

// Bound a narrowed lookup only if every attribute has a known width. The
// index callback keeps the renderer's existing residency and ordering checks.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vertex_draw_bytes(
    state: &State,
    st: i32,
    inputs: *const Input,
    n: i32,
    dw: *const Draw,
    di: *const Indexed,
    cpu: CpuView,
    minmax: Minmax,
) -> u64 {
    let view = unsafe { state.view() };
    let Some(stream) = view.streams.get(st as usize) else {
        return 0;
    };
    let mut end = 0;
    for a in unsafe { view.inputs(inputs, n) }.filter(|a| a.stream() == st as usize) {
        let width = Format::of(a.format()).bytes;
        if width == 0 {
            return 0;
        }
        end = end.max(u64::from(a.offset()) + u64::from(width));
    }
    if end == 0 {
        return 0;
    }
    let last = if let Some(last) = stream.last(unsafe { dw.as_ref() }, unsafe { di.as_ref() }) {
        last
    } else {
        if stream.divisor != 0 {
            return 0;
        }
        let p = unsafe { cpu(di) };
        if p.is_null() {
            return 0;
        }
        let d = unsafe { &*di };
        let restart = unsafe { &*state.restart };
        let width = 1 << d.itype;
        let (lo, hi) = if restart.on != 0 && u64::from(restart.index) < (1u64 << (8 * width)) {
            let count = d.count as usize;
            let pair = unsafe {
                match width {
                    1 => non_restart(p, count, restart.index),
                    2 => non_restart(p.cast::<u16>(), count, restart.index),
                    _ => non_restart(p.cast::<u32>(), count, restart.index),
                }
            };
            if pair.0 > pair.1 {
                return 0;
            }
            pair
        } else {
            let (mut lo, mut hi) = (u32::MAX, 0);
            unsafe { minmax(p, width, d.count, &mut lo, &mut hi) };
            (lo, hi)
        };
        let base = i64::from(d.base_vertex);
        let hi = i64::from(hi) + base;
        if i64::from(lo) + base < 0 || hi > i64::from(u32::MAX) {
            return u64::MAX;
        }
        hi as u64
    };
    last.saturating_mul(stream.stride.into())
        .saturating_add(end)
}

#[repr(C)]
struct PullEntry {
    generation: u64,
    present: u32,
    wanted: u32,
    attrs: [u32; 32],
}

#[repr(C)]
struct PullCache {
    slots: [PullEntry; 4],
    next: u32,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vertex_pull(
    state: &State,
    cache: *mut PullCache,
    generation: u64,
    present: u32,
    wanted: u32,
    low: &[u32; 16],
    out: *mut [u32; 32],
    missing: extern "C" fn(u32, u64),
) {
    // Only the replay thread supplies a cache, and only for aligned layouts
    // with all requested buffers resolved. Worker threads share no writes.
    let cache = unsafe { cache.as_mut() };
    if let Some(entry) = cache.as_ref().and_then(|c| {
        c.slots
            .iter()
            .find(|e| e.generation == generation && e.present == present && e.wanted == wanted)
    }) {
        unsafe { out.write(entry.attrs) };
        return;
    }
    let v = unsafe { state.view() };
    let mut result = [0; 32];
    for (target, &a) in result.iter_mut().zip(v.attrs) {
        if a.format() == 0 {
            continue;
        }
        let i = a.stream();
        if i >= 16 {
            *target = a.0;
        } else if wanted >> i & 1 != 0 {
            let addr = v.buffers[i].address;
            if present >> i & 1 == 0 && addr != 0 {
                missing(i as u32, addr)
            }
            *target = a.biased(low[i]);
        }
    }
    unsafe { out.write(result) };
    if let Some(c) = cache {
        c.slots[c.next as usize & 3] = PullEntry {
            generation,
            present,
            wanted,
            attrs: result,
        };
        c.next = c.next.wrapping_add(1);
    }
}

const _: () = {
    assert!(size_of::<Input>() == 6 && size_of::<State>() == 40);
    assert!(size_of::<Draw>() == 48 && size_of::<Indexed>() == 56);
    assert!(size_of::<PullCache>() == 584);
};

// Kept conversions have two lifetimes. Dropping a Metal buffer retires the
// conversion, retaining its key and retry history until an idle sweep.
use crate::metal_helpers::{Map, nvn_hm_del, nvn_hm_get, nvn_hm_put};
use core::{ffi::c_void, mem::offset_of};
unsafe extern "C" {
    fn calloc(count: usize, len: usize) -> *mut u8;
    fn nvn_dirty_now() -> u64;
    fn nvn_dirty_since_span(span: *const c_void, addr: usize, len: usize, stamp: u64) -> i32;
    fn memcmp(a: *const c_void, b: *const c_void, len: usize) -> i32;
}
const IDLE: u64 = 600;
#[repr(C)]
#[derive(Clone, Copy)]
struct Key {
    addr: u64,
    size: u64,
    first: u64,
    count: u64,
    total: u64,
    format: u32,
    offset: u32,
    stride: u32,
    zero: u32,
}
#[repr(C)]
struct Kept {
    key: Key,
    buffer: *mut c_void,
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
const _: () = {
    assert!(size_of::<Key>() == 56 && size_of::<Kept>() == 192);
    assert!(
        offset_of!(Kept, lo) == 80
            && offset_of!(Kept, span) == 160
            && offset_of!(Kept, strikes) == 184
    );
};
type Retire = unsafe extern "C" fn(*mut Kept, i32, i32);

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vertex_invalidate(
    list: *const *mut Kept,
    count: i32,
    los: *const u64,
    his: *const u64,
    ranges: i32,
    retire: Retire,
) {
    // The caller filters empty inputs. Scan backwards because retirement
    // swaps the last entry into the hole. Never borrow the list across it.
    let ends = unsafe { slice::from_raw_parts(his, ranges as usize) };
    for i in (0..count as usize).rev() {
        let e = unsafe { *list.add(i) };
        let (start, len) = unsafe { ((*e).lo, (*e).len) };
        let k = ends.partition_point(|&hi| hi <= start);
        if k < ends.len() && unsafe { *los.add(k) } < start.wrapping_add(len) {
            unsafe { retire(e, 1, 2) }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vertex_sweep(
    map: *mut Map,
    serial: u64,
    release: unsafe extern "C" fn(*mut c_void),
) {
    // Backward-shift deletion moves slots. Gather a bounded batch first.
    let mut idle = [ptr::null_mut::<Kept>(); 256];
    let mut count = 0;
    for i in 0..unsafe { (*map).cap as usize } {
        let e = unsafe { (*(*map).vals.add(i)).cast::<Kept>() };
        if !e.is_null() && serial.wrapping_sub(unsafe { (*e).used }) > IDLE {
            idle[count] = e;
            count += 1;
            if count == idle.len() {
                break;
            }
        }
    }
    for &e in &idle[..count] {
        unsafe {
            nvn_hm_del(map, e.cast());
            release(e.cast());
        }
    }
}

// Only whole pages inside the stream are protected. Compare the shared
// ends against their packed snapshot, or the whole stream if it fits.
#[unsafe(no_mangle)]
unsafe extern "C" fn vk_edges_same(entry: *const Kept) -> i32 {
    let e = unsafe { &*entry };
    let head = if e.protected == 0 {
        e.len
    } else {
        e.page - e.lo
    };
    let tail = e.len - head - e.protected;
    let bytes = e.lo as *const u8;
    let equal = unsafe {
        memcmp(e.edge.cast(), bytes.cast(), head as usize) == 0
            && (tail == 0
                || memcmp(
                    e.edge.add(head as usize).cast(),
                    bytes.add((e.len - tail) as usize).cast(),
                    tail as usize,
                ) == 0)
    };
    equal.into()
}

// Return the eligible entry for Metal allocation. A null result instead
// supplies either a reusable GPU address or zero for a transient conversion.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vertex_keep(
    map: *mut Map,
    key: *const Key,
    src: u64,
    len: u64,
    serial: u64,
    full: i32,
    reused: *mut u64,
    gpu: *mut u64,
    retire: Retire,
) -> *mut Kept {
    let ptr = unsafe { nvn_hm_get(map, key.cast()).cast::<Kept>() };
    let skip = ptr::null_mut();
    if ptr.is_null() {
        if unsafe { (*map).n } < 8192 {
            let slot = unsafe { calloc(1, size_of::<Kept>()).cast::<Kept>() };
            if !slot.is_null() {
                unsafe {
                    (*slot).key = *key;
                    (*slot).used = serial;
                    (*slot).retry = serial.wrapping_add(1);
                    (*slot).signature = vk_sig(src, len);
                    nvn_hm_put(map, key.cast(), slot.cast());
                }
            }
        }
        return skip;
    }
    let e = unsafe { &mut *ptr };
    e.used = serial;
    if e.buffer.is_null() {
        let sig = unsafe { vk_sig(src, len) };
        let changed = sig != e.signature;
        e.signature = sig;
        if serial < e.retry {
            return skip;
        }
        if changed {
            unsafe { retire(ptr, 1, 0) };
            return skip;
        }
        return if full == 0 { ptr } else { skip };
    }
    if e.ok != serial {
        let now = unsafe { nvn_dirty_now() };
        let dirty = e.protected != 0
            && now != e.seen
            && unsafe {
                nvn_dirty_since_span(e.span, e.page as usize, e.protected as usize, e.stamp)
            } != 0;
        if dirty || unsafe { vk_edges_same(e) } == 0 {
            unsafe {
                retire(ptr, 1, i32::from(!dirty));
                (*ptr).signature = vk_sig((*ptr).lo, (*ptr).len);
            }
            return skip;
        }
        e.seen = now;
        e.ok = serial;
        if serial.wrapping_sub(e.kept) > IDLE {
            e.strikes = 0;
        }
    }
    unsafe {
        *reused = (*reused).wrapping_add(e.key.count);
        *gpu = e.gpu;
    }
    skip
}
