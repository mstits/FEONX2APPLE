// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Render area, depth preattachment and load-action lookahead. Replay
//! owns the command lists and resource objects until each scan returns.
//! Only resource-dependent decisions cross back into the renderer.

use super::{
    AS_BUILD, AS_COPY, BARRIER, BIND_IMG, BIND_PROGRAM, BLEND_COLOR, CALL, CLEAR_BUF, COPY_B2B,
    COPY_STRIDE, Command, Cursor, DEPTH_BOUNDS, DEPTH_CLAMP, DISPATCH, DRAW, DRAW_IDX, Header,
    JUMP, MULTI_DRAW, RAST_DISCARD, REPORT_COUNTER, RESET_COUNTER, RT_DISPATCH, Remaining,
    SET_SAMP_POOL, SET_TEX_POOL, TF_BIND, UPDATE_UB, VIEWPORTS,
};
use core::{ffi::c_void, ptr};

const BEGIN: u32 = 2;
const SIGNAL: u32 = 4;
const SET_RT: u32 = 8;
const CLEAR_COLOR: u32 = 9;
const CLEAR_DS: u32 = 10;
const SCISSOR: u32 = 12;
const DEPTH_RANGE: u32 = 13;
const BIND_STATE: u32 = 15;
const POLY_OFFSET: u32 = 24;
const COPY_B2T: u32 = 31;
const COPY_T2T: u32 = 36;
const RENDER_COND: u32 = 41;
const FENCE_SYNC: u32 = 42;
const TF_STATE: u32 = 44;
const DRAW_TEX: u32 = 51;
const BIND_AS: u32 = 62;
const REPORT_VALUE: u32 = 65;
const ALL_TARGETS: u32 = 0x3ff;
const TRIANGLES: i32 = 4;
const STRIP: i32 = 5;

fn binding(op: u32) -> bool {
    matches!(op, VIEWPORTS..=POLY_OFFSET | BLEND_COLOR | BIND_IMG | DEPTH_CLAMP
        | RAST_DISCARD..=50 | 52 | 53 | 58 | 59 | DEPTH_BOUNDS)
}

fn passive(op: u32) -> bool {
    matches!(
        op,
        BEGIN
            | SIGNAL
            | REPORT_COUNTER
            | RESET_COUNTER
            | REPORT_VALUE
            | BARRIER
            | RENDER_COND
            | FENCE_SYNC
            | SET_TEX_POOL
            | SET_SAMP_POOL
            | COPY_STRIDE
            | TF_BIND
            | BIND_AS
    ) || binding(op)
}

// The original cursor walks nested CALLs, JUMPs and additional handles.
// A temporary unbind can cross state changes but cannot span handles.
#[repr(C)]
struct Stream<'a> {
    cursor: &'a mut Cursor,
    rest: *const u64,
    count: i32,
    unbind: i32,
    defer: i32,
    cont: i32,
    subset: i32,
}

