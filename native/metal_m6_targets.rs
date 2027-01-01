// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Layered render-pass planning. Replay owns the attachment snapshots, the
//! shader reflection and the pipeline caches. The layer redirect is published
//! only after the amplified pipeline is ready.
use core::{
    ffi::{c_char, c_void},
    mem::MaybeUninit,
    ptr,
};

type Obj = *mut c_void;
type Key = [u64; 53];

#[repr(C)]
struct View {
    flags: u8,
    target: u8,
    level: u8,
    rest: [MaybeUninit<u8>; 13],
}

#[repr(C)]
struct Texture {
    head: [MaybeUninit<u8>; 120],
    serial: u64,
}

#[repr(C)]
struct Targets {
    n: i32,
    color: [*const Texture; 8],
    views: [View; 8],
    active: [u8; 8],
    depth: *const Texture,
    tail: [MaybeUninit<u8>; 24],
}

#[repr(C)]
struct Image {
    width: usize,
    height: usize,
    layers: usize,
    format: u32,
    kind: u32,
}

#[repr(C)]
struct Binding {
    kind: u8,
    write: u8,
    rest: [MaybeUninit<u8>; 26],
}

#[repr(C)]
struct Faces {
    pipelines: *mut Obj,
    previous: *mut Obj,
    previous_key: *mut Key,
    previous_count: *mut i32,
    waits: *mut u64,
}

#[repr(C)]
struct Fragment {
    bindings: [*const Binding; 2],
    counts: [i32; 2],
    channels: u32,
    outputs: u32,
    restart: i32,
}

#[repr(C)]
struct Draw {
    prim: i32,
    first: i32,
    count: i32,
    instances: i32,
    base_instance: i32,
    indirect: u64,
    mdi_count: u64,
    tail: [MaybeUninit<u8>; 8],
}

#[repr(C)]
struct Indexed {
    prim: i32,
    ty: i32,
    count: i32,
    base: i32,
    base_instance: i32,
    instances: i32,
    ibuf: u64,
    indirect: u64,
    mdi_count: u64,
    tail: [MaybeUninit<u8>; 8],
}

#[repr(C)]
struct Plan {
    on: i32,
    count: i32,
    format: u32,
}

const _: () = {
    assert!(size_of::<Targets>() == 240);
    assert!(core::mem::offset_of!(Targets, views) == 72);
    assert!(size_of::<Fragment>() == 40 && size_of::<Image>() == 32);
    assert!(size_of::<Draw>() == 48 && size_of::<Indexed>() == 56);
    assert!(size_of::<Plan>() == 12 && size_of::<Faces>() == 40);
};

unsafe extern "C" {
    fn sm_nc(t: *const Targets) -> i32;
    fn sm_rt_slice(
        a: *const core::ffi::c_void,
        b: *const core::ffi::c_void,
        layer: *mut i32,
    ) -> i32;
    fn sm_scan(
        next: *const u8,
        t: *const Targets,
        layer: i32,
        low: *mut i32,
        high: *mut i32,
        mask: *mut u64,
    ) -> i32;
    static feo_m6_faces: Faces;
}

unsafe extern "C-unwind" {
    fn feo_m6_image(tex: *const Texture, face: i32) -> Image;
    fn feo_m6_reads(program: Obj) -> i32;
    fn feo_m6_regroup(next: *const u8, program: Obj) -> *const u8;
    fn feo_m6_amplify(program: Obj, formats: *const u32) -> i32;
    fn feo_m6_maps() -> i32;
    fn feo_m6_face_key(program: Obj, format: u32, index: i32, key: *mut Key) -> i32;
    fn feo_m6_face_pipeline(program: Obj, key: *const Key) -> Obj;
}

