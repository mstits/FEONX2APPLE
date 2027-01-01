// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Pipeline keys and descriptor planning. Values in a key are NVN state,
//! while the plans returned to the renderer use Metal enum values.

use crate::metal_helpers::{Map, nvn_hm_del, nvn_hm_get, nvn_hm_put};
use crate::pipeline::pso_color_int_kind as kind;
use core::{
    ffi::{c_char, c_void},
    mem::offset_of,
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};

unsafe extern "C" {
    fn dm_log(format: *const c_char, ...);
    fn CFRelease(o: *const c_void);
    fn free(p: *mut c_void);
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Blend(u64);

#[repr(C)]
#[derive(Clone, Copy)]
struct Stream {
    stride: u32,
    divisor: u32,
}

#[repr(C)]
struct Key {
    vertex: *const c_void,
    fragment: *const c_void,
    colors: [u32; 8],
    depth: u32,
    stencil: u32,
    samples: u32,
    enabled: u32,
    channels: u32,
    coverage: u32,
    blend: [Blend; 8],
    attrs: [u32; 16],
    streams: [Stream; 16],
    logical: [u8; 8],
    function: *const c_void,
    alpha: u32,
    logic: u32,
    high: [u32; 16],
    flags: [u8; 8],
}
const _: () = {
    assert!(size_of::<Key>() == 424 && offset_of!(Key, blend) == 72);
    assert!(offset_of!(Key, streams) == 200 && offset_of!(Key, high) == 352);
};

const ZERO: u8 = 1;
const ONE: u8 = 2;
const SA: u8 = 5;
const INV_SA: u8 = 6;
const DA: u8 = 7;
const INV_DA: u8 = 8;
const ADD: u8 = 1;

fn src1(f: u8) -> bool {
    (0x10..=0x13).contains(&f)
}
fn minmax(e: u8) -> bool {
    matches!(e, 4 | 5)
}

impl Blend {
    // NVN packs the target into bits 0..2, then four 7-bit factors,
    // two 3-bit operations and the advanced mode flags.
    fn factors(self) -> [u8; 4] {
        [3, 10, 17, 24].map(|shift| ((self.0 >> shift) & 127u64) as u8)
    }
    fn equations(self) -> [u8; 2] {
        [31, 34].map(|shift| ((self.0 >> shift) & 7u64) as u8)
    }
    fn mode(self) -> usize {
        ((self.0 >> 37) & 63) as usize
    }
    fn secondary(self) -> bool {
        self.factors().into_iter().any(src1)
    }
    fn resolved(self) -> Self {
        let mode = self.mode();
        if mode == 0 {
            return self;
        }
        // Porter-Duff factors in order from ZERO through PLUS_CLAMPED_ALPHA.
        // The last two components are alpha, independent of RGB at ATOP.
        const RULES: [[u8; 4]; 15] = [
            [ZERO; 4],
            [ONE, ZERO, ONE, ZERO],
            [ZERO, ONE, ZERO, ONE],
            [ONE, INV_SA, ONE, INV_SA],
            [INV_DA, ONE, INV_DA, ONE],
            [DA, ZERO, DA, ZERO],
            [ZERO, SA, ZERO, SA],
            [INV_DA, ZERO, INV_DA, ZERO],
            [ZERO, INV_SA, ZERO, INV_SA],
            [DA, INV_SA, ZERO, ONE],
            [INV_DA, SA, ONE, ZERO],
            [INV_DA, INV_SA, INV_DA, INV_SA],
            [ONE; 4],
            [ONE; 4],
            [ONE; 4],
        ];
        let straight = self.0 & (1 << 43) != 0;
        let overlap = (self.0 >> 44) & 3;
        if let Some(mut factors) = RULES.get(mode.wrapping_sub(5)).copied()
            && overlap == 0
            && (!straight || matches!(factors[0], ONE | ZERO))
        {
            if straight && factors[0] == ONE {
                factors[0] = SA;
            }
            let [sr, dr, sa, da] = factors.map(u64::from);
            return Self(
                (self.0 & !(((1 << 34) - 1) << 3))
                    | (sr << 3)
                    | (dr << 10)
                    | (sa << 17)
                    | (da << 24)
                    | (1 << 31)
                    | (1 << 34),
            );
        }
        // Pipelines can be compiled by several workers at once.
        static WARNED: AtomicU64 = AtomicU64::new(0);
        let bit = 1u64 << mode;
        if WARNED.load(Ordering::Relaxed) & bit == 0
            && WARNED.fetch_or(bit, Ordering::Relaxed) & bit == 0
        {
            let prefix = if straight { c"not " } else { c"" };
            unsafe {
                dm_log(c"[dm] [RED] advanced blend mode %#x (overlap %d, %spremultiplied source) has no fixed-function equivalent: the state's blend functions are used".as_ptr(),
                mode as u32,overlap as i32,prefix.as_ptr())
            };
        }
        self
    }
}

#[unsafe(no_mangle)]
extern "C" fn adv_blend(b: Blend) -> Blend {
    b.resolved()
}
#[unsafe(no_mangle)]
extern "C" fn blend_reads_src1(b: Blend) -> i32 {
    b.secondary().into()
}

#[unsafe(no_mangle)]
extern "C" fn pso_reads_src1(key: &Key, merged: i32) -> i32 {
    (key.enabled & 1 != 0
        && key.colors.iter().enumerate().any(|(i, &f)| {
            f != 0
                && (if merged != 0 {
                    key.logical[i] == 0
                } else {
                    i == 0
                })
                && kind(f) == 0
        })
        && key.blend[0].resolved().secondary())
    .into()
}

#[unsafe(no_mangle)]
extern "C" fn feo_pipeline_keep_mrt(key: &Key, known: i32, outputs: u32, dual: i32) -> i32 {
    (key.logic == 0
        && pso_reads_src1(key, 0) != 0
        && (known == 0 || (outputs & 3 == 3 && dual != 0))
        && key.colors[1..].iter().any(|&c| c != 0))
    .into()
}

// Class bits are split into eight unsigned and eight signed targets.
// A reflection predating typed outputs declares each written output float.
#[unsafe(no_mangle)]
extern "C" fn feo_pipeline_classes(
    colors: &[u32; 8],
    declared: u32,
    unsigned: u32,
    signed: u32,
    classes: &mut u32,
) -> i32 {
    let mut actual = 0;
    let mut need = false;
    for (i, &f) in colors.iter().enumerate() {
        let bit = 1 << i;
        if f == 0 || declared & bit == 0 {
            continue;
        }
        let requested = if unsigned & bit != 0 {
            1
        } else if signed & bit != 0 {
            2
        } else {
            0
        };
        let class = kind(f);
        need |= requested != class;
        actual |= match class {
            1 => bit,
            2 => bit << 8,
            _ => 0,
        };
    }
    *classes = actual;
    need.into()
}

// RGB9E5 shares the exponent and cannot be written by component.
#[unsafe(no_mangle)]
extern "C" fn mtl_color_write_mask(format: usize, mask: u32) -> usize {
    if format == 93 {
        if mask & 7 != 0 { 15 } else { 0 }
    } else {
        (mask.reverse_bits() >> 28) as usize
    }
}

fn float_target(f: u32) -> bool {
    matches!(f, 25 | 55 | 65 | 92 | 105 | 115 | 125)
}

fn metal_factor(f: u8) -> u8 {
    match f {
        1..=6 | 11 | 0x10..=0x13 => f - 1,
        7 | 8 => f + 1,
        9 | 10 => f - 3,
        0x61..=0x64 => f - 0x61 + 11,
        _ => 1,
    }
}

fn metal_op(e: u8) -> u8 {
    if (2..=5).contains(&e) { e - 1 } else { 0 }
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Attachment {
    mask: u8,
    enabled: u8,
    factors: [u8; 4],
    operations: [u8; 2],
}

#[unsafe(no_mangle)]
extern "C" fn feo_pipeline_colors(
    key: &Key,
    merged: i32,
    known: i32,
    outputs: u32,
    components: u32,
    dual: i32,
    dual_fn: i32,
    plans: &mut [Attachment; 8],
) {
    for (i, out) in plans.iter_mut().enumerate() {
        *out = Attachment::default();
        let f = key.colors[i];
        let slot = if merged != 0 {
            key.logical[i] as usize
        } else {
            i
        };
        if f == 0 || slot >= 8 {
            continue;
        }
        // The secondary source consumes output 1. Unwritten attachments
        // and unmapped components must keep their previous contents.
        if known != 0 && (outputs & (1 << slot) == 0 || (dual_fn != 0 && slot > 0)) {
            continue;
        }
        out.mask =
            mtl_color_write_mask(f as usize, (key.channels & components) >> (4 * slot)) as u8;
        if key.logic != 0 || key.enabled & (1 << slot) == 0 || kind(f) != 0 {
            continue;
        }
        let b = key.blend[slot].resolved();
        let mut factors = b.factors();
        if known != 0 && (slot != 0 || outputs & 2 == 0 || (dual != 0 && dual_fn == 0)) {
            // An absent second source is zero. Its complemented factors
            // therefore contribute one without requiring a dual-source shader.
            for v in &mut factors {
                if src1(*v) {
                    *v = ZERO + (*v & 1);
                }
            }
        }
        let ops = b.equations();
        // Bypass the float blender on a direct replacement to preserve Inf.
        if float_target(f) && factors == [ONE, ZERO, ONE, ZERO] && ops == [ADD, ADD] {
            continue;
        }
        out.enabled = 1;
        out.factors = factors.map(metal_factor);
        out.operations = ops.map(metal_op);
    }
}

const IDENTITY: [u8; 8] = [0, 1, 2, 3, 4, 5, 6, 7];

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pipeline_zero(
    colors: &[u32; 8],
    map: *const [u8; 8],
    enabled: u32,
    states: &[Blend; 8],
) -> u32 {
    let map = unsafe { map.as_ref() }.unwrap_or(&IDENTITY);
    let mut word = 0;
    for (&format, &slot) in colors.iter().zip(map) {
        if slot >= 8 || enabled & (1 << slot) == 0 || !float_target(format) {
            continue;
        }
        let b = states[slot as usize].resolved();
        let [src, dst, ..] = b.factors();
        if minmax(b.equations()[0]) || matches!(dst, 3 | 4) || src1(dst) {
            continue;
        }
        // A zero source weight suppresses NaN only when the destination
        // factor cannot depend on the replaced source.
        word |= match src {
            SA => 1,
            INV_SA => 2,
            _ => 0,
        } << (2 * slot);
    }
    word
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pipeline_round(
    colors: &[u32; 8],
    map: *const [u8; 8],
    enabled: u32,
    states: &[Blend; 8],
    logic: i32,
    half: extern "C" fn() -> i32,
) -> u32 {
    let map = unsafe { map.as_ref() }.unwrap_or(&IDENTITY);
    let mut word = 0;
    for (&format, &slot) in colors.iter().zip(map) {
        if slot >= 8 {
            continue;
        }
        let class = match format {
            10 | 30 | 70 | 80 => 1,
            20 | 60 | 110 => 2,
            90 | 94 => 3,
            25 | 65 | 115 if half() != 0 => 4,
            _ => continue,
        };
        if logic == 0 && enabled & (1 << slot) != 0 {
            let b = states[slot as usize].resolved();
            if b.mode() != 0 || !b.equations().into_iter().all(minmax) {
                continue;
            }
        }
        word |= class << (3 * slot);
    }
    word
}

fn unorm(f: u32) -> Option<[u32; 4]> {
    Some(match f {
        10 | 30 | 70 | 80 => [255; 4],
        20 | 60 | 110 => [65535; 4],
        90 => [1023, 1023, 1023, 3],
        40 => [31, 63, 31, 255],
        43 => [31, 31, 31, 1],
        _ => return None,
    })
}

#[unsafe(no_mangle)]
extern "C" fn feo_pipeline_masks(colors: &[u32; 8], out: &mut [[u32; 4]; 8]) {
    for (&format, mask) in colors.iter().zip(out) {
        *mask = match format {
            13 | 33 | 73 => [255; 4],
            23 | 63 | 113 => [65535; 4],
            91 => [1023, 1023, 1023, 3],
            _ if kind(format) != 0 => [u32::MAX; 4],
            _ => unorm(format).unwrap_or_default(),
        };
    }
}

// Return enable / disable, or the existing RED_ONCE reason so the
// renderer can include the shader key in its diagnostic.
#[unsafe(no_mangle)]
extern "C" fn feo_pipeline_logic(
    key: &Key,
    outputs: u32,
    merged: i32,
    typed: i32,
    alpha: i32,
    side: i32,
) -> i32 {
    let mut any = false;
    let mut normalized = false;
    let mut integer = false;
    let mut unsigned = false;
    for (i, &format) in key.colors.iter().enumerate() {
        if format == 0 {
            continue;
        }
        unsigned |= kind(format) == 1;
        if outputs & (1 << i) == 0 || key.channels & (15 << (4 * i)) == 0 {
            continue;
        }
        any = true;
        normalized |= unorm(format).is_some();
        integer |= kind(format) != 0;
    }
    if !any {
        0
    } else if merged != 0 {
        134
    } else if (typed == 0 || !unsigned) && (integer || !normalized) {
        133
    } else if key.alpha != 0 && (typed == 0 || alpha == 0) {
        142
    } else if typed == 0 && side == 0 {
        135
    } else {
        1
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pipeline_alpha(
    colors: &[u32; 8],
    map: *const [u8; 8],
    func: u32,
    components: u32,
) -> i32 {
    if func != 1 && components & 8 == 0 {
        return 0;
    }
    let slots = unsafe { map.as_ref() }.unwrap_or(&IDENTITY);
    (!colors
        .iter()
        .zip(slots)
        .any(|(&f, &slot)| slot == 0 && kind(f) != 0))
    .into()
}

#[unsafe(no_mangle)]
extern "C" fn stencil_face_may_write(
    write: u32,
    read: u32,
    compare: u8,
    fail: u8,
    zfail: u8,
    pass: u8,
    depth: i32,
) -> i32 {
    const KEEP: u8 = 1;
    const REPLACE: u8 = 3;
    if write & 255 == 0 {
        return 0;
    }
    let z = if depth != 0 { zfail } else { KEEP };
    let passes = z != KEEP || pass != KEEP;
    match compare {
        1 => (fail != KEEP).into(),
        8 => passes.into(),
        // EQUAL already matches the reference on every writable bit.
        3 if write & !read & 255 == 0
            && fail == KEEP
            && matches!(z, KEEP | REPLACE)
            && matches!(pass, KEEP | REPLACE) =>
        {
            0
        }
        _ => (fail != KEEP || passes).into(),
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_pipeline_written(
    colors: &[*const c_void; 8],
    count: i32,
    outputs: u32,
    components: u32,
    enabled: u32,
    b: Blend,
) -> u8 {
    let n = if enabled & 1 != 0 && b.secondary() {
        count.min(1)
    } else {
        count
    };
    let mut mask = 0;
    for (i, slot) in colors.iter().take(n.max(0) as usize).enumerate() {
        if !slot.is_null() && outputs & (1 << i) != 0 && components & (15 << (4 * i)) != 0 {
            mask |= 1 << i;
        }
    }
    mask
}

// The renderer serializes all mutations. Each map slot owns one retained
// reference. Transfers between hot and warm neither release nor re-retain it.
type Object = *mut c_void;
const PRESENT: Object = ptr::without_provenance_mut(1);
type Retire = unsafe extern "C" fn(Object, *const c_void);

#[unsafe(no_mangle)]
unsafe extern "C" fn pso_gen_peek(hot: *const Map, warm: *const Map, key: *const u8) -> Object {
    let value = unsafe { nvn_hm_get(hot, key) };
    if value.is_null() {
        unsafe { nvn_hm_get(warm, key) }
    } else {
        value
    }
}

unsafe fn release(old: Object) {
    if !old.is_null() {
        unsafe { CFRelease(old) }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pso_gen_get_ex(
    hot: *mut Map,
    evict: *mut Map,
    warm: *mut Map,
    key: *const u8,
    evictable: *mut i32,
) -> Object {
    let value = unsafe { nvn_hm_get(hot, key) };
    if !value.is_null() {
        if !evictable.is_null() {
            unsafe { *evictable = i32::from(!nvn_hm_get(evict, key).is_null()) };
        }
        return value;
    }
    let value = unsafe { nvn_hm_del(warm, key) };
    if !value.is_null() {
        unsafe {
            release(nvn_hm_put(hot, key, value));
            nvn_hm_put(evict, key, PRESENT);
        }
    }
    if !evictable.is_null() {
        unsafe { *evictable = i32::from(!value.is_null()) };
    }
    value
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pipeline_store(
    hot: *mut Map,
    evict: *mut Map,
    warm: *mut Map,
    key: *const u8,
    value: Object,
    evictable: i32,
) {
    if value.is_null() {
        return;
    }
    unsafe {
        release(nvn_hm_del(warm, key));
        release(nvn_hm_put(hot, key, value));
        if evictable != 0 {
            nvn_hm_put(evict, key, PRESENT);
        } else {
            nvn_hm_del(evict, key);
        }
    }
}

unsafe fn drain(map: *mut Map, mut take: impl FnMut(*const u8, Object)) -> u32 {
    // Retirement can inspect the renderer. Do not keep a Rust borrow of
    // the map alive while ownership passes to the retirement callback.
    let (cap, keys, values, len) = unsafe { ((*map).cap, (*map).keys, (*map).vals, (*map).klen) };
    if cap == 0 {
        return 0;
    }
    let mut count = 0;
    for i in 0..cap as usize {
        let slot = unsafe { values.add(i) };
        let value = unsafe { *slot };
        if !value.is_null() {
            unsafe { *slot = ptr::null_mut() };
            take(unsafe { keys.add(i * len as usize) }, value);
            count += 1;
        }
    }
    unsafe {
        free(keys.cast());
        free(values.cast());
        (*map).keys = ptr::null_mut();
        (*map).vals = ptr::null_mut();
        (*map).cap = 0;
        (*map).n = 0;
    }
    count
}

// Drain alone when hot and evict are null. Only entries explicitly marked
// evictable during insertion or promotion move to the next warm generation.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pipeline_rotate(
    hot: *mut Map,
    evict: *mut Map,
    warm: *mut Map,
    trimmed: *mut Map,
    retire: Retire,
    context: *const c_void,
) -> u32 {
    let dropped = unsafe {
        drain(warm, |key, value| {
            if !trimmed.is_null() {
                nvn_hm_put(trimmed, key, PRESENT);
            }
            retire(value, context);
        })
    };
    if !evict.is_null() {
        unsafe {
            drain(evict, |key, _| {
                let value = nvn_hm_del(hot, key);
                if !value.is_null() {
                    let old = nvn_hm_put(warm, key, value);
                    if !old.is_null() {
                        retire(old, context);
                    }
                }
            });
        }
    }
    dropped
}

#[repr(C)]
struct Input {
    location: u8,
    class: u8,
    attribute: u8,
    shadows: [u8; 3],
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pipeline_layout(
    key: &mut Key,
    inputs: *const Input,
    count: i32,
    attributes: &[u32; 32],
    len: i32,
    streams: &[Stream; 16],
) {
    for i in 0..count.max(0) as usize {
        let a = unsafe { (*inputs.add(i)).attribute as usize };
        if a >= len.clamp(0, 32) as usize {
            continue;
        }
        let attr = attributes[a];
        if a < 16 {
            key.attrs[a] = attr;
        } else {
            key.high[a - 16] = attr;
        }
        let slot = (attr >> 27) as usize;
        if slot < 16 {
            key.streams[slot] = streams[slot];
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn pso_key_vbuf_bias(key: &mut Key, bias: u32) {
    if bias == 0 {
        return;
    }
    // Add two address bits to the 19-bit offset without carrying into
    // the five-bit stream field.
    const FIELD: u32 = 0x7ffff << 8;
    for attr in key.attrs.iter_mut().chain(&mut key.high) {
        let stream = *attr >> 27;
        if *attr & 255 != 0 && stream < 16 {
            let delta = (bias >> (stream * 2)) & 3;
            *attr = (*attr & !FIELD) | (((*attr & FIELD) + (delta << 8)) & FIELD);
        }
    }
}

// The pending-build table is locked by the caller. A single scan finds a
// duplicate, the first free slot or the oldest completed unclaimed job.
#[repr(C)]
struct Pending {
    key: Key,
    state: Object,
    descriptor: Object,
    used: i32,
    done: i32,
    running: i32,
    demand: i32,
    taking: i32,
    archived: i32,
    off: u64,
    pair: [u32; 2],
    generation: u32,
    order: u64,
}
const _: () = {
    assert!(
        size_of::<Pending>() == 496
            && offset_of!(Pending, used) == 440
            && offset_of!(Pending, order) == 488
    );
};
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pipeline_slot(slots: *const Pending, key: *const Key, spec: i32) -> i32 {
    let mut free = -1;
    let mut oldest = None;
    let mut active = 0;
    for i in 0..384 {
        let p = unsafe { slots.add(i) };
        if unsafe { (*p).used } == 0 {
            if free < 0 {
                free = i as i32;
            }
            continue;
        }
        // Key bytes are fully initialized by pso_key_fill or deserialization.
        // Compare exactly the bytes hashed by the pipeline cache.
        let same =
            unsafe { *p.cast::<[u8; size_of::<Key>()]>() == *key.cast::<[u8; size_of::<Key>()]>() };
        if same {
            return if spec < 0 { i as i32 } else { -1 };
        }
        if spec < 0 {
            continue;
        }
        unsafe {
            if (*p).done == 0 {
                active += i32::from((*p).demand == 0);
            } else if free < 0
                && (*p).taking == 0
                && oldest.is_none_or(|(order, _)| (*p).order < order)
            {
                oldest = Some(((*p).order, i as i32));
            }
        }
    }
    if spec < 0 || (spec == 1 && active >= 2) {
        -1
    } else if free >= 0 {
        free
    } else {
        oldest.map_or(-1, |(_, slot)| slot)
    }
}

// The vertex module owns the format tables and class-selection rules. These
// are the same C ABI entry points used at draw time by the CPU conversion.
unsafe extern "C" {
    fn vfmt(format: i32) -> usize;
    fn vattr_bytes(format: i32) -> i32;
    fn feo_vertex_convert(input: &Input, format: i32, flags: i32) -> i32;
    fn feo_vertex_class(input: &Input, format: i32, flags: i32) -> i32;
}

#[repr(C)]
struct Vertex {
    stride: usize,
    offset: u32,
    rate: u32,
    format: u8,
    buffer: u8,
    step: u8,
}
impl Vertex {
    fn assign(&mut self, format: u8, offset: u32, buffer: usize) {
        self.format = format;
        self.offset = offset;
        self.buffer = buffer as u8;
    }
    fn layout(&mut self, stride: usize, stream: Stream) {
        self.stride = stride;
        (self.step, self.rate) = match stream {
            Stream { stride: 0, .. } => (0, 0),
            Stream { divisor: 0, .. } => (1, 1),
            s => (2, s.divisor),
        };
    }
}

fn vector(class: u8) -> u8 {
    match class {
        1 => 39,
        2 => 35,
        _ => 31,
    } // UInt4, Int4, Float4
}

fn constant(plan: &mut [Vertex; 31], loc: usize, class: u8, offset: u32) {
    if loc < plan.len() {
        plan[loc].assign(vector(class), offset, 30);
        plan[30].layout(
            32,
            Stream {
                stride: 0,
                divisor: 0,
            },
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pipeline_vertices(
    key: &Key,
    inputs: *const Input,
    count: i32,
    on: i32,
    plan: &mut [Vertex; 31],
    for_class: extern "C" fn(usize, i32, i32) -> usize,
    warning: extern "C" fn(i32, u32, u32, u32),
) {
    let mut conversions = 0;
    for i in 0..count.max(0) as usize {
        let v = unsafe { &*inputs.add(i) };
        let loc = v.location as usize;
        let attr = match v.attribute {
            a @ 0..=15 => key.attrs[a as usize],
            a @ 16..=31 => key.high[a as usize - 16],
            _ => 0,
        };
        let format = (attr & 255) as i32;
        let vf = unsafe { vfmt(format) };
        let class = unsafe { feo_vertex_class(v, format, on) } as u8;
        let at = if class == v.class {
            loc
        } else {
            v.shadows[class as usize] as usize
        };
        if on & 1 != 0 {
            if at != loc {
                constant(plan, loc, v.class, 0);
            }
            for (q, &shadow) in v.shadows.iter().enumerate() {
                if shadow != 255 && shadow as usize != at {
                    constant(plan, shadow as usize, q as u8, 0);
                }
            }
        }
        if loc >= plan.len() || at >= plan.len() {
            continue;
        }
        let st = (attr >> 27) as usize;
        let Some(&stream) = key.streams.get(st) else {
            constant(plan, at, class, 0);
            continue;
        };
        if conversions < 12 && unsafe { feo_vertex_convert(v, format, on) } != 0 {
            conversions += 1;
            plan[loc].assign(vector(v.class), 0, conversions);
            plan[conversions].layout(16, stream);
            continue;
        }
        if vf == 0 {
            if format != 0 {
                warning(format, 0, 0, 0);
            }
            // The zero buffer holds (0,0,0,1) at offset 16 only for a
            // missing input. Unused shadow declarations read all zeros.
            constant(plan, at, class, if format == 0 { 16 } else { 0 });
            continue;
        }
        let slot = if st < 14 { 16 + st } else { st };
        let offset = attr >> 8 & 0x7ffff;
        let mapped = for_class(vf, class.into(), format);
        plan[at].assign(mapped as u8, offset, slot);
        let bytes = unsafe { vattr_bytes(format) } as u32;
        let bytes = if bytes == 0 { 4 } else { bytes };
        let end = offset + bytes;
        let old = plan[slot].stride;
        let stride = if stream.stride == 0 {
            // The offline Metal compiler requires a constant layout wide
            // enough for every attribute even though its step rate is zero.
            old.max(end.next_multiple_of(4) as usize)
        } else if old == usize::MAX {
            old
        } else if end > stream.stride {
            warning(format, bytes, offset, stream.stride);
            usize::MAX
        } else {
            stream.stride as usize
        };
        plan[slot].layout(stride, stream);
    }
}

// Graphics programs can be bound one stage at a time. The backing programs
// live in the renderer because draws and saved states keep pointers to them.
// Only the serial field is read here. The command payload can contain padding.
#[repr(C)]
struct Program {
    payload: [core::mem::MaybeUninit<u8>; 104],
    serial: u64,
}
type Combo = [u64; 5];
const SLOTS: usize = 512;
const MASK: usize = 1023;
#[repr(C)]
struct Combinations {
    keys: [Combo; SLOTS],
    index: [u16; MASK + 1], // one-based ring position, zero terminates a probe
    len: u32,
    next: u32,
}

fn home(stages: &Combo) -> usize {
    const SEED: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut h = SEED;
    for &stage in stages {
        h ^= stage
            .wrapping_add(SEED)
            .wrapping_add(h << 6)
            .wrapping_add(h >> 2);
    }
    (h ^ (h >> 32)) as usize & MASK
}
impl Combinations {
    fn find(&self, key: &Combo, start: usize) -> Option<usize> {
        let mut at = start;
        while self.index[at] != 0 {
            let slot = self.index[at] as usize - 1;
            if &self.keys[slot] == key {
                return Some(slot);
            }
            at = (at + 1) & MASK;
        }
        None
    }

    fn victim(&mut self) -> usize {
        if self.len < SLOTS as u32 {
            self.len += 1;
            self.len as usize - 1
        } else {
            let slot = self.next;
            self.next = self.next.wrapping_add(1);
            slot as usize % SLOTS
        }
    }

    fn remove(&mut self, slot: usize) {
        let mut hole = home(&self.keys[slot]);
        while self.index[hole] != slot as u16 + 1 {
            if self.index[hole] == 0 {
                return;
            }
            hole = (hole + 1) & MASK;
        }
        // Shift back exactly the entries whose probe crossed the hole.
        let mut next = (hole + 1) & MASK;
        while self.index[next] != 0 {
            let origin = home(&self.keys[self.index[next] as usize - 1]);
            if hole.wrapping_sub(origin) & MASK < next.wrapping_sub(origin) & MASK {
                self.index[hole] = self.index[next];
                hole = next;
            }
            next = (next + 1) & MASK;
        }
        self.index[hole] = 0;
    }

    fn insert(&mut self, key: Combo, mut at: usize, slot: usize) {
        self.keys[slot] = key;
        while self.index[at] != 0 {
            at = (at + 1) & MASK;
        }
        self.index[at] = slot as u16 + 1;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pipeline_stages(
    cache: *mut Combinations,
    programs: *mut Program,
    bound: *mut [*const Program; 5],
    current: *const Program,
    program: *const Program,
    mut stages: i32,
    mask: u8,
    build: unsafe extern "C" fn(*mut Program),
) -> *const Program {
    // A complete graphics bind of a fragment-only program preserves the
    // earlier vertex stage. A mesh or unresolved stage can still replace it.
    if mask & 0x1e != 0 && mask & 0xc1 == 0 {
        stages &= !1;
    }
    let slots = unsafe { &mut *bound };
    for (i, p) in slots.iter_mut().enumerate() {
        if stages & (1 << i) != 0 {
            *p = program;
        }
    }
    let base = if slots[0].is_null() {
        slots[4]
    } else {
        slots[0]
    };
    if base.is_null() {
        return ptr::null();
    }
    let serial = unsafe { (*base).serial };
    if !slots[1].is_null()
        && slots[1..]
            .iter()
            .all(|&p| p.is_null() || p == base || (serial != 0 && unsafe { (*p).serial } == serial))
    {
        return base;
    }
    let key = slots.map(|p| {
        if p.is_null() {
            return 0;
        }
        match unsafe { (*p).serial } {
            0 => p as u64 | (1 << 63),
            value => value,
        }
    });
    let start = home(&key);
    let history = unsafe { &mut *cache };
    if let Some(i) = history.find(&key, start) {
        return unsafe { programs.add(i) };
    }
    let mut victim = history.victim();
    // The caller detects changed bindings by pointer comparison. Recycling
    // the active slot would make it reuse the old program's arguments.
    if ptr::eq(unsafe { programs.add(victim) }, current) {
        victim = history.victim();
    }
    let slot = unsafe { programs.add(victim) };
    if unsafe { (*slot).serial } != 0 {
        history.remove(victim);
    }
    unsafe { build(slot) };
    unsafe { (*cache).insert(key, start, victim) };
    slot
}