impl Stream<'_> {
    // Scan while targets are bound. Each scan supplies the state changes
    // it can ignore and observes every scissor and draw that matters to it.
    // Leave the cursor on the first unhandled record for the general scan.
    #[inline(always)]
    fn direct<S>(
        &mut self,
        remaining: &mut usize,
        state: &mut S,
        mut ignore: impl FnMut(&mut S, &Record) -> bool,
        scissor: impl Fn(&mut S, &Record),
        mut draw: impl FnMut(&S, &Record) -> bool,
    ) -> bool {
        // Sizes include the header. Compact draws omit the indirect tail.
        const TEXTURES: u64 = tag(SET_TEX_POOL, 16);
        const SAMPLERS: u64 = tag(SET_SAMP_POOL, 16);
        const DEPTH: u64 = tag(DEPTH_RANGE, 16);
        const CLIP: u64 = tag(SCISSOR, 24);
        const ARRAYS: u64 = tag(DRAW, 32);
        const ELEMENTS: u64 = tag(DRAW_IDX, 40);
        const FULL_ARRAYS: u64 = tag(DRAW, 56);
        const FULL_ELEMENTS: u64 = tag(DRAW_IDX, 64);

        let mut last_draw = ARRAYS;
        let mut position = self.cursor.next;
        'records: while *remaining != 0 {
            // Replay keeps headers readable through the end record. Charge
            // each record separately, even if the budget ends on a scissor.
            let Some(mut cmd) = (unsafe { Record::at(position) }) else {
                break;
            };
            if cmd.op() <= CALL {
                // Resolve links through the shared cursor. Its hop and
                // return-stack limits are independent of the scan budget.
                self.cursor.next = position;
                let Some(next) = self.follow() else {
                    // Do not retry a failed link. The load scan checks
                    // cursor.bad to distinguish failure from exhaustion.
                    self.cursor.next = ptr::null();
                    return true;
                };
                position = next.address;
                cmd = next;
            }
            if cmd.tag == CLIP {
                scissor(state, &cmd);
                position = position.wrapping_add(24);
                *remaining -= 1;
                if *remaining == 0 {
                    break;
                }
                let Some(next) = (unsafe { Record::at(position) }) else {
                    break;
                };
                cmd = next;
            }
            // Reuse a known stride only when the entire header matches.
            // A pool or depth-range change can also follow a scissor.
            if cmd.tag != last_draw {
                if matches!(cmd.tag, TEXTURES | SAMPLERS | DEPTH) {
                    // Stream runs of identical state records and reuse the
                    // following header if it is the expected draw. Stop at
                    // any other tag so links follow the normal cursor path.
                    loop {
                        position = position.wrapping_add(16);
                        *remaining -= 1;
                        if *remaining == 0 {
                            break 'records;
                        }
                        let Some(next) = (unsafe { Record::at(position) }) else {
                            break 'records;
                        };
                        if next.tag == last_draw {
                            cmd = next;
                            break;
                        }
                        if next.tag != cmd.tag {
                            continue 'records;
                        }
                    }
                } else if ignore(state, &cmd) {
                    position = cmd.following();
                    *remaining -= 1;
                    continue;
                } else if !matches!(cmd.tag, ARRAYS | ELEMENTS | FULL_ARRAYS | FULL_ELEMENTS) {
                    break;
                }
                last_draw = cmd.tag;
            }
            position = position.wrapping_add((last_draw >> 32) as usize);
            *remaining -= 1;
            if !draw(state, &cmd) {
                self.cursor.next = position;
                return false;
            }
        }
        self.cursor.next = position;
        true
    }

    fn follow(&mut self) -> Option<Record> {
        let rest = Remaining {
            handles: self.rest,
            count: self.count,
        };
        let Command { address, header } = unsafe { self.cursor.advance(rest) }?;
        Some(Record {
            address,
            tag: tag(header.op, header.size),
        })
    }

    #[inline(always)]
    fn next(&mut self, unbound: bool) -> Option<Record> {
        let previous = self.cursor.handle;
        // Keep the common sequential path independent of the hop budget.
        // Control transfers and indirect draws use the shared cursor.
        let record = unsafe { Record::at(self.cursor.next) }?;
        let cmd = if record.op() > CALL && record.op() != MULTI_DRAW {
            self.cursor.next = record.following();
            record
        } else {
            self.follow()?
        };
        let op = cmd.op();
        if unbound
            && (self.cursor.handle != previous
                || !(binding(op)
                    || matches!(op, SET_RT | SET_TEX_POOL | SET_SAMP_POOL | JUMP | CALL)))
        {
            return None;
        }
        Some(cmd)
    }
}

const fn tag(op: u32, size: u32) -> u64 {
    op as u64 | (size as u64) << 32
}

struct Record {
    address: *const u8,
    tag: u64,
}

impl Record {
    // Replay owns the flattened command lists for the duration of the scan.
    // A non-null position is a readable record header, even at a list end.
    // Never step over links, list ends or indirect draws in a linear run.
    #[inline(always)]
    unsafe fn at(position: *const u8) -> Option<Self> {
        if position.is_null() {
            return None;
        }
        // On Apple silicon op and size form one little-endian header.
        let tag = unsafe { position.cast::<u64>().read_unaligned() };
        Some(Self {
            address: position,
            tag,
        })
    }

    #[inline(always)]
    fn following(&self) -> *const u8 {
        self.address.wrapping_add(self.size() as usize)
    }

    fn op(&self) -> u32 {
        self.tag as u32
    }

    fn size(&self) -> u32 {
        (self.tag >> 32) as u32
    }

    fn data(&self) -> *const c_void {
        self.address.wrapping_add(size_of::<Header>()).cast()
    }

    // Canonical records have opcode-specific payloads. Read the fields
    // actually present, including for compact draws and state changes.
    fn word<T: Copy>(&self, offset: usize) -> T {
        unsafe { self.data().byte_add(offset).cast::<T>().read_unaligned() }
    }

    fn mesh_tasks(&self) -> bool {
        self.op() == DRAW && matches!(self.word::<i32>(0), 64 | 65)
    }

    fn small_copy(&self) -> bool {
        self.size() >= 32 && (1..=4096).contains(&self.word::<u64>(16))
    }

