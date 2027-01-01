// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Texture storage readback and render-target mirror queue. Only the replay
//! thread accesses this queue. A pending record owns a retained texture. The
//! retain moves to the deferred queue or is released after the direct store.
use super::{Id, Object, Owned, objc_msgSend, objc_release, objc_retain, sel_registerName};
use crate::layout::{TexDesc, TexLayout, g_nvn_fmt_lut};
use core::{
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr,
};
use std::sync::OnceLock;

const CAP: usize = 256;
#[repr(C)]
#[derive(Clone, Copy)]
struct Texture {
    magic: u32,
    desc: TexDesc,
    flags: [MaybeUninit<u8>; 4],
    layout: TexLayout,
    memory: *const u8,
    pool: *const c_void,
    owner: [MaybeUninit<u64>; 2],
    serial: u64,
}

type Tex = *const Texture;

#[repr(C)]
struct Region {
    x: i32,
    y: i32,
    z: i32,
    w: i32,
    h: i32,
    d: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Geometry {
    base: u64,
    stride: u64,
    xb0: u32,
    xb1: u32,
    y: u32,
    rows: u32,
    th: u32,
    td: u32,
    columns: u32,
    blocks_y: u32,
    volume: u32,
    z: u32,
    linear: u32,
    bpb: u32,
    level: u32,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Active {
    texture: Texture,
    object: Object,
    level: u32,
    slice: u32,
    count: u32,
    attachment: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Mirror {
    texture: Texture,
    object: Object,
    level: u32,
    slice: u32,
    count: u32,
    lo: u64,
    hi: u64,
}

#[repr(C)]
struct Plan {
    geometry: Geometry,
    pitch: usize,
    image: usize,
    offset: usize,
    bytes: usize,
    end: i32,
    index: i32,
    shift: i32,
    ok: i32,
}

#[repr(C)]
struct Queue {
    active: *mut Active,
    nactive: *mut i32,
    entries: *mut Mirror,
    count: *mut i32,
    flushing: *mut i32,
    low: *mut u64,
    high: *mut u64,
}

const _: () = {
    assert!(size_of::<Texture>() == 128 && offset_of!(Texture, serial) == 120);
    assert!(size_of::<Active>() == 152 && offset_of!(Active, attachment) == 148);
    assert!(size_of::<Geometry>() == 88 && offset_of!(Geometry, left) == 68);
    assert!(size_of::<Mirror>() == 168 && offset_of!(Mirror, lo) == 152);
    assert!(size_of::<Plan>() == 136 && offset_of!(Plan, end) == 120);
};

type Prepare = unsafe extern "C" fn(&Mirror, *mut Geometry, *mut i32) -> i32;
unsafe extern "C" {
    static feo_m2_queue: Queue;
    fn nvn_sparse_pool(pool: *const c_void) -> i32;
    fn feo_gsb_geom(
        t: Tex,
        level: u32,
        first: u32,
        n: u32,
        r: *const Region,
        g: *mut Geometry,
    ) -> i32;
    fn feo_rtmd_merge(
        entries: *mut Mirror,
        count: *mut i32,
        new: *mut Mirror,
        release: unsafe extern "C" fn(Id),
    ) -> i32;
    fn feo_rtmd_plan(entries: *const Mirror, count: i32, out: *mut Plan, prepare: Prepare) -> i32;
    fn feo_m2_st_target(t: Tex) -> i32;
    fn feo_m2_st_host(t: Tex, mt: Object) -> i32;
    fn feo_m2_st_missed(t: Tex, level: u32, why: *const c_char);
    fn feo_m2_st_hazard(t: Tex);
    fn feo_m2_st_pso() -> Object;
    fn feo_m2_st_buffer(bytes: usize) -> Object;
    fn feo_m2_st_blit() -> Object;
    fn feo_m2_st_copy(
        encoder: Object,
        mt: Object,
        level: u32,
        slice: u32,
        g: *const Geometry,
        offset: usize,
        pitch: usize,
        img: usize,
    );
    fn feo_m2_st_shift(t: Tex, mt: Object) -> i32;
    fn feo_m2_st_swap(
        addr: u64,
        pitch: usize,
        img: usize,
        width: usize,
        rows: u32,
        count: u32,
        shift: i32,
    ) -> i32;
    fn feo_m2_st_swizzle(
        encoder: Object,
        pso: Object,
        t: Tex,
        g: *const Geometry,
        count: u32,
        addr: u64,
        pitch: usize,
        img: usize,
        noted: i32,
    ) -> Object;
    fn feo_m2_st_overflow();
    fn feo_m2_st_end_pass();
    fn feo_m2_st_end_copy();
    fn feo_m2_st_end_batch();
    fn feo_m2_st_command() -> i32;
    fn feo_m2_st_note(t: Tex);
}

const BAD_HOST: &core::ffi::CStr = c"the host texture does not hold its bytes";
const BAD_REGION: &core::ffi::CStr = c"a region or layout the store does not take";
const NO_BUFFER: &core::ffi::CStr = c"no staging buffer";

fn prepare_image(
    t: Tex,
    mt: Object,
    level: u32,
    slice: u32,
    n: u32,
    r: *const Region,
) -> Option<Geometry> {
    if unsafe { feo_m2_st_host(t, mt) } == 0 || level as usize >= mt.mips() {
        unsafe { feo_m2_st_missed(t, level, BAD_HOST.as_ptr()) }
        return None;
    }
    let mut g = Geometry::default();
    if unsafe { feo_gsb_geom(t, level, slice, n, r, &mut g) } != 0
        || g.bpb == 0
        || !16u32.is_multiple_of(g.bpb)
    {
        unsafe { feo_m2_st_missed(t, level, BAD_REGION.as_ptr()) }
        return None;
    }
    if g.volume == 0 {
        let layers = mt.arrays() * if matches!(mt.kind(), 5 | 6) { 6 } else { 1 };
        if slice.wrapping_add(n) as usize > layers {
            return None;
        }
    }
    Some(g)
}

unsafe extern "C" fn plan_entry(m: &Mirror, geometry: *mut Geometry, shift: *mut i32) -> i32 {
    if unsafe { feo_m2_st_target(&m.texture) } == 0 {
        return 0;
    }
    let Some(g) = prepare_image(&m.texture, m.object, m.level, m.slice, m.count, ptr::null())
    else {
        return 0;
    };
    unsafe {
        geometry.write(g);
        shift.write(feo_m2_st_shift(&m.texture, m.object))
    }
    1
}

impl Plan {
    fn pad(&self) -> usize {
        self.offset + (self.geometry.xb0 & 15) as usize
    }
    fn copy(&self, encoder: Object, mt: Object, level: u32, first: u32, count: u32) {
        for z in 0..count {
            let offset = self
                .pad()
                .wrapping_add((z as usize).wrapping_mul(self.image));
            unsafe {
                feo_m2_st_copy(
                    encoder,
                    mt,
                    level,
                    first + z,
                    &self.geometry,
                    offset,
                    self.pitch,
                    self.image,
                )
            }
        }
    }
    fn convert(&self, gpu: u64, count: u32) -> bool {
        self.shift == 0
            || unsafe {
                feo_m2_st_swap(
                    gpu.wrapping_add(self.pad() as u64),
                    self.pitch,
                    self.image,
                    (self.geometry.xb1 - self.geometry.xb0) as usize,
                    self.geometry.rows,
                    count,
                    self.shift,
                ) != 0
            }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gsb_store(
    t: Tex,
    mt: Object,
    level: u32,
    slice: u32,
    n: u32,
    r: *const Region,
) {
    if n == 0 || !mt.present() || unsafe { feo_m2_st_target(t) } == 0 {
        return;
    }
    unsafe { feo_m2_st_hazard(t) }
    let Some(g) = prepare_image(t, mt, level, slice, n, r) else {
        return;
    };
    let pitch = ((g.xb1 - (g.xb0 & !15)) as usize + 15) & !15;
    let image = pitch.wrapping_mul(g.rows as usize);
    let bytes = image.wrapping_mul(n as usize);
    let buffer = unsafe { feo_m2_st_buffer(bytes) };
    if !buffer.present() {
        unsafe { feo_m2_st_missed(t, level, NO_BUFFER.as_ptr()) }
        return;
    }
    let mut plan = Plan {
        geometry: g,
        pitch,
        image,
        offset: 0,
        bytes,
        end: 1,
        index: 0,
        shift: 0,
        ok: 1,
    };
    plan.copy(unsafe { feo_m2_st_blit() }, mt, level, slice, n);
    plan.shift = unsafe { feo_m2_st_shift(t, mt) };
    let addr = message!(buffer.0,c"gpuAddress";u64);
    if plan.convert(addr, n) {
        unsafe {
            feo_m2_st_swizzle(
                Object::default(),
                feo_m2_st_pso(),
                t,
                &g,
                n,
                addr,
                pitch,
                image,
                0,
            );
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gsb_store_buf(
    t: Tex,
    level: u32,
    slice: u32,
    n: u32,
    r: *const Region,
    src: u64,
    row: usize,
    image: usize,
) {
    if n == 0 || unsafe { feo_m2_st_target(t) } == 0 {
        return;
    }
    let Some(info) = g_nvn_fmt_lut.get(unsafe { (*t).desc.format } as usize) else {
        return;
    };
    if info.bpb == 0 || info.bw == 0 || info.bh == 0 {
        return;
    }
    unsafe { feo_m2_st_hazard(t) }
    let r = unsafe { &*r };
    let bw = i32::from(info.bw);
    let bh = i32::from(info.bh);
    let mut g = Geometry::default();
    if r.x < 0
        || r.y < 0
        || r.x % bw != 0
        || r.y % bh != 0
        || unsafe { feo_gsb_geom(t, level, slice, n, r, &mut g) } != 0
        || ((r.w.wrapping_add(bw - 1) / bw) as u32).wrapping_mul(g.bpb) != g.xb1 - g.xb0
        || (r.h.wrapping_add(bh - 1) / bh) as u32 != g.rows
    {
        unsafe { feo_m2_st_missed(t, level, BAD_REGION.as_ptr()) }
        return;
    }
    let base = src.wrapping_sub(u64::from(g.xb0 & 15));
    unsafe {
        feo_m2_st_swizzle(
            Object::default(),
            feo_m2_st_pso(),
            t,
            &g,
            n,
            base,
            row,
            image,
            0,
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rt_mirror_add(
    t: Tex,
    mt: Object,
    level: usize,
    slice: usize,
    attachment: i32,
) {
    if !mt.present() || unsafe { feo_m2_st_target(t) } == 0 {
        return;
    }
    if unsafe { feo_m2_st_host(t, mt) } == 0 {
        unsafe {
            feo_m2_st_missed(
                t,
                level as u32,
                c"a render target that does not hold its bytes".as_ptr(),
            )
        }
        return;
    }
    let q = unsafe { &feo_m2_queue };
    let len = unsafe { *q.nactive } as usize;
    let serial = unsafe { (*t).serial };
    if unsafe { core::slice::from_raw_parts(q.active, len) }
        .iter()
        .any(|m| {
            m.texture.serial == serial && m.level as usize == level && m.slice as usize == slice
        })
    {
        return;
    }
    if len == 8 {
        unsafe { feo_m2_st_overflow() }
        return;
    }
    unsafe {
        q.active.add(len).write(Active {
            texture: *t,
            object: Object(objc_retain(mt.0)),
            level: level as u32,
            slice: slice as u32,
            count: 1,
            attachment,
        });
        *q.nactive += 1;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rt_mirror_layers(pd: Object) {
    let q = unsafe { &feo_m2_queue };
    let len = unsafe { *q.nactive } as usize;
    let layers = message!(pd.0,c"renderTargetArrayLength";usize) as u32;
    for i in 0..len {
        let record = unsafe { q.active.add(i) };
        let slot = pd.slot(unsafe { (*record).attachment } as usize);
        let tex = slot.texture();
        if tex.shadow() {
            continue;
        }
        unsafe {
            (*record).slice = slot.layer(tex) as u32;
            (*record).count = (*record).count.max(layers);
        }
    }
}

fn drain_batch(entries: &[Mirror], batch: &mut [Plan], pso: Object) {
    let need = batch[0].bytes;
    let buffer = if need == 0 {
        Object::default()
    } else {
        unsafe { feo_m2_st_buffer(need) }
    };
    if !buffer.present() {
        for plan in batch {
            let m = &entries[plan.index as usize];
            unsafe { feo_m2_st_missed(&m.texture, m.level, NO_BUFFER.as_ptr()) }
        }
        return;
    }
    let encoder = unsafe { feo_m2_st_blit() };
    for plan in batch.iter() {
        let m = &entries[plan.index as usize];
        plan.copy(encoder, m.object, m.level, m.slice, m.count);
    }
    let addr = message!(buffer.0,c"gpuAddress";u64);
    // Complete all blits before compute starts. Switching encoders inside
    // this loop would serialize one blit and one compute pass per texture.
    for plan in batch.iter_mut().filter(|p| p.shift != 0) {
        plan.ok = plan
            .convert(addr, entries[plan.index as usize].count)
            .into();
    }
    let mut compute = Object::default();
    for plan in batch.iter().filter(|p| p.ok != 0) {
        let m = &entries[plan.index as usize];
        compute = unsafe {
            feo_m2_st_swizzle(
                compute,
                pso,
                &m.texture,
                &plan.geometry,
                m.count,
                addr.wrapping_add(plan.offset as u64),
                plan.pitch,
                plan.image,
                1,
            )
        };
    }
}

// The two fixed-size buffers are bounded by the driver's 256 entries.
// Keep them in the slow function so an empty drain needs no large frame.
#[inline(never)]
unsafe fn drain(q: &Queue, n: usize) {
    let mut records = [const { MaybeUninit::<Mirror>::uninit() }; CAP];
    let mut plans = [const { MaybeUninit::<Plan>::uninit() }; CAP];
    let entries = unsafe {
        ptr::copy_nonoverlapping(q.entries, records.as_mut_ptr().cast::<Mirror>(), n);
        *q.count = 0;
        *q.low = u64::MAX;
        *q.high = 0;
        *q.flushing = 1;
        core::slice::from_raw_parts(records.as_ptr().cast::<Mirror>(), n)
    };
    let len = unsafe {
        feo_rtmd_plan(
            entries.as_ptr(),
            n as i32,
            plans.as_mut_ptr().cast(),
            plan_entry,
        )
    } as usize;
    if len != 0 {
        let plans =
            unsafe { core::slice::from_raw_parts_mut(plans.as_mut_ptr().cast::<Plan>(), len) };
        let pso = unsafe { feo_m2_st_pso() };
        let mut start = 0;
        while start < len {
            let end = plans[start].end as usize;
            drain_batch(entries, &mut plans[start..end], pso);
            start = end;
        }
    }
    for m in entries {
        unsafe { objc_release(m.object.0) }
    }
    unsafe {
        feo_m2_st_end_batch();
        *q.flushing = 0
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m2_st_drain() {
    let q = unsafe { &feo_m2_queue };
    if unsafe { *q.count == 0 || *q.flushing != 0 } {
        return;
    }
    unsafe { feo_m2_st_end_pass() }
    // Ending a pass can recursively flush the queue. Reload its count.
    let n = unsafe { *q.count } as usize;
    if n != 0 {
        unsafe { drain(q, n) }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rt_mirror_defer() {
    let q = unsafe { &feo_m2_queue };
    let n = unsafe { *q.nactive } as usize;
    unsafe { *q.nactive = 0 }
    let mut immediate = false;
    for i in 0..n {
        let m = unsafe { q.active.add(i).read() };
        let t = &m.texture;
        if t.memory.is_null()
            || t.layout.size == 0
            || (!t.pool.is_null() && unsafe { nvn_sparse_pool(t.pool) } != 0)
            || unsafe { feo_m2_st_command() } == 0
        {
            unsafe { feo_m2_st_hazard(t) }
            let held = Owned(m.object);
            unsafe { gsb_store(t, held.0, m.level, m.slice, m.count, ptr::null()) }
            immediate = true;
            continue;
        }
        let lo = t.memory as u64;
        let hi = lo.wrapping_add(t.layout.size);
        unsafe { feo_m2_st_note(t) }
        let mut item = Mirror {
            texture: *t,
            object: m.object,
            level: m.level,
            slice: m.slice,
            count: m.count,
            lo,
            hi,
        };
        let action = unsafe { feo_rtmd_merge(q.entries, q.count, &mut item, objc_release) };
        if action > 0 {
            unsafe { objc_release(m.object.0) };
            continue;
        }
        if action < 0 {
            unsafe { feo_m2_st_drain() }
        }
        unsafe {
            q.entries.add(*q.count as usize).write(item);
            *q.count += 1;
            *q.low = (*q.low).min(lo);
            *q.high = (*q.high).max(hi);
        }
    }
    if immediate {
        unsafe { feo_m2_st_end_copy() }
    }
}
