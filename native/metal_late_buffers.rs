// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Reflection plans for incremental Metal argument updates and NVN driver
//! constant tables. The encoder owns the shader and its per-plan caches.
//! Every borrowed binding array is immutable during a scan. The independent
//! plans can be invalidated separately, including when disabling a fast path.

use core::{ptr, slice};
use std::sync::OnceLock;

// nvn_refl.h. Unknown kinds must decline incremental patching.
const CBUF: u8 = 1;
const SAMP: u8 = 2;
const TEX: u8 = 3;
const IMG: u8 = 4;
const SBUFP: u8 = 6;
const SUPPORT: u8 = 7;
const C1: u8 = 8;
const DRV0: u8 = 9;
const DRV2: u8 = 10;
const SAMPT: u8 = 11;
const UBOP: u8 = 12;
const TEXU: u8 = 13;
const SAMPU: u8 = 14;
const SAMPI: u8 = 15;
const SBUFU: u8 = 16;
const GEOMETRY: u8 = 21;
const TEXP: u8 = 22;
const SAMPP: u8 = 23;
const TEXH: u8 = 24;
const SAMPH: u8 = 25;
const BORDER: u8 = 26;
const PUSH: u8 = 27;
const GMEM: u8 = 28;
const GMEML: u8 = 29;
const IMGU: u8 = 30;
const TBUFU: u8 = 31;
const CBSIZE: u8 = 32;
const SBUFQ: u8 = 33;
const TBIAS: u8 = 34;
const SBLEN: u8 = 35;
const RT_SCENE: u8 = 36;
const RT_PARAMETERS: u8 = 37;
const RT_BANK3: u8 = 41;
const RT_VFT: u8 = 42;
const IMGP: u8 = 43;
const TEXQUERY: u8 = 44;
const IMGQ: u8 = 45;
const AS: u8 = 46;
const TEXMETA: u8 = 47;
const NONE: u8 = u8::MAX;

#[repr(C)]
struct Binding {
    kind: u8,
    write: u8,
    texture_type: u8,
    pixel_format: u8,
    reg: u16,
    aid: u16,
    offset: u16,
    count: u16,
    sampler_offset: u16,
    sampler_reg: u8,
    fetch_1d: u8,
    atomic: u8,
    fixed_words: u16,
    border: u8,
    raw_id: u8,
    bias_index: u16,
    length_index: u8,
    image_read: u8,
    paired_texture: u8,
}

#[repr(C)]
struct Buffer {
    stage: i32,
    slot: i32,
    addr: u64,
    size: u64,
}

const _: () = {
    assert!(size_of::<Binding>() == 28);
    assert!(core::mem::offset_of!(Binding, fixed_words) == 18);
    assert!(core::mem::offset_of!(Binding, length_index) == 24);
    assert!(size_of::<Buffer>() == 24);
};

// nvn_refl_from_json caps nb at 255. An empty shader can have a null b.
unsafe fn bindings<'a>(b: *const Binding, count: i32) -> &'a [Binding] {
    if count <= 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(b, count as usize) }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_buffer_fixes(
    b: *const Binding,
    count: i32,
    regs: &mut [u8; 16],
    short: &mut [u32; 16],
    needs: &mut [u32; 16],
) -> u8 {
    let mut n = 0;
    // Every nonzero uniform binding is rounded up to at least 256 bytes.
    for b in unsafe { bindings(b, count) } {
        if b.kind == CBUF && b.fixed_words > 64 && b.reg < 16 {
            let need = u32::from(b.fixed_words) * 4;
            regs[n] = b.reg as u8;
            short[n] = (need - 1) & !255;
            needs[n] = need;
            n += 1;
            if n == regs.len() {
                break;
            }
        }
    }
    n as u8
}