    fn targets(&self) -> u32 {
        let mut mask = if self.word::<u64>(208) == 0 { 0 } else { 0x300 };
        for i in 0..self.word::<i32>(0).clamp(0, 8) as usize {
            if self.word::<u64>(8 + i * 8) != 0 {
                mask |= 1 << i;
            }
        }
        mask
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Extent {
    width: usize,
    height: usize,
}

impl Extent {
    fn too_large(self, target: Self) -> bool {
        self.width.wrapping_mul(self.height).wrapping_mul(2)
            > target.width.wrapping_mul(target.height)
    }
}

#[repr(C)]
struct Area {
    scissor: [i32; 4],
    viewport: [f32; 4],
    has_scissor: i32,
    has_viewport: i32,
    mode: i32,
    wide_lines: i32,
}

impl Area {
    fn set_viewport(&mut self, cmd: &Record) {
        if cmd.word::<i32>(0) == 0 && cmd.word::<i32>(4) >= 1 {
            self.viewport = cmd.word(8);
            self.has_viewport = 1;
        }
    }

    #[inline(always)]
    fn far(&self, target: Extent, use_viewport: bool) -> Extent {
        let crop =
            use_viewport && self.has_viewport != 0 && self.viewport.iter().all(|x| x.is_finite());
        let far = |axis: usize, limit: usize| {
            let start = self.scissor[axis] as i64;
            let mut edge = if self.has_scissor != 0 {
                (start + self.scissor[axis + 2] as i64).max(1) as usize
            } else {
                limit
            };
            if crop {
                let base = self.viewport[axis] as f64;
                let extent = self.viewport[axis + 2] as f64;
                let end = (base + extent.max(0.0)).ceil().max(1.0) as usize;
                if end < edge && (self.has_scissor == 0 || start < end as i64) {
                    edge = end;
                }
            }
            edge.min(limit)
        };
        Extent {
            width: far(0, target.width),
            height: far(1, target.height),
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_pass_far(area: &Area, target: Extent, use_viewport: i32) -> Extent {
    area.far(target, use_viewport != 0)
}

#[unsafe(no_mangle)]
extern "C" fn feo_pass_area(
    stream: &mut Stream,
    area: &mut Area,
    target: Extent,
    extent: &mut Extent,
    accept: extern "C" fn(*const c_void, i32, i32) -> i32,
) -> i32 {
    let mut unbound = false;
    let mut updated = false;
    let mut remaining = 32768;
    while remaining != 0 {
        if !unbound {
            let mut far = *extent;
            let fits = stream.direct(
                &mut remaining,
                area,
                // Polygon mode (kind 4) can affect a subsequent viewport.
                |area, cmd| match cmd.op() {
                    BIND_STATE => cmd.word::<i32>(0) != 4,
                    VIEWPORTS => {
                        area.set_viewport(cmd);
                        true
                    }
                    _ => false,
                },
                |area, cmd| {
                    area.scissor = cmd.word(0);
                    area.has_scissor = 1;
                },
                |area, cmd| {
                    let crop = area.has_viewport != 0
                        && area.mode == 2
                        && area.wide_lines == 0
                        && (4..=8).contains(&cmd.word::<i32>(0));
                    let next = area.far(target, crop);
                    far.width = far.width.max(next.width);
                    far.height = far.height.max(next.height);
                    !far.too_large(target)
                },
            );
            *extent = far;
            if !fits {
                return 0;
            }
            if remaining == 0 {
                break;
            }
        }
        remaining -= 1;
        let Some(cmd) = stream.next(unbound) else {
            break;
        };
        match cmd.op() {
            SCISSOR => {
                area.scissor = cmd.word(0);
                area.has_scissor = 1;
            }
            VIEWPORTS => area.set_viewport(&cmd),
            BIND_STATE => {
                if cmd.word::<i32>(0) == 4 {
                    area.mode = (cmd.word::<u8>(4) >> 3 & 3) as i32;
                }
            }
            MULTI_DRAW if updated => break,
            DRAW | DRAW_IDX | MULTI_DRAW => {
                let prim: i32 = cmd.word(if cmd.op() == MULTI_DRAW { 36 } else { 0 });
                let triangle = area.mode == 2 && area.wide_lines == 0 && (4..=8).contains(&prim);
                let next = area.far(target, triangle);
                extent.width = extent.width.max(next.width);
                extent.height = extent.height.max(next.height);
                if extent.too_large(target) {
                    return 0;
                }
            }
            SET_RT => {
                unbound = cmd.targets() == 0;
                if unbound {
                    if stream.unbind == 0 {
                        break;
                    }
                } else if accept(cmd.data(), stream.cont, stream.subset) == 0 {
                    break;
                }
            }
            UPDATE_UB | COPY_B2B => {
                if stream.defer == 0 || (cmd.op() == COPY_B2B && !cmd.small_copy()) {
                    break;
                }
                updated = true;
            }
            op if passive(op) => (),
            _ => break,
        }
    }
    1
}

type Programs = *mut *const c_void;
type Bind = extern "C" fn(Programs, *const c_void);
type Splits = extern "C" fn(Programs) -> i32;

// Stop at the first compatible depth target. Replay validates the texture
// and its view before the second bounded scan confirms an actual draw.
#[unsafe(no_mangle)]
extern "C" fn feo_pass_depth(
    stream: &mut Stream,
    programs: Programs,
    writes: i32,
    bind: Bind,
    splits: Splits,
    matches: extern "C" fn(*const c_void, i32) -> i32,
) -> *const c_void {
    let mut draws = 0;
    let mut unbound = false;
    // During lookahead only a program bind changes the shader stages.
    // Check split eligibility lazily at the first draw after each bind.
    let mut checked = false;
    let mut eligible = |checked: &mut bool| {
        draws += 1;
        if draws > 32 || (!*checked && splits(programs) != 0) {
            return false;
        }
        *checked = true;
        true
    };
    let mut remaining = 512;
    while remaining != 0 {
        if !unbound {
            let valid = stream.direct(
                &mut remaining,
                &mut (),
                |_, cmd| matches!(cmd.op(), VIEWPORTS | BIND_STATE),
                |_, _| (),
                |_, _| eligible(&mut checked),
            );
            if !valid || remaining == 0 {
                break;
            }
        }
        remaining -= 1;
        let Some(cmd) = stream.next(unbound) else {
            break;
        };
        match cmd.op() {
            BIND_PROGRAM => {
                bind(programs, cmd.data());
                checked = false;
            }
            DRAW | DRAW_IDX | MULTI_DRAW => {
                if !eligible(&mut checked) {
                    break;
                }
            }
            SET_RT => {
                unbound = cmd.targets() == 0;
                if unbound {
                    if stream.unbind == 0 {
                        break;
                    }
                } else {
                    match matches(cmd.data(), stream.subset) {
                        0 => (),
                        1 => return cmd.data(),
                        _ => break,
                    }
                }
            }
            UPDATE_UB | COPY_B2B => {
                if stream.defer == 0 || (cmd.op() == COPY_B2B && !cmd.small_copy()) {
                    break;
                }
            }
            BARRIER => {
                let bits = if cmd.size() >= 12 {
                    cmd.word::<i32>(0)
                } else {
                    0
                };
                if writes != 0 && (writes & !1 != 0 || bits & 8 != 0) && bits & 15 != 0 {
                    break;
                }
            }
            op if passive(op) => (),
            _ => break,
        }
    }
    ptr::null()
}

#[unsafe(no_mangle)]
extern "C" fn feo_pass_confirm(
    stream: &mut Stream,
    programs: Programs,
    bind: Bind,
    splits: Splits,
) -> i32 {
    for _ in 0..128 {
        let Some(cmd) = stream.next(false) else { break };
        match cmd.op() {
            BIND_PROGRAM => bind(programs, cmd.data()),
            DRAW | DRAW_IDX | MULTI_DRAW => return (splits(programs) == 0).into(),
            UPDATE_UB if stream.defer != 0 => (),
            op if passive(op) => (),
            _ => break,
        }
    }
    0
}

#[repr(C)]
struct DrawState {
    programs: [*const c_void; 5],
    channels: u32,
    color: u32,
    depth_stencil: u64,
    bounds: [u32; 3],
    discard: i32,
}

fn update<T: Copy + Eq>(field: &mut T, value: T) -> bool {
    std::mem::replace(field, value) != value
}

type Used = extern "C" fn(&DrawState, u32, *mut c_void) -> u32;

#[unsafe(no_mangle)]
extern "C" fn feo_pass_unused(
    stream: &mut Stream,
    state: &mut DrawState,
    load: u32,
    mut used: u32,
    cache: *mut c_void,
    bind: Bind,
    draw_mask: Used,
    targets: extern "C" fn(*const c_void, i32, i32) -> i32,
    skipped: extern "C" fn(*const u8, *const c_void) -> i32,
) -> u32 {
    let mut active = ALL_TARGETS;
    let mut unbound = false;
    let mut draws = 0;
    let mut dirty = false;
    // The used mask is cumulative. While other draw state is unchanged,
    // selecting a subset of already evaluated channels cannot add a target.
    let mut checked_channels = state.channels;
    let mut remaining = 16384;
    while remaining != 0 {
        // Scissor and viewport changes cannot invalidate the attachment
        // mask. Any binding change goes through the full scanner below.
        if !dirty && !unbound {
            let valid = stream.direct(
                &mut remaining,
                &mut (),
                |_, cmd| {
                    if cmd.op() == BIND_STATE && cmd.word::<i32>(0) == 2 {
                        let channels = cmd.word::<u32>(4);
                        if channels & !checked_channels == 0 {
                            state.channels = channels;
                            return true;
                        }
                    }
                    cmd.op() == VIEWPORTS
                },
                |_, _| (),
                |_, cmd| {
                    draws += 1;
                    draws <= 1024 && !cmd.mesh_tasks()
                },
            );
            if !valid || remaining == 0 {
                return 0;
            }
        }
        remaining -= 1;
        let Some(cmd) = stream.next(unbound) else {
            return if stream.cursor.bad != 0 {
                0
            } else {
                load & !used
            };
        };
        match cmd.op() {
            BIND_PROGRAM => {
                bind(state.programs.as_mut_ptr(), cmd.data());
                dirty = true;
            }
            // Repeated state packets cannot change which attachments the
            // draw uses. Preserve any earlier dirty bit until the next draw.
            BIND_STATE => {
                dirty |= match cmd.word::<i32>(0) {
                    1 => update(&mut state.color, cmd.word(4)),
                    2 => update(&mut state.channels, cmd.word(4)),
                    5 => update(&mut state.depth_stencil, cmd.word(4)),
                    _ => false,
                }
            }
            DEPTH_BOUNDS => dirty |= update(&mut state.bounds, cmd.word(0)),
            RAST_DISCARD => dirty |= update(&mut state.discard, cmd.word(0)),
            DRAW | DRAW_IDX | MULTI_DRAW => {
                draws += 1;
                if draws > 1024 || cmd.mesh_tasks() {
                    return 0;
                }
                if dirty {
                    used |= draw_mask(state, load & active, cache);
                    if used == load {
                        return 0;
                    }
                    checked_channels = state.channels;
                    dirty = false;
                }
            }
            SET_RT => {
                let mask = cmd.targets();
                unbound = mask == 0;
                if unbound {
                    if stream.unbind == 0 {
                        return load & !used;
                    }
                    continue;
                }
                let next = match targets(cmd.data(), stream.cont, stream.subset) {
                    1 => ALL_TARGETS,
                    2 => mask,
                    _ => return load & !used,
                };
                if next != active {
                    active = next;
                    dirty = true;
                }
            }
            DISPATCH if skipped(cmd.address, cmd.data()) != 0 => (),
            COPY_B2T if cmd.word::<u64>(8) == 0 => (),
            COPY_T2T if cmd.word::<u64>(0) == 0 || cmd.word::<u64>(8) == 0 => (),
            CLEAR_BUF if cmd.word::<u64>(8) == 0 => (),
            UPDATE_UB | COPY_B2B | DRAW_TEX | AS_BUILD | AS_COPY | RT_DISPATCH => (),
            CLEAR_COLOR | CLEAR_DS | TF_STATE => return 0,
            op if passive(op) => (),
            DISPATCH | COPY_B2T | COPY_T2T | CLEAR_BUF | super::COPY_T2B | 38 | 54 => {
                return load & !used;
            }
            _ => return 0,
        }
    }
    0
}

// The rest of nvn_rbind is unrelated to attachment analysis. In
// particular, the read-only mask applies only to direct SSBO bindings.
#[repr(C)]
struct Binding {
    kind: u8,
    write: u8,
    types: [u8; 2],
    reg: u16,
    rest: [core::mem::MaybeUninit<u8>; 22],
}

const IMAGE: u8 = 4;
const STORAGE: u8 = 6;
const TEXTURE_UBO: u8 = 13;
const STORAGE_UBO: u8 = 16;
const DYNAMIC: u8 = 17;
const SEPARATE: u8 = 19;
const TEXTURE_POOL: u8 = 22;
const HANDLE: u8 = 24;
const GLOBAL: u8 = 28;
const IMAGE_UBO: u8 = 30;
const BUFFER_UBO: u8 = 31;
const STORAGE_PUSH: u8 = 33;
const IMAGE_POOL: u8 = 43;
const IMAGE_PUSH: u8 = 45;

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pass_writes(bindings: *const Binding, count: i32, read_only: u32) -> i32 {
    for i in 0..count {
        let b = unsafe { &*bindings.add(i as usize) };
        if b.kind == STORAGE && b.reg < 32 && read_only >> b.reg & 1 != 0 {
            continue;
        }
        if b.write != 0
            && matches!(
                b.kind,
                IMAGE
                    | IMAGE_UBO
                    | IMAGE_PUSH
                    | IMAGE_POOL
                    | STORAGE
                    | STORAGE_UBO
                    | STORAGE_PUSH
                    | GLOBAL
            )
        {
            return 1;
        }
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pass_split(
    bindings: *const Binding,
    count: i32,
    handles: i32,
    narrow: i32,
) -> i32 {
    for i in 0..count {
        let kind = unsafe { (*bindings.add(i as usize)).kind };
        if match kind {
            GLOBAL | DYNAMIC | HANDLE | TEXTURE_POOL | IMAGE_PUSH | IMAGE_POOL => true,
            STORAGE | STORAGE_UBO | STORAGE_PUSH => narrow == 0,
            SEPARATE | IMAGE_UBO | BUFFER_UBO => narrow == 0 || handles == 0,
            TEXTURE_UBO => handles == 0,
            _ => false,
        } {
            return 1;
        }
    }
    0
}

#[unsafe(no_mangle)]
extern "C" fn feo_pass_used(
    load: u32,
    channels: u32,
    omap: u32,
    colors: i32,
    depth: i32,
    stencil: i32,
) -> u32 {
    let mut used = (depth as u32) << 8 | (stencil as u32) << 9;
    if colors < 0 {
        used |= 255;
    } else {
        // Each target occupies one nibble of the channel mask. Collapse
        // each nibble to its low bit, then pack the eight bits in order.
        let mask = channels & omap;
        let pairs = mask | (mask >> 2);
        let nibbles = (pairs | (pairs >> 1)) & 0x1111_1111;
        let two = (nibbles | (nibbles >> 3)) & 0x0303_0303;
        let four = (two | (two >> 6)) & 0x000f_000f;
        let eight = (four | (four >> 12)) & 0xff;
        used |= eight & colors as u32;
    }
    used & load
}

type Point = [f64; 2];
type Triangle = [Point; 3];

fn cross(a: Point, b: Point, c: Point) -> f64 {
    (b[0] - a[0]).mul_add(c[1] - a[1], -(b[1] - a[1]) * (c[0] - a[0]))
}

// Each oriented polygon edge must put all four NDC corners on its inside.
fn surrounds<const N: usize>(points: &[Point; N], sign: f64) -> bool {
    for i in 0..N {
        let a = points[i];
        let b = points[(i + 1) % N];
        for corner in [[-1., -1.], [1., -1.], [1., 1.], [-1., 1.]] {
            if cross(a, b, corner) * sign < -1e-5 {
                return false;
            }
        }
    }
    true
}

#[derive(Clone, Copy)]
struct Faces {
    cull: i32,
    front_ccw: bool,
    flip: bool,
}

impl Faces {
    fn visible(self, ccw: bool) -> bool {
        let front = (ccw ^ self.flip) == self.front_ccw;
        !((self.cull == 1 && front) || (self.cull == 2 && !front))
    }

    fn area(self, [a, b, c]: Triangle) -> Option<f64> {
        let area = cross(a, b, c);
        (area.is_finite() && area.abs() >= 1e-4 && self.visible(area > 0.)).then_some(area)
    }

    fn quad(self, a: Triangle, b: Triangle) -> bool {
        if self.area(a).is_none() || self.area(b).is_none() {
            return false;
        }
        // Match two shared vertices one-to-one, then walk the outer
        // perimeter in order. Reject coincident or concave triangles.
        let mut joined = [false; 3];
        let mut taken = [false; 3];
        for (i, p) in a.iter().enumerate() {
            for (j, q) in b.iter().enumerate() {
                if !taken[j] && (p[0] - q[0]).abs() < 1e-6 && (p[1] - q[1]).abs() < 1e-6 {
                    joined[i] = true;
                    taken[j] = true;
                    break;
                }
            }
        }
        let [x, y, z] = match joined {
            [true, true, false] => [0, 2, 1],
            [true, false, true] => [0, 1, 2],
            [false, true, true] => [1, 0, 2],
            _ => return false,
        };
        let Some(w) = taken.iter().position(|&v| !v) else {
            return false;
        };
        let q = [a[x], a[y], a[z], b[w]];
        let turn = |i: usize| {
            let [a, b, c] = [q[i], q[(i + 1) % 4], q[(i + 2) % 4]];
            (b[0] - a[0]).mul_add(c[1] - b[1], -(b[1] - a[1]) * (c[0] - b[0]))
        };
        let first = turn(0);
        if !first.is_finite() || first.abs() < 1e-4 {
            return false;
        }
        let sign = first.signum();
        (0..4).all(|i| turn(i) * sign > 1e-4) && surrounds(&q, sign)
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Operation {
    code: u8,
    reg: u8,
    offset: u16,
    value: f32,
}

#[repr(C)]
struct Expression {
    attr: u8,
    remap: u8,
    counts: [u8; 4],
    ops: [[Operation; 16]; 4],
}

type Uniform = extern "C" fn(i32, u16, *mut f32) -> i32;

impl Expression {
    fn channels(&self, c: usize) -> Option<&[Operation]> {
        self.ops[c].get(..self.counts[c] as usize)
    }

    fn uniforms(&self, read: Uniform) -> Option<[[f32; 16]; 4]> {
        let mut out = [[0.; 16]; 4];
        for (c, values) in out.iter_mut().enumerate() {
            for (op, dst) in self.channels(c)?.iter().zip(values) {
                if op.code == 3 && read(op.reg as i32, op.offset, dst) == 0 {
                    return None;
                }
            }
        }
        Some(out)
    }

    // Reflection emits a short RPN program per component. Reject invalid
    // programs conservatively rather than claiming a full attachment write.
    fn eval(&self, attr: [f32; 4], constants: &[[f32; 16]; 4]) -> Option<[f32; 4]> {
        let mut pos = [0.; 4];
        for (c, dst) in pos.iter_mut().enumerate() {
            let mut stack = [0f32; 8];
            let mut n = 0usize;
            for (op, &uniform) in self.channels(c)?.iter().zip(&constants[c]) {
                let result = match op.code {
                    1 => op.value,
                    2 => *attr.get(op.reg as usize)?,
                    3 => uniform,
                    4 if n >= 1 => {
                        n -= 1;
                        -stack[n]
                    }
                    5..=7 if n >= 2 => {
                        n -= 2;
                        match op.code {
                            5 => stack[n] + stack[n + 1],
                            6 => stack[n] - stack[n + 1],
                            _ => stack[n] * stack[n + 1],
                        }
                    }
                    8 if n >= 3 => {
                        n -= 3;
                        stack[n].mul_add(stack[n + 1], stack[n + 2])
                    }
                    _ => return None,
                };
                *stack.get_mut(n)? = result;
                n += 1;
            }
            if n != 1 {
                return None;
            }
            *dst = stack[0];
        }
        Some(pos)
    }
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
    ty: i32,
    count: i32,
    base: i32,
    base_instance: i32,
    instances: i32,
    buffer: u64,
    indirect: u64,
    multi: u64,
    index: i32,
    pad: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Attachment {
    size: Extent,
    format: usize,
    eligible: i32,
}

#[repr(C)]
struct Cover {
    expr: *const Expression,
    attributes: *const u32,
    streams: *const [u32; 2],
    buffers: *const [u64; 2],
    draw: *const Draw,
    indexed: *const Indexed,
    indices: extern "C" fn(*const Indexed) -> *const u8,
    bytes: extern "C" fn(i32) -> i32,
    vertices: extern "C" fn(u64, u64) -> *const u8,
    uniform: Uniform,
    decode: extern "C" fn(i32, *const u8, *mut f32) -> i32,
    nattr: i32,
    clamp: i32,
    zero: i32,
    cull: i32,
    ccw: i32,
    restart: [u32; 2],
    tri: u32,
    z_ubo: u32,
    z_slot: i32,
    z_off: u32,
    z_w: f32,
    origin: i32,
    swizzle: u32,
    blend: u32,
    channels: u32,
    omap: u32,
    colors: u32,
    depth: i32,
    area: Area,
}

impl Cover {
    fn viewport(&self, size: Extent) -> Option<Faces> {
        let (tw, th) = (size.width as f64, size.height as f64);
        let [x, mut y, w, mut h] = if self.area.has_viewport != 0 {
            self.area.viewport.map(f64::from)
        } else {
            [0., 0., tw, th]
        };
        if self.origin != 0 {
            y += h;
            h = -h;
        }
        match self.swizzle {
            0 => (),
            256 => {
                y += h;
                h = -h;
            }
            _ => return None,
        }
        let (left, right) = if w >= 0. { (x, x + w) } else { (x + w, x) };
        let (top, bottom) = if h >= 0. { (y, y + h) } else { (y + h, y) };
        if left > 0. || top > 0. || right < tw || bottom < th {
            return None;
        }
        if self.area.has_scissor != 0 {
            let [x, y, w, h] = self.area.scissor.map(i64::from);
            if x > 0 || y > 0 || x + w < size.width as i64 || y + h < size.height as i64 {
                return None;
            }
        }
        Some(Faces {
            cull: self.cull,
            front_ccw: self.ccw != 0,
            flip: w * h < 0.,
        })
    }

    fn fullscreen(&self, faces: Faces) -> bool {
        if self.z_ubo & 1 != 0 {
            let mut z = 0.;
            if (self.uniform)(self.z_slot, self.z_off as u16, &mut z) == 0 || !z.is_finite() {
                return false;
            }
            if self.zero == 0 && self.z_ubo & 2 != 0 {
                z = z.mul_add(0.5, self.z_w * 0.5);
            }
            if self.clamp == 0 && !(0.0..=1.0).contains(&(z as f64 / self.z_w as f64)) {
                return false;
            }
        } else if self.clamp == 0 && self.tri & (if self.zero != 0 { 8 } else { 4 }) == 0 {
            return false;
        }
        faces.visible(self.tri & 2 != 0)
    }

    fn vertex_ids(&self) -> Option<([u32; 6], usize)> {
        let mut ids = [0; 6];
        if let Some(d) = unsafe { self.draw.as_ref() } {
            if d.indirect != 0 || d.multi != 0 || d.instances < 1 || d.first < 0 {
                return None;
            }
            let n = draw_count(d.prim, d.count)?;
            for (k, id) in ids[..n].iter_mut().enumerate() {
                *id = d.first as u32 + k as u32;
            }
            return Some((ids, n));
        }
        let d = unsafe { self.indexed.as_ref() }?;
        let n = draw_count(d.prim, d.count)?;
        if d.indirect != 0 || d.multi != 0 || d.instances < 1 || !(0..=2).contains(&d.ty) {
            return None;
        }
        let data = (self.indices)(d);
        if data.is_null() {
            return None;
        }
        let width = 1usize << d.ty;
        let restart = self.restart[0] != 0 && (self.restart[1] as u64) < 1u64 << (8 * width);
        for (k, id) in ids[..n].iter_mut().enumerate() {
            let p = data.wrapping_add(k * width);
            let raw = unsafe {
                match width {
                    1 => *p as u32,
                    2 => p.cast::<u16>().read_unaligned() as u32,
                    _ => p.cast::<u32>().read_unaligned(),
                }
            };
            if restart && raw == self.restart[1] {
                return None;
            }
            *id = u32::try_from(raw as i64 + d.base as i64).ok()?;
        }
        Some((ids, n))
    }

    fn position(&self, faces: Faces) -> Option<bool> {
        let expr = unsafe { self.expr.as_ref() }?;
        let (ids, n) = self.vertex_ids()?;
        let a = expr.attr as usize;
        if a >= 32 || a as i32 >= self.nattr {
            return None;
        }
        let attr = unsafe { *self.attributes.add(a) };
        let st = (attr >> 27) as usize;
        let fmt = (attr & 255) as i32;
        if st >= 16 || fmt == 0 {
            return None;
        }
        let [stride, divisor] = unsafe { *self.streams.add(st) };
        let [addr, size] = unsafe { *self.buffers.add(st) };
        if divisor != 0 || addr == 0 {
            return None;
        }
        let bytes = (self.bytes)(fmt);
        if bytes <= 0 {
            return None;
        }
        let mut offsets = [0u64; 6];
        let (mut first, mut last) = (u64::MAX, 0u64);
        for (offset, id) in offsets[..n].iter_mut().zip(ids) {
            *offset = (id as u64 * stride as u64).checked_add(((attr >> 8) & 0x7ffff) as u64)?;
            let end = offset.checked_add(bytes as u64)?;
            if end > size {
                return None;
            }
            first = first.min(*offset);
            last = last.max(end);
        }
        if last <= first || last - first > 65536 {
            return None;
        }
        let high = addr.checked_add(last)?;
        let src = (self.vertices)(addr + first, high);
        if src.is_null() {
            return None;
        }
        let uniforms = expr.uniforms(self.uniform)?;
        let mut p = [[0.; 2]; 6];
        for (point, off) in p[..n].iter_mut().zip(offsets) {
            let mut av = [0.; 4];
            if (self.decode)(
                fmt,
                src.wrapping_add((off - first) as usize),
                av.as_mut_ptr(),
            ) == 0
            {
                return None;
            }
            let [x, y, mut z, w] = expr.eval(av, &uniforms)?;
            if self.zero == 0 && expr.remap != 0 {
                z = z.mul_add(0.5, w * 0.5);
            }
            if w <= 0. || ![x, y, z, w].into_iter().all(f32::is_finite) {
                return None;
            }
            if self.clamp == 0 && !(0.0..=1.0).contains(&(z as f64 / w as f64)) {
                return None;
            }
            *point = [x as f64 / w as f64, y as f64 / w as f64];
        }
        let first = [p[0], p[1], p[2]];
        Some(match n {
            3 => faces
                .area(first)
                .is_some_and(|area| area.abs() >= 8. - 1e-4 && surrounds(&first, area.signum())),
            4 => faces.quad(first, [p[2], p[1], p[3]]),
            _ => faces.quad(first, [p[3], p[4], p[5]]),
        })
    }
}

fn draw_count(prim: i32, count: i32) -> Option<usize> {
    matches!((prim, count), (TRIANGLES, 3 | 6) | (STRIP, 4)).then_some(count as usize)
}

fn channels(format: usize) -> u32 {
    match format {
        1 => 8,
        10..=14 | 20 | 22..=25 | 53..=55 => 1,
        30..=34 | 60 | 62..=65 | 103..=105 => 3,
        92 | 93 => 7,
        _ => 15,
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_pass_cover(context: &Cover, attachments: &[Attachment; 9], mask: u32) -> u32 {
    let mut size = Extent {
        width: usize::MAX,
        height: usize::MAX,
    };
    for a in attachments {
        if a.size.width != 0 && a.size.height != 0 {
            size.width = size.width.min(a.size.width);
            size.height = size.height.min(a.size.height);
        }
    }
    if size.width == usize::MAX {
        return 0;
    }
    let Some(faces) = context.viewport(size) else {
        return 0;
    };
    if context.tri != 0 {
        if !context.fullscreen(faces) {
            return 0;
        }
    } else if context.position(faces) != Some(true) {
        return 0;
    }
    let mut cover = 0;
    for (i, a) in attachments.iter().enumerate() {
        if mask >> i & 1 == 0
            || a.eligible == 0
            || a.size.width > size.width
            || a.size.height > size.height
        {
            continue;
        }
        if i == 8 {
            if context.depth != 0 {
                cover |= 1 << 8;
            }
        } else if context.colors & !context.blend & (1 << i) != 0 {
            let available = (context.channels & context.omap) >> (4 * i);
            if channels(a.format) & !available == 0 {
                cover |= 1 << i;
            }
        }
    }
    cover
}