fn mip(size: usize, level: u8) -> usize {
    size.checked_shr(level.into()).unwrap_or(0).max(1)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m6_groupable(bindings: *const Binding, count: i32) -> i32 {
    for i in 0..count {
        let b = unsafe { &*bindings.add(i as usize) };
        if b.write != 0
            || matches!(
                b.kind,
                6 | 13 | 16 | 17 | 19 | 22 | 24 | 28 | 30 | 31 | 33 | 43 | 45
            )
        {
            return 0;
        }
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m6_layers(
    program: Obj,
    targets: *const Targets,
    next: *const u8,
    redirect: *mut *const u8,
    plan: &mut [i32; 3],
    clear: *const [u8; 8],
    depth_clear: i32,
) -> *const c_char {
    if depth_clear != 0 || unsafe { *clear } != [0; 8] {
        return c"clear".as_ptr();
    }
    let mut layer = 0;
    if unsafe { sm_rt_slice(targets.cast(), targets.cast(), &mut layer) } == 0 || layer >= 64 {
        return c"".as_ptr();
    }
    if unsafe { feo_m6_reads(program) } != 0 {
        return c"samples its target".as_ptr();
    }
    let mut formats = [0; 8];
    let mut shape = None;
    let mut layers = usize::MAX;
    let n = unsafe { sm_nc(targets) };
    for (index, format) in formats.iter_mut().enumerate().take(n as usize) {
        let t = unsafe { &*targets };
        let image = unsafe { feo_m6_image(t.color[index], 0) };
        if image.format == 0 {
            return c"texture".as_ptr();
        }
        let view = &t.views[index];
        let level = if view.flags & 1 != 0 { view.level } else { 0 };
        let volume = image.kind == 7;
        let current = (mip(image.width, level), mip(image.height, level), volume);
        if shape.replace(current).is_some_and(|s| s != current) {
            return c"sizes".as_ptr();
        }
        let available = match image.kind {
            7 => mip(image.layers, level),
            3 => image.layers,
            _ => image.layers.wrapping_mul(6),
        };
        layers = layers.min(available);
        *format = image.format;
    }
    let (mut low, mut high, mut mask) = (0, 0, 0);
    let mut scan =
        |start| unsafe { sm_scan(start, targets, layer, &mut low, &mut high, &mut mask) != 0 };
    let mut grouped = ptr::null();
    if !scan(next) {
        grouped = unsafe { feo_m6_regroup(next, program) };
        if grouped.is_null() {
            return c"scan".as_ptr();
        }
        if !scan(grouped) {
            return c"scan after regroup".as_ptr();
        }
    }
    if mask.count_ones() as i32 != high - low + 1 || high as usize >= layers {
        return c"layers".as_ptr();
    }
    if unsafe { feo_m6_amplify(program, formats.as_ptr()) } == 0 {
        return c"pipeline building".as_ptr();
    }
    if !grouped.is_null() {
        unsafe { *redirect = grouped };
    }
    *plan = [1, low, high];
    ptr::null()
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m6_faces_plan(
    program: Obj,
    targets: *const Targets,
    state: &Fragment,
    draw: *const Draw,
    indexed: *const Indexed,
    plan: &mut Plan,
) {
    let targets = unsafe { &*targets };
    let colors = &targets.color[..targets.n.clamp(0, 8) as usize];
    let n = colors.iter().take_while(|t| !t.is_null()).count();
    if n < 4 || colors[n..].iter().any(|t| !t.is_null()) || !targets.depth.is_null() {
        return;
    }
    let (prim, vertices, instances) = if let Some(a) = unsafe { draw.as_ref() } {
        if a.indirect != 0 || a.mdi_count != 0 || a.base_instance != 0 {
            return;
        }
        (a.prim, a.count, a.instances)
    } else {
        let i = unsafe { &*indexed };
        if i.indirect != 0 || i.mdi_count != 0 || (i.prim == 4 && state.restart != 0) {
            return;
        }
        (i.prim, i.count, i.instances)
    };
    if !(3..=6).contains(&vertices) || instances > 1 || !matches!(prim, 4 | 5) {
        return;
    }
    for stage in 0..2 {
        for k in 0..state.counts[stage] {
            if unsafe { (*state.bindings[stage].add(k as usize)).write } != 0 {
                return;
            }
        }
    }
    let serial = unsafe { (*colors[0]).serial };
    if colors[1..n]
        .iter()
        .any(|&t| unsafe { (*t).serial != serial })
        || unsafe { feo_m6_reads(program) } != 0
    {
        return;
    }
    let format = unsafe { feo_m6_image(colors[0], 1) }.format;
    if format == 0 || unsafe { feo_m6_maps() } == 0 {
        return;
    }
    let cache = unsafe { &feo_m6_faces };
    unsafe { cache.pipelines.write_bytes(0, 8) };
    if (0..n).any(|i| state.outputs >> i & 1 == 0 || state.channels >> (i * 4) & 15 == 0) {
        return;
    }
    // The face-zero key uniquely determines the other face keys for this
    // attachment count. Only reuse a complete set, never a pipeline miss.
    let mut waiting = false;
    for i in 0..n {
        let mut key = [0; 53];
        if unsafe { feo_m6_face_key(program, format, i as i32, &mut key) } == 0 {
            return;
        }
        unsafe {
            if i == 0 {
                if *cache.previous_count == n as i32 && *cache.previous_key == key {
                    ptr::copy_nonoverlapping(cache.previous, cache.pipelines, n);
                    break;
                }
                *cache.previous_key = key;
            }
            let pipeline = feo_m6_face_pipeline(program, &key);
            waiting |= pipeline.is_null();
            *cache.pipelines.add(i) = pipeline;
        }
    }
    unsafe {
        if waiting {
            *cache.previous_count = 0;
            *cache.waits = (*cache.waits).wrapping_add(1);
            return;
        }
        *cache.previous_count = n as i32;
        ptr::copy_nonoverlapping(cache.pipelines, cache.previous, n);
    }
    *plan = Plan {
        on: 1,
        count: n as i32,
        format,
    };
}