// The dirty UBO mask must cover both words of a split handle. A sampler
// taken from the driver (C2) may still read a texture from the first word.
fn uniform_mask(bindings: &[Binding]) -> Option<u16> {
    let mut mask = 0u16;
    let mut global = false;
    let mut writers = 0;
    for b in bindings {
        match b.kind {
            GMEM if !global && b.aid < 255 => global = true,
            SAMPU if b.sampler_offset != 0 && b.sampler_reg == NONE => {
                if b.raw_id == 0 && b.reg < 16 {
                    mask |= 1 << b.reg;
                }
            }
            TEXU | SAMPU | TBUFU => {
                mask |= 1u16.checked_shl(b.reg.into())?;
                if b.sampler_offset != 0 {
                    mask |= 1u16.checked_shl(b.sampler_reg.into())?;
                }
            }
            SBUFU | SBUFQ => {
                if b.kind == SBUFU {
                    mask |= 1u16.checked_shl(b.reg.into())?;
                }
                if b.write != 0 {
                    writers += 1;
                    if writers > 8 {
                        return None;
                    }
                }
            }
            IMGU if b.write == 0 && b.atomic == 0 => mask |= 1u16.checked_shl(b.reg.into())?,
            CBUF | SAMP | SAMPT | SAMPI | TEX | IMG | SBUFP | TEXP | SAMPP | IMGP | TEXQUERY
            | TEXMETA | SUPPORT | C1 | DRV0 | DRV2 | PUSH | BORDER | GEOMETRY | CBSIZE | TBIAS
            | SBLEN => {}
            _ => return None,
        }
    }
    Some(mask)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_buffer_uniforms(b: *const Binding, count: i32, mask: &mut u16) -> u8 {
    let plan = uniform_mask(unsafe { bindings(b, count) });
    *mask = plan.unwrap_or_default();
    if plan.is_some() { 1 } else { 2 }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_buffer_pool(b: *const Binding, count: i32, ix: &mut [u8; 8]) -> u8 {
    let mut n = 0;
    for (i, b) in unsafe { bindings(b, count) }.iter().enumerate() {
        match b.kind {
            TEXP | SAMPP => {
                if b.fetch_1d != 0 || n == ix.len() {
                    return NONE;
                }
                ix[n] = i as u8;
                n += 1;
            }
            IMGP | TEXQUERY | TEXH | SAMPH => return NONE,
            _ => {}
        }
    }
    n as u8
}

#[repr(C)]
struct Indices {
    mask: u16,
    size_table: u8,
    other: u8,
    direct: u8,
    size_slot: u8,
    global_slot: u8,
    driver_slot: u8,
    count: u8,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_buffer_indices(
    b: *const Binding,
    count: i32,
    mesh: i32,
    ix: &mut [u8; 23],
    by_reg: &mut [u8; 16],
) -> Indices {
    by_reg.fill(NONE);
    let mut out = Indices {
        mask: 0,
        size_table: 0,
        other: 0,
        direct: 1,
        size_slot: NONE,
        global_slot: NONE,
        driver_slot: NONE,
        count: 1,
    };
    let mut driver_seen = false;
    for (i, b) in unsafe { bindings(b, count) }.iter().enumerate() {
        match b.kind {
            GMEM if b.aid < 255 => out.global_slot = b.aid as u8,
            DRV0 => {
                out.driver_slot = if !driver_seen && mesh == 0 && b.aid < 255 {
                    b.aid as u8
                } else {
                    NONE
                };
                driver_seen = true;
            }
            CBUF | CBSIZE if out.count != NONE => {
                // Counts are one-based. Retain the mask through the first
                // excess entry, then fall back to a full scan for patching.
                if let Some(slot) = ix.get_mut(usize::from(out.count - 1)) {
                    *slot = i as u8;
                    out.count += 1;
                } else {
                    out.count = NONE;
                    out.direct = 0;
                }
                if b.kind == CBSIZE {
                    if out.size_table == 0 && b.aid < 255 {
                        out.size_slot = b.aid as u8;
                    } else {
                        out.direct = 0;
                    }
                    out.size_table = 1;
                } else if let Some(slot) = by_reg.get_mut(usize::from(b.reg)) {
                    out.mask |= 1 << b.reg;
                    if *slot == NONE {
                        *slot = i as u8;
                    } else {
                        out.direct = 0;
                    }
                } else {
                    out.other = 1;
                    out.direct = 0;
                }
            }
            _ => {}
        }
    }
    out
}

#[repr(C)]
struct Geometry {
    count: u8,
    length_slot: u8,
    lengths_ok: u8,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_buffer_geometry(
    b: *const Binding,
    count: i32,
    lengths: i32,
    ix: &mut [u8; 23],
) -> Geometry {
    let mut valid = lengths != 0;
    let mut slot = NONE;
    let mut n = 0;
    for (i, b) in unsafe { bindings(b, count) }.iter().enumerate() {
        if b.kind == SBLEN {
            if b.aid < 255 {
                slot = b.aid as u8;
            } else {
                valid = false;
            }
        }
        if b.length_index != 0 && b.kind != SBUFP {
            valid = false;
        }
        if matches!(b.kind, CBUF | CBSIZE | GEOMETRY | SBUFP | UBOP) {
            if let Some(pos) = ix.get_mut(n) {
                *pos = i as u8;
            }
            n += 1;
        }
    }
    Geometry {
        count: if n > ix.len() { NONE } else { n as u8 + 1 },
        length_slot: slot,
        lengths_ok: u8::from(valid && slot != NONE),
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_buffer_needs_lock(b: *const Binding, count: i32) -> i32 {
    unsafe { bindings(b, count) }.iter().any(|b| {
        !matches!(
            b.kind,
            CBUF | SBUFP
                | UBOP
                | SBUFU
                | SBUFQ
                | C1
                | GMEM
                | GMEML
                | SUPPORT
                | CBSIZE
                | TBIAS
                | SBLEN
                | PUSH
                | DRV0
                | DRV2
                | BORDER
                | GEOMETRY
                | AS
                | RT_SCENE..=RT_VFT
        )
    }) as i32
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_buffer_uses_push(b: *const Binding, count: i32) -> i32 {
    unsafe { bindings(b, count) }
        .iter()
        .any(|b| matches!(b.kind, PUSH | SBUFQ | IMGQ)) as i32
}

#[repr(C)]
#[derive(Default)]
struct Slots {
    ok: u8,
    texture: u8,
    combined: u8,
    sampler: u8,
    storage: u8,
}

fn append(dst: &mut [u8], n: &mut u8, index: usize) -> bool {
    if let Some(slot) = dst.get_mut(usize::from(*n)) {
        *slot = index as u8;
        *n += 1;
        true
    } else {
        false
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_buffer_slots(
    b: *const Binding,
    count: i32,
    texture: &mut [u8; 24],
    combined: &mut [u8; 24],
    sampler: &mut [u8; 16],
    storage: &mut [u8; 16],
) -> Slots {
    let mut n = Slots::default();
    for (i, b) in unsafe { bindings(b, count) }.iter().enumerate() {
        let ok = match b.kind {
            TEX => b.reg < 256 && append(texture, &mut n.texture, i),
            SAMPT | SAMP | SAMPI if b.border != 0 => true,
            SAMPT => b.reg < 256 && append(combined, &mut n.combined, i),
            SAMP | SAMPI => (b.kind == SAMPI || b.reg < 128) && append(sampler, &mut n.sampler, i),
            SBUFP => b.reg < 16 && append(storage, &mut n.storage, i),
            CBUF | CBSIZE | C1 | SUPPORT | DRV0 | DRV2 | PUSH | BORDER | GEOMETRY | SBLEN
            | GMEM | TEXP | SAMPP | TEXQUERY | IMG | TEXU | SAMPU | TBUFU | SBUFU | IMGU => true,
            IMGP => b.write == 0 && b.atomic == 0,
            _ => false,
        };
        if !ok {
            return Slots::default();
        }
    }
    n.ok = 1;
    n
}

#[repr(C)]
#[derive(Default)]
struct Push {
    ok: u8,
    count: u8,
    storage: u8,
    length_slot: u8,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_buffer_push(
    b: *const Binding,
    count: i32,
    lengths: i32,
    ids: &mut [u8; 4],
    storage: &mut [u8; 24],
) -> Push {
    let mut n = Push {
        length_slot: NONE,
        ..Push::default()
    };
    let mut writers = 0;
    for (i, b) in unsafe { bindings(b, count) }.iter().enumerate() {
        let ok = match b.kind {
            PUSH => b.aid < 255 && append(ids, &mut n.count, usize::from(b.aid)),
            SBUFQ => {
                writers += u8::from(b.write != 0);
                writers <= 8 && append(storage, &mut n.storage, i)
            }
            SBLEN if b.aid < 255 && n.length_slot == NONE => {
                n.length_slot = b.aid as u8;
                true
            }
            SBLEN | IMGQ => false,
            SBUFU => b.write == 0,
            IMG | IMGU => b.write == 0 && b.atomic == 0,
            _ => true,
        };
        if !ok {
            return Push::default();
        }
    }
    n.ok = u8::from(
        (n.count != 0 || n.storage != 0)
            && (lengths == 0 || n.storage == 0 || n.length_slot != NONE),
    );
    n
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_buffer_addresses(
    b: *const Binding,
    count: i32,
    slots: *const u64,
    bytes: usize,
    stage: i32,
    mesh: i32,
    report: extern "C" fn(i32, i32, i32, u64),
) {
    for b in unsafe { bindings(b, count) } {
        // Mesh composition keeps only the geometry layout's vb_info row.
        if mesh != 0 && stage == 2 && b.kind == GEOMETRY && matches!(b.reg, 0..=2 | 4) {
            continue;
        }
        let slot = usize::from(b.aid);
        if slot * 8 >= bytes
            || !matches!(
                b.kind,
                CBUF | SBUFP
                    | SUPPORT
                    | C1
                    | DRV0
                    | DRV2
                    | UBOP
                    | SBUFU
                    | GEOMETRY
                    | TEXP
                    | SAMPP
                    | IMGP
                    | TEXH
                    | SAMPH
                    | BORDER
                    | PUSH
                    | GMEM
                    | GMEML
                    | CBSIZE
                    | SBUFQ
                    | TBIAS
                    | SBLEN
                    | RT_PARAMETERS..=RT_BANK3 | TEXQUERY | TEXMETA
            )
        {
            continue;
        }
        // Argument blocks are allocated in complete, aligned u64 slots.
        let address = unsafe { *slots.add(slot) };
        if address < 0x100000 {
            report(stage, b.kind.into(), b.aid.into(), address);
        }
    }
}

// A changed generation does not imply changed rounded sizes. Reuse the
// arena allocation if the bytes still match and the arena remains live.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_buffer_sizes(
    slots: Option<&[Buffer; 16]>,
    cached: Option<&[u32; 16]>,
    out: *mut [u32; 16],
) -> i32 {
    let mut sizes = [0; 16];
    if let Some(slots) = slots {
        for (word, slot) in sizes[..14].iter_mut().zip(slots) {
            if slot.addr != 0 {
                *word = (slot.size.min(65536) as u32).next_multiple_of(256);
            }
        }
    }
    if cached == Some(&sizes) {
        return 1;
    }
    unsafe { out.write(sizes) };
    0
}

const SEGMENT_BYTES: usize = 0xa00;
const MESH_DIM: usize = 0x8e0;
type SampleQuery = extern "C" fn(*mut [f32; 2], u32);

fn sample_rows(samples: u32, ounce: bool, query: SampleQuery) -> &'static [u8; 32] {
    static CACHE: [[OnceLock<[u8; 32]>; 17]; 2] = [const { [const { OnceLock::new() }; 17] }; 2];
    let n = if (1..=16).contains(&samples) {
        samples
    } else {
        1
    };
    CACHE[usize::from(ounce)][n as usize].get_or_init(|| {
        let mut positions = [[0.5f32; 2]; 16];
        if n != 1 {
            query(positions.as_mut_ptr(), n);
        }
        let mut rows = [0; 32];
        // NVN2 stores each coordinate as a signed offset from the pixel
        // center. NVN1 uses unsigned sixteenths from the pixel corner.
        for (byte, [x, y]) in rows[..n as usize].iter_mut().zip(positions) {
            let nibble = |v: f32| (v * 16.0) as i32 as u8 & 15;
            *byte = (nibble(x) | nibble(y) << 4) ^ if ounce { 0x88 } else { 0 };
        }
        rows[16..20].copy_from_slice(&(n - 1).to_le_bytes());
        rows[20..24].copy_from_slice(&n.trailing_zeros().to_le_bytes());
        rows
    })
}

#[repr(C)]
struct Driver<'a> {
    storage: &'a [Buffer; 16],
    uniforms: Option<&'a [Buffer; 16]>,
    acceleration: Option<&'a [u64; 32]>,
    dispatch: Option<&'a [u32; 3]>,
    mesh: Option<&'a [u32; 3]>,
    storage_base: i32,
    instance: u32,
    samples: u32,
    pixel: i32,
    indirect: i32,
}

// For an indirect mesh dispatch, GPU-produced dimensions can reside in
// the middle of this allocation. Never read or clear those twelve bytes.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_buffer_driver(dst: *mut u8, params: &Driver<'_>, query: SampleQuery) {
    let ounce = params.acceleration.is_some();
    if params.indirect != 0 {
        unsafe {
            dst.write_bytes(0, MESH_DIM);
            dst.add(MESH_DIM + 12)
                .write_bytes(0, SEGMENT_BYTES - MESH_DIM - 12);
        }
    } else {
        unsafe { dst.write_bytes(0, SEGMENT_BYTES) };
    }
    // The renderer supplies storage_base from c0_ssbo_base or -1.
    let rows = |base: usize, slots: &[Buffer; 16], handles: bool| {
        for (i, slot) in slots.iter().enumerate() {
            let size = slot.size as u32;
            let address = if handles {
                let units = u64::from(size).div_ceil(16).min((1 << 19) - 1);
                (slot.addr >> 4 & ((1 << 45) - 1)) | units << 45
            } else {
                slot.addr
            };
            unsafe {
                let row = dst.add(base + i * 16);
                row.cast::<u64>().write_unaligned(address);
                row.add(8).cast::<u32>().write_unaligned(size);
            }
        }
    };
    if (0..=0x770).contains(&params.storage_base) {
        rows(params.storage_base as usize, params.storage, false);
    }
    if let Some(dispatch) = params.dispatch {
        unsafe {
            dst.add(0x200).cast::<[u32; 3]>().write_unaligned(*dispatch);
            if ounce {
                dst.add(4).cast::<[u32; 3]>().write_unaligned(*dispatch);
            }
        }
    } else {
        unsafe {
            dst.add(0x610).cast::<f32>().write_unaligned(2047.0);
            dst.add(0x644)
                .cast::<u32>()
                .write_unaligned(params.instance);
        }
        if params.pixel != 0 {
            let sample = sample_rows(params.samples, ounce, query);
            unsafe { dst.add(0x620).copy_from_nonoverlapping(sample.as_ptr(), 32) };
        }
    }
    if let Some(grid) = params.mesh {
        unsafe { dst.add(MESH_DIM).cast::<[u32; 3]>().write_unaligned(*grid) };
    }
    if let Some(ubo) = params.uniforms {
        rows(0x210, ubo, ounce);
    }
    if let Some(addresses) = params.acceleration {
        unsafe {
            dst.add(0x900)
                .cast::<[u64; 32]>()
                .write_unaligned(*addresses)
        };
    }
}

// C2 is a row of 32-bit handles at eight-byte intervals. Write each
// complete row exactly once, so the large middle range needs no memset.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_buffer_handles(
    dst: *mut u8,
    textures: &[u64; 256],
    images: &[u64; 8],
    samplers: &[u64; 128],
    tex_base: i32,
    samp_base: i32,
    dynamic: i32,
    pool: i32,
) {
    let dst = dst.cast::<u64>();
    let handle = |h: u64| {
        let word = h as u32;
        if pool != 0 {
            return word;
        }
        let tex = word & 0xfffff;
        let samp = word >> 20;
        let tex = if tex == 0 {
            0
        } else {
            tex.wrapping_add_signed(tex_base).min(0xfffff)
        };
        let samp = if samp == 0 {
            0
        } else {
            samp.wrapping_add_signed(samp_base)
        };
        tex | samp << 20
    };
    // The arena allocates complete, 256-byte-aligned driver segments.
    unsafe { dst.write_bytes(0, 4) };
    for (i, &texture) in textures[..41].iter().enumerate() {
        // Images have priority over combined handles on shared rows.
        let image = if (32..40).contains(&i) {
            images[i - 32]
        } else {
            0
        };
        let value = if image != 0 {
            handle(image)
        } else if dynamic == 0 {
            handle(texture)
        } else if texture as u32 != 0 {
            i as u32 * 0x100001
        } else {
            0
        };
        unsafe { dst.add(4 + i).write(value.into()) };
    }
    for i in 0..128 {
        let t = textures[128 + i];
        let s = samplers[i];
        let (texture, sampler) = if dynamic != 0 {
            (
                if t != 0 { i as u32 } else { 0 },
                if s != 0 { (i as u32) << 20 } else { 0 },
            )
        } else {
            (handle(t), handle(s))
        };
        unsafe {
            dst.add(45 + i).write(texture.into());
            dst.add(173 + i).write(sampler.into());
        }
    }
    unsafe { dst.add(301).write_bytes(0, SEGMENT_BYTES / 8 - 301) };
}

// The replay-visible slots from metal_pack. Probe only initialized
// generation tags until finding a slot belonging to this submission.
#[repr(C)]
struct Snapshot {
    addr: u64,
    length: u32,
    generation: u32,
    gpu: u64,
    cpu: *mut u8,
    buffer: *mut core::ffi::c_void,
    copied: u32,
    state: u8,
}

const _: () = assert!(size_of::<Snapshot>() == 48);

unsafe fn lookup(
    slots: *mut Snapshot,
    capacity: u32,
    generation: u32,
    addr: u64,
    length: u64,
) -> *mut Snapshot {
    let mask = capacity.wrapping_sub(1);
    let hash = ((addr >> 4).wrapping_mul(0x9e3779b97f4a7c15) >> 32) as u32;
    let mut at = hash & mask;
    for _ in 0..capacity {
        let slot = unsafe { slots.add(at as usize) };
        if unsafe { (*slot).generation } != generation {
            break;
        }
        if unsafe { (*slot).addr } == addr {
            if length <= u64::from(unsafe { (*slot).length }) {
                return slot;
            }
            break;
        }
        at = (at + 1) & mask;
    }
    ptr::null_mut()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_buffer_snapshot(
    slots: *mut Snapshot,
    capacity: u32,
    generation: u32,
    addr: u64,
    length: u64,
) -> *mut Snapshot {
    let slot = unsafe { lookup(slots, capacity, generation, addr, length) };
    if !slot.is_null() && unsafe { (*slot).state } > 1 {
        return ptr::null_mut();
    }
    slot
}

type PoolSpan = extern "C" fn(u64, *mut u64, *mut u64) -> i32;

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_buffer_storage(
    slots: *mut Snapshot,
    capacity: u32,
    generation: u32,
    addr: u64,
    length: u64,
    b: *const Binding,
    count: i32,
    read_only: u32,
    bound: &[Buffer; 16],
    span: PoolSpan,
) -> *mut Snapshot {
    if !(1..=128 << 10).contains(&length) || addr.checked_add(length).is_none() {
        return ptr::null_mut();
    }
    // First reject cache misses without walking every writable binding.
    // Even a hit cannot be used across a possible write by this dispatch.
    let slot = unsafe { lookup(slots, capacity, generation, addr, length) };
    if slot.is_null() || length > u64::from(unsafe { (*slot).copied }) {
        return ptr::null_mut();
    }
    for b in unsafe { bindings(b, count) } {
        if b.write == 0 {
            continue;
        }
        if matches!(b.kind, GMEM | SBUFU | SBUFQ) {
            return ptr::null_mut();
        }
        if b.kind != SBUFP || b.reg >= 16 || (read_only >> b.reg) & 1 != 0 {
            continue;
        }
        let buf = &bound[usize::from(b.reg)];
        if buf.addr == 0 {
            continue;
        }
        let end = if buf.size != 0 {
            buf.addr.saturating_add(buf.size)
        } else {
            let (mut lo, mut hi) = (0, 0);
            if span(buf.addr, &mut lo, &mut hi) == 0 || hi <= buf.addr {
                return ptr::null_mut();
            }
            hi
        };
        if buf.addr < addr + length && addr < end {
            return ptr::null_mut();
        }
    }
    slot
}

type GpuAddress = extern "C" fn(u64, u64, *mut *mut core::ffi::c_void, *mut u64, *mut u64) -> i32;

// The page array returned by nvn_sparse_buffer_pages and the new Metal
// table each have count entries. A contiguous host run can straddle two
// Metal buffers, in which case retry just its first page and probe again.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_buffer_pages(
    pages: *const *const u8,
    count: usize,
    table: *mut u64,
    resolve: GpuAddress,
) {
    let source = unsafe { slice::from_raw_parts(pages, count) };
    let mut i = 0;
    while i < count {
        if source[i].is_null() {
            unsafe { table.add(i).write(0) };
            i += 1;
            continue;
        }
        let mut end = i + 1;
        while end < count && source[end] == source[end - 1].wrapping_add(4096) {
            end += 1;
        }
        let (mut buffer, mut off, mut gpu) = (ptr::null_mut(), 0, 0);
        let addr = source[i].addr() as u64;
        if resolve(
            addr,
            ((end - i) << 12) as u64,
            &mut buffer,
            &mut off,
            &mut gpu,
        ) != 0
        {
            for j in i..end {
                unsafe { table.add(j).write(gpu.wrapping_add(((j - i) << 12) as u64)) };
            }
            i = end;
        } else {
            if resolve(addr, 4096, &mut buffer, &mut off, &mut gpu) == 0 {
                gpu = 0;
            }
            unsafe { table.add(i).write(gpu) };
            i += 1;
        }
    }
}

// The common per-element UBO hit is inlined by the renderer. On a miss,
// this cache may promote a complete buffer, or remember that individual
// words must be resolved until a generation changes or the queue shrinks.
#[repr(C)]
struct ReadCache {
    addr: u64,
    size: u64,
    dirty: u64,
    pool: u64,
    sparse: u64,
    pending: i32,
    state: u8,
    base: *const u8,
}
const _: () = assert!(size_of::<ReadCache>() == 56);

type RangeQuery = extern "C" fn(u64, u64) -> i32;

#[repr(C)]
struct Access {
    deferred: RangeQuery,
    covers: RangeQuery,
    overlay: extern "C" fn(u64, usize, *mut u8),
    last: RangeQuery,
    pending: extern "C" fn(i32, u64, u64, *mut u8, *mut i32) -> i32,
    storage: RangeQuery,
    hardware: RangeQuery,
    live: RangeQuery,
    alias: RangeQuery,
    readable: RangeQuery,
    shadow: extern "C" fn(u64, u64, *mut u8, i32) -> i32,
    snapshot: extern "C" fn(u64, u64) -> *mut Snapshot,
    mapped: extern "C" fn(u64, u64) -> *const u8,
    report: extern "C" fn(i32, i32, i32, i32),
}

#[repr(C)]
struct Read<'a> {
    cache: Option<&'a mut ReadCache>,
    dirty: u64,
    pool: u64,
    sparse: u64,
    pending: i32,
    stage: i32,
    reg: i32,
    offset: i32,
    deferred: i32,
    snapshot: i32,
    storage_overflow: i32,
    pending_overflow: i32,
}

impl Read<'_> {
    fn whole(&mut self, u: &Buffer, access: &Access) -> *const u8 {
        let Some(c) = &mut self.cache else {
            return ptr::null();
        };
        if self.pending_overflow != 0 {
            c.base = ptr::null();
            c.state = 0;
            return ptr::null();
        }
        if c.state != 0
            && c.addr == u.addr
            && c.size == u.size
            && c.dirty == self.dirty
            && c.pool == self.pool
            && c.sparse == self.sparse
        {
            if c.state == 1 {
                if c.pending != self.pending {
                    c.pending = self.pending;
                    if (access.last)(u.addr, u.size) != -1 {
                        c.state = 2;
                        c.base = ptr::null();
                    }
                }
                return c.base;
            }
            if self.pending >= c.pending {
                return ptr::null();
            }
        }
        let end = u.addr + u.size;
        let mut base = ptr::null();
        if (self.deferred == 0 || (access.deferred)(u.addr, end) == 0)
            && (access.last)(u.addr, u.size) == -1
        {
            if self.snapshot == 0 {
                base = (access.mapped)(u.addr, u.size);
            } else if (access.storage)(u.addr, end) == 0 {
                let snap = (access.snapshot)(u.addr, u.size);
                if !snap.is_null() {
                    base = unsafe { (*snap).cpu };
                } else if (access.snapshot)(u.addr, 1).is_null() {
                    // A partial snapshot forbids caching the original base.
                    base = (access.mapped)(u.addr, u.size);
                }
            }
        }
        **c = ReadCache {
            addr: u.addr,
            size: u.size,
            dirty: self.dirty,
            pool: self.pool,
            sparse: self.sparse,
            pending: self.pending,
            state: if base.is_null() { 2 } else { 1 },
            base,
        };
        base
    }
}

// ubo_read validates the subrange before calling the slow path. The
// replay table and all resolved source ranges remain alive for this read.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_buffer_read(
    access: &Access,
    read: &mut Read<'_>,
    u: &Buffer,
    len: usize,
    out: *mut u8,
) -> i32 {
    let off = read.offset as usize;
    let base = read.whole(u, access);
    if !base.is_null() {
        unsafe { out.copy_from_nonoverlapping(base.add(off), len) };
        return 1;
    }
    let addr = u.addr.wrapping_add(off as u64);
    let end = addr.wrapping_add(len as u64);
    if read.deferred != 0 && (access.deferred)(addr, end) != 0 && (access.covers)(addr, end) != 0 {
        (access.overlay)(addr, len, out);
        return 1;
    }
    let pending = (access.last)(addr, len as u64);
    if pending != -1 {
        let mut kind = 0;
        if (access.shadow)(addr, end, out, 0) != 0
            || (access.pending)(pending, addr, len as u64, out, &mut kind) != 0
        {
            return 1;
        }
        (access.report)(read.stage, read.reg, read.offset, kind);
    } else if read.snapshot != 0 && read.storage_overflow == 0 && (access.storage)(addr, end) == 0 {
        let snap = (access.snapshot)(u.addr, (off + len) as u64);
        if !snap.is_null() {
            unsafe { out.copy_from_nonoverlapping((*snap).cpu.add(off), len) };
            return 1;
        }
    }
    let base = (access.mapped)(addr, len as u64);
    if base.is_null() {
        unsafe { out.write_bytes(0, len) };
        return 0;
    }
    unsafe { out.copy_from_nonoverlapping(base, len) };
    1
}

// A null destination probes eligibility. A queued partial update can
// still warm its shadow, but never wait or copy while probing.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_buffer_pad(
    access: &Access,
    lo: u64,
    len: u64,
    mem: *const u8,
    dst: *mut u8,
    deferred: i32,
    overflow: i32,
    snapshot: i32,
) -> i32 {
    if len == 0 {
        return 1;
    }
    let Some(end) = lo.checked_add(len) else {
        return 0;
    };
    if (access.alias)(lo, end) != 0
        || overflow != 0
        || (access.storage)(lo, end) != 0
        || (access.hardware)(lo, end) != 0
    {
        return 0;
    }
    let hit = deferred != 0 && (access.deferred)(lo, end) != 0;
    if hit && (access.covers)(lo, end) != 0 {
        if !dst.is_null() {
            (access.overlay)(lo, len as usize, dst);
        }
        return 1;
    }
    if (access.last)(lo, len) != -1 || hit || (access.live)(lo, end) != 0 {
        return (access.shadow)(lo, end, dst, 1);
    }
    if mem.is_null() || (access.readable)(lo, len) == 0 {
        return 0;
    }
    if !dst.is_null() {
        let mut src = mem;
        if snapshot != 0 {
            let slot = (access.snapshot)(lo, len);
            if !slot.is_null() {
                src = unsafe { (*slot).cpu };
            }
        }
        unsafe { dst.copy_from_nonoverlapping(src, len as usize) };
    }
    1
}
