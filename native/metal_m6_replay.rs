// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// CPU-side Metal replay. The submit thread owns the live state, snapshots,
// and negative caches. Never hold the texture registry lock on a sparse
// query, UBO read or pipeline operation.
use crate::metal_library::{Id, Owned, objc_msgSend, sel_registerName, send};
use core::{
    ffi::{CStr, c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr,
};

const TEX: u8 = 3;
const IMG: u8 = 4;
const TBUF: u8 = 5;
const SBUFP: u8 = 6;
const TEXU: u8 = 13;
const SBUFU: u8 = 16;
const TEXD: u8 = 17;
const TEXA: u8 = 19;
const TEXP: u8 = 22;
const TEXH: u8 = 24;
const GMEM: u8 = 28;
const IMGU: u8 = 30;
const TBUFU: u8 = 31;
const SBUFQ: u8 = 33;
const IMGP: u8 = 43;
const IMGQ: u8 = 45;

#[repr(C)]
struct Binding {
    kind: u8,
    rw: u8,
    _dummy: u16,
    reg: u16,
    _aid: u16,
    offset: u16,
    n: u16,
    secondary: u16,
    other: u8,
    _meta: [u8; 6],
    raw_id: u8,
    _tail: [u8; 6],
}

#[repr(C)]
struct Texture {
    _desc: [u8; 48],
    size: u64,
    _layout: [u8; 32],
    mem: u64,
    _owner: [u64; 3],
    serial: u64,
}

#[repr(C)]
struct Targets {
    count: i32,
    colors: [*const Texture; 8],
    views: [[u8; 16]; 8],
    active: [u8; 8],
    depth: *const Texture,
    _tail: [u8; 24],
}

impl Targets {
    fn count(&self) -> usize {
        self.count.clamp(0, 8) as usize
    }
    fn texture(&self, i: usize) -> Option<&Texture> {
        // Replay retains the texture snapshots throughout the scan.
        unsafe { if i == 8 { self.depth } else { self.colors[i] }.as_ref() }
    }
}

#[repr(C)]
#[derive(Default)]
struct Ranges {
    generation: u64,
    version: u64,
    serial: [u64; 9],
    mem: [u64; 9],
    size: [u64; 9],
    lo: [u64; 9],
    hi: [u64; 9],
    min: u64,
    max: u64,
    min_serial: u64,
    max_serial: u64,
    count: i32,
    bad: i32,
    has_memory: i32,
    write: u16,
    read: u16,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Memo {
    pass: u64,
    version: u64,
    registration: u64,
    serial: u64,
    program: u64,
    pool: u64,
    reads: u64,
    updates: u64,
    args: u64,
    uniforms: u64,
    flags: i32,
    base: i32,
    pending: i32,
    deferred: i32,
}

#[repr(C)]
struct Shader {
    bindings: *const Binding,
    indices: *const u8,
    stage: i32,
    count: i32,
    dynamic: i32,
    pool: i32,
    bindless: i32,
    bad: i32,
    mask: i32,
    saved: Memo,
}

#[repr(C)]
struct Buffer {
    stage: i32,
    index: i32,
    address: u64,
    size: u64,
}

#[repr(C)]
struct Input {
    args: *const u64,
    uniforms: *const u64,
    slots: *const [u64; 16],
    ssbo: *const [Buffer; 16],
    push: *const u8,
}

#[repr(C)]
#[derive(Default, Clone, Copy, Eq, PartialEq)]
struct SampleId {
    id: i32,
    color: u8,
    depth: u8,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Snapshot {
    serial: u64,
    mem: u64,
    size: u64,
}

const _: () = {
    assert!(size_of::<Targets>() == 240 && offset_of!(Targets, depth) == 208);
    assert!(size_of::<Texture>() == 128 && offset_of!(Texture, serial) == 120);
    assert!(size_of::<Binding>() == 28 && offset_of!(Binding, raw_id) == 21);
    assert!(size_of::<SampleId>() == 8 && size_of::<Buffer>() == 24);
    assert!(size_of::<Ranges>() == 424 && size_of::<Shader>() == 144);
    assert!(offset_of!(Shader, saved) == 48 && size_of::<Memo>() == 96);
};

unsafe extern "C" {
    static feo_dsr_input: Input;
    fn feo_dsr_status(state: *mut Memo) -> i32;
    fn feo_dsr_stage(program: *const c_void, stage: i32, out: *mut Shader) -> i32;
    fn feo_dsr_save(program: *const c_void, stage: i32, memo: *const Memo);
    fn feo_dsr_over() -> i32;
    fn feo_dsr_snapshot(ids: *const SampleId, n: i32, out: *mut Snapshot);
    fn feo_dsr_slot0() -> i32;
    fn feo_dsr_bound(stage: i32, kind: i32, reg: i32) -> i32;
    fn feo_dsr_span(addr: u64, hi: *mut u64) -> i32;
    fn feo_dsr_base(stage: i32, reg: i32, len: *mut u64) -> *const u8;
    fn feo_dsr_read(stage: i32, reg: i32, off: i32, len: usize, out: *mut u8) -> i32;
    fn nvn_sparse_alias(lo: u64, hi: u64) -> i32;
    fn nvn_sparse_read_alias(lo: u64, hi: u64) -> i32;
    fn dsr_range_hits_rt(
        lo: u64,
        hi: u64,
        count: i32,
        starts: *const u64,
        ends: *const u64,
        min: u64,
        max: u64,
        has_memory: i32,
        bad: i32,
        write: u16,
        read: u16,
    ) -> i32;
}

type Scan = Result<(), &'static CStr>;

impl Ranges {
    fn slots(&self) -> impl Iterator<Item = usize> {
        (0..self.count as usize).chain([8])
    }

    fn matches(&self, targets: &Targets, generation: u64) -> bool {
        self.generation == generation
            && self.count == targets.count() as i32
            && self.slots().all(|i| {
                let (serial, mem, size) = targets
                    .texture(i)
                    .map_or((0, 0, 0), |t| (t.serial, t.mem, t.size));
                (self.serial[i], self.mem[i], self.size[i]) == (serial, mem, size)
            })
    }

    fn refresh(&mut self, targets: &Targets, generation: u64) {
        if self.matches(targets, generation) {
            return;
        }
        self.version = self.version.wrapping_add(1);
        self.generation = generation;
        self.count = targets.count() as i32;
        self.min = u64::MAX;
        self.min_serial = u64::MAX;
        self.max = 0;
        self.max_serial = 0;
        self.write = 0;
        self.read = 0;
        self.bad = 0;
        self.has_memory = 0;
        for i in (0..targets.count()).chain([8]) {
            let (serial, mem, size) = targets
                .texture(i)
                .map_or((0, 0, 0), |t| (t.serial, t.mem, t.size));
            self.serial[i] = serial;
            self.mem[i] = mem;
            self.size[i] = size;
            if serial != 0 {
                self.min_serial = self.min_serial.min(serial);
                self.max_serial = self.max_serial.max(serial);
            }
            self.lo[i] = 0;
            self.hi[i] = 0;
            if mem == 0 {
                continue;
            }
            let Some(end) = mem.checked_add(size).filter(|&end| end > mem) else {
                self.bad = 1;
                self.hi[i] = u64::MAX;
                continue;
            };
            self.lo[i] = mem;
            self.hi[i] = end;
            self.has_memory = 1;
            self.min = self.min.min(mem);
            self.max = self.max.max(end);
            if unsafe { nvn_sparse_alias(mem, end) } != 0 {
                self.write |= 1 << i;
            }
            if unsafe { nvn_sparse_read_alias(mem, end) } != 0 {
                self.read |= 1 << i;
            }
        }
    }

    fn plain(&self) -> bool {
        self.bad == 0 && self.write == 0 && self.read == 0
    }

    fn buffer_hits(&self, address: u64, size: u64) -> bool {
        if address == 0 {
            return true;
        }
        let mut hi;
        if size == 0 {
            if self.plain() && (self.has_memory == 0 || address >= self.max) {
                return false;
            }
            hi = 0;
            if unsafe { feo_dsr_span(address, &mut hi) } == 0 || hi <= address {
                return true;
            }
        } else {
            let Some(end) = address.checked_add(size) else {
                return true;
            };
            hi = end;
        }
        unsafe {
            dsr_range_hits_rt(
                address,
                hi,
                self.count,
                self.lo.as_ptr(),
                self.hi.as_ptr(),
                self.min,
                self.max,
                self.has_memory,
                self.bad,
                self.write,
                self.read,
            ) != 0
        }
    }

    fn snapshot(&self, id: SampleId, t: Snapshot) -> Scan {
        if t.serial == 0 {
            return Err(c"unreg");
        }
        let end = t
            .mem
            .checked_add(t.size)
            .filter(|_| t.size != 0)
            .unwrap_or(0);
        let skip = t.mem == 0
            || (end != 0
                && self.plain()
                && (self.has_memory == 0 || end <= self.min || t.mem >= self.max));
        if skip && (t.serial < self.min_serial || t.serial > self.max_serial) {
            return Ok(());
        }
        let mut color = false;
        let mut write = None;
        let mut read = None;
        for i in self.slots() {
            // A fragment read of its own color slot is ordered by the feedback
            // pass. Other color slots still need independent alias checks.
            if i == 8 && color {
                break;
            }
            let reason = if i == 8 {
                c"depth-alias"
            } else {
                c"color-alias"
            };
            if self.serial[i] == t.serial {
                if i == 8 && id.depth != 0 {
                    break;
                }
                if i == 8 || id.color == 0 {
                    return Err(reason);
                }
                color = true;
            } else if !skip
                && self.hi[i] != 0
                && (end == 0
                    || (t.mem < self.hi[i] && self.lo[i] < end)
                    || (self.read & (1 << i) != 0
                        && *write
                            .get_or_insert_with(|| unsafe { nvn_sparse_alias(t.mem, end) != 0 }))
                    || (self.write & (1 << i) != 0
                        && *read.get_or_insert_with(|| unsafe {
                            nvn_sparse_read_alias(t.mem, end) != 0
                        })))
            {
                return Err(reason);
            }
        }
        Ok(())
    }
}

// Preserve the original 64-ID snapshot boundary, including deduplication
// across stages. Only the renderer can safely read the resizable registry.
struct Batch<'a> {
    ranges: &'a Ranges,
    ids: [SampleId; 64],
    len: usize,
}

impl Batch<'_> {
    fn push(&mut self, id: SampleId) -> Scan {
        if id.id < 0 || (self.len != 0 && self.ids[self.len - 1] == id) {
            return Ok(());
        }
        self.ids[self.len] = id;
        self.len += 1;
        if self.len == 64 {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Scan {
        if self.len == 0 {
            return Ok(());
        }
        let mut out = [MaybeUninit::<Snapshot>::uninit(); 64];
        unsafe {
            feo_dsr_snapshot(self.ids.as_ptr(), self.len as i32, out.as_mut_ptr().cast());
        }
        for (id, entry) in self.ids[..self.len].iter().zip(out) {
            self.ranges.snapshot(*id, unsafe { entry.assume_init() })?;
        }
        self.len = 0;
        Ok(())
    }
}

// Probe each uniform slot once per shader. On a fast-base miss the renderer
// may still be able to read the value through a sparse or pending update.
struct Uniforms {
    stage: i32,
    probed: u16,
    bases: [*const u8; 16],
    sizes: [u64; 16],
}

impl Uniforms {
    fn new(stage: i32) -> Self {
        Self {
            stage,
            probed: 0,
            bases: [ptr::null(); 16],
            sizes: [0; 16],
        }
    }

    #[inline]
    fn read<const N: usize>(&mut self, reg: u16, off: u32) -> Option<[u8; N]> {
        let i = usize::from(reg);
        if i < 16 {
            if self.probed & (1 << i) == 0 {
                self.probed |= 1 << i;
                self.bases[i] = unsafe { feo_dsr_base(self.stage, reg.into(), &mut self.sizes[i]) };
            }
            if !self.bases[i].is_null() {
                return (u64::from(off) + N as u64 <= self.sizes[i]).then(|| unsafe {
                    self.bases[i]
                        .add(off as usize)
                        .cast::<[u8; N]>()
                        .read_unaligned()
                });
            }
        }
        let mut value = [0; N];
        (unsafe { feo_dsr_read(self.stage, reg.into(), off as i32, N, value.as_mut_ptr()) } != 0)
            .then_some(value)
    }

    fn word(&mut self, reg: u16, offset: u32) -> u32 {
        self.read(reg, offset).map_or(0, u32::from_ne_bytes)
    }

    fn texture_id(&mut self, b: &Binding, off: u32, base: i32) -> i32 {
        let mut h = self.word(b.reg, off);
        if b.n == 0 && b.kind != IMGU && b.secondary != 0 {
            let other = self.word(b.other.into(), u32::from(b.secondary) - 1);
            h |= if b.raw_id != 0 { other << 20 } else { other };
        }
        if h == 0 {
            return -1;
        }
        let id = h & 0xfffff;
        if id == 0 {
            return unsafe { feo_dsr_slot0() };
        }
        (id as i32).wrapping_add(base)
    }

    fn storage_hits(&mut self, b: &Binding, ranges: &Ranges) -> bool {
        let address = match b.kind {
            SBUFP if b.reg < 16 => {
                let v = unsafe { &(*feo_dsr_input.ssbo.add(self.stage as usize))[b.reg as usize] };
                return ranges.buffer_hits(v.address, v.size);
            }
            SBUFU if b.n == 0 && b.reg < 16 => {
                let Some(bytes) = self.read(b.reg, b.offset.into()) else {
                    return true;
                };
                u64::from_ne_bytes(bytes)
            }
            SBUFQ if b.offset <= 2048 - 8 => unsafe {
                feo_dsr_input
                    .push
                    .add(b.offset as usize)
                    .cast::<u64>()
                    .read_unaligned()
            },
            _ => return true,
        };
        let address = if address >> 45 != 0 {
            (address & ((1 << 45) - 1)) << 4
        } else {
            address
        };
        ranges.buffer_hits(address, 0)
    }
}

impl Shader {
    fn hit(&self, now: &Memo, program: *const c_void, st: usize) -> bool {
        let m = &self.saved;
        if self.bad != 0
            || m.pass != now.pass
            || m.version != now.version
            || m.flags != now.flags
            || m.base != now.base
            || m.args != unsafe { *feo_dsr_input.args.add(st) }
            || m.registration != now.registration
            || m.serial != now.serial
            || m.program != now.program
            || m.pool != now.pool
        {
            return false;
        }
        if self.mask == 0 {
            return true;
        }
        if m.pending != now.pending
            || m.deferred != now.deferred
            || m.reads != now.reads
            || m.updates != now.updates
        {
            return false;
        }
        if m.uniforms != unsafe { *feo_dsr_input.uniforms.add(st) } {
            let mut mask = self.mask as u16;
            while mask != 0 {
                let slot = mask.trailing_zeros() as usize;
                if unsafe { (*feo_dsr_input.slots.add(st))[slot] } > m.uniforms {
                    return false;
                }
                mask &= mask - 1;
            }
            unsafe {
                feo_dsr_save(program, st as i32, ptr::null());
            }
        }
        true
    }

    fn scan(&self, stage: i32, state: &Memo, batch: &mut Batch<'_>) -> Scan {
        let same = state.flags & 4 != 0;
        let narrow = state.flags & 8 != 0;
        let handles = stage <= 1 && state.flags & 3 != 0 && state.flags & 16 != 0;
        let fragment = state.flags & 3 == 1 && stage == 1;
        if !same && (self.dynamic != 0 || self.pool != 0 || (self.bindless != 0 && !handles)) {
            return Err(c"unknown-handles");
        }
        let mut uniforms = Uniforms::new(stage);
        for i in 0..self.count as usize {
            // The shader reflection owns both arrays; sh_lists() rebuilds the
            // compact index list before the renderer hands it to us.
            let b = unsafe { &*self.bindings.add(*self.indices.add(i) as usize) };
            let kind = b.kind;
            match kind {
                SBUFP | SBUFU | SBUFQ | GMEM if !same => {
                    if !narrow || uniforms.storage_hits(b, batch.ranges) {
                        return Err(if self.bindless != 0 {
                            c"bindless-buffer"
                        } else {
                            c"storage-buffer"
                        });
                    }
                    continue;
                }
                IMGQ | IMGP => return Err(c"unknown-binding"),
                TEXD | TEXH | TEXP if !same => return Err(c"unknown-binding"),
                TEXU if !handles => return Err(c"texu"),
                IMGU | TBUFU | TEXA if !narrow || !handles => {
                    if !same || kind == IMGU {
                        return Err(c"unknown-binding");
                    }
                    continue;
                }
                TEXU | IMGU | TBUFU | TEXA => {
                    if b.n > 512 || (kind == TEXA && b.n == 0) {
                        return Err(c"unknown-binding");
                    }
                }
                TEX | IMG | TBUF => {}
                _ => continue,
            }
            let color = u8::from(fragment && kind == TEX);
            let depth = u8::from(
                fragment && handles && state.flags & 32 != 0 && matches!(kind, TEX | TEXU),
            );
            let n = if matches!(kind, TEXU | IMGU | TBUFU | TEXA) {
                b.n.max(1)
            } else {
                1
            };
            for k in 0..u32::from(n) {
                let off = u32::from(b.offset) + 8 * k;
                let id = match kind {
                    TEXU | IMGU | TBUFU => uniforms.texture_id(b, off, state.base),
                    TEXA => unsafe { feo_dsr_bound(stage, kind.into(), off as i32) },
                    _ if self.stage < 6 => unsafe {
                        feo_dsr_bound(self.stage, kind.into(), b.reg.into())
                    },
                    _ => -1,
                };
                batch.push(SampleId { id, color, depth })?;
            }
        }
        Ok(())
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_draw_samples_rt(
    program: *const c_void,
    targets: &Targets,
    ranges: &mut Ranges,
    generation: u64,
) -> *const c_char {
    ranges.refresh(targets, generation);
    let mut now = Memo {
        version: ranges.version,
        ..Memo::default()
    };
    let memoize = unsafe { feo_dsr_status(&mut now) } != 0;
    let mut batch = Batch {
        ranges,
        ids: [SampleId::default(); 64],
        len: 0,
    };
    let mut checked = 0;
    for st in 0..5 {
        let mut shader = MaybeUninit::<Shader>::uninit();
        if unsafe { feo_dsr_stage(program, st, shader.as_mut_ptr()) } == 0 {
            continue;
        }
        let shader = unsafe { shader.assume_init() };
        if memoize && shader.hit(&now, program, st as usize) {
            continue;
        }
        if let Err(reason) = shader.scan(st, &now, &mut batch) {
            return reason.as_ptr();
        }
        checked |= 1 << st;
    }
    if let Err(reason) = batch.flush() {
        return reason.as_ptr();
    }
    // A slow UBO read can overflow the pending list. Publish negative
    // results only after all texture lookups and the final overflow check.
    if memoize && checked != 0 && unsafe { feo_dsr_over() } == 0 {
        for st in 0..5 {
            if checked & (1 << st) != 0 {
                unsafe {
                    feo_dsr_save(program, st, &now);
                }
            }
        }
    }
    ptr::null()
}

#[repr(C)]
#[derive(Default)]
struct Attachment {
    serial: u64,
    bytes: u64,
    level: u32,
    slice: u32,
    index: i32,
    plane: u8,
    state: u8,
    reader: u8,
    drawn: u8,
    why: u8,
    load: u8,
    wrote: u8,
    writer: u8,
    image: u8,
    raster: u8,
    sanitized: u8,
    key: *const c_char,
    slot: i32,
    family: Id,
}

#[repr(C)]
#[derive(Default)]
struct ClearState {
    _masks: [u16; 2],
    extent: [[u32; 2]; 2],
    depth: f64,
    stencil: u32,
    flags: u8,
    whole: u8,
    colors: [[f64; 4]; 8],
    color_mask: u8,
}

#[repr(C)]
#[derive(Default)]
struct DepthClear {
    object: Id,
    depth: f64,
    stencil: u32,
    valid: [u8; 2],
    extent: [[u32; 2]; 2],
}

#[repr(C)]
struct ColorClear {
    object: Id,
    rgba: [f64; 4],
    valid: u8,
}

#[repr(C)]
struct Stats {
    all: *mut u64,
    dead: *mut u64,
    bytes: *mut u64,
    store: *mut u64,
    saved: *mut u64,
}

const _: () = {
    assert!(size_of::<Attachment>() == 64 && offset_of!(Attachment, family) == 56);
    assert!(offset_of!(ClearState, depth) == 24 && offset_of!(ClearState, color_mask) == 296);
    assert!(
        size_of::<ColorClear>() == 48
            && size_of::<DepthClear>() == 40
            && offset_of!(DepthClear, extent) == 24
    );
};

unsafe extern "C" {
    fn objc_retain(object: Id) -> Id;
    static feo_sd_stats: Stats;
    fn feo_sd_changed(serial: u64);
    fn feo_sd_valid(texture: Id, depth: i32);
    fn feo_sd_depth(texture: Id, create: i32) -> *mut DepthClear;
    fn feo_sd_color(texture: Id) -> *mut ColorClear;
    fn feo_sd_invalidate(texture: Id);
    fn feo_sd_dump(att: &Attachment, dead: i32);
}

impl Attachment {
    fn unchanged(&self) -> bool {
        self.load != 0 && self.wrote == 0
    }

    fn discard(&self, combined: Option<Id>) -> bool {
        // Storing a color tile with image writes alone overwrites the shader's
        // result with the original contents of the attachment.
        let image_only = self.plane == 0 && self.load != 0 && self.image != 0 && self.raster == 0;
        (self.unchanged() || image_only) && !(self.plane != 0 && combined == Some(self.family))
    }

    fn depth_update(&self, state: &ClearState, entry: &mut DepthClear, discard: bool) {
        let plane = usize::from(self.plane != 1);
        let cleared = state.flags & (1 << plane) != 0;
        if discard || state.whole != 0 || self.image != 0 || (cleared && state.flags & 4 == 0) {
            entry.valid[plane] = 0;
        } else if cleared {
            entry.valid[plane] = 1;
            if plane == 0 {
                entry.depth = state.depth;
            } else {
                entry.stencil = state.stencil;
            }
            entry.extent[plane] = state.extent[plane];
        } else if state.extent[plane][0] != 0 {
            for (dst, value) in entry.extent[plane].iter_mut().zip(state.extent[plane]) {
                *dst = (*dst).max(value);
            }
        }
    }

    unsafe fn finish(&self, state: &ClearState, encoder: Id, discard: bool, no_draws: bool) {
        // Match Metal's NSUInteger ABI. The encoder is owned by the active pass.
        let action = usize::from(!discard);
        unsafe {
            match self.plane {
                1 => send!(encoder,c"setDepthStoreAction:",usize=>action; ()),
                2 => send!(encoder,c"setStencilStoreAction:",usize=>action; ()),
                _ => {
                    send!(encoder,c"setColorStoreAction:atIndex:",usize=>action,usize=>self.index as usize; ())
                }
            }
            if self.wrote != 0 {
                feo_sd_changed(self.serial);
            }
            if self.family.is_null() {
                return;
            }
            let texture = Owned(objc_retain(self.family));
            if !discard {
                feo_sd_valid(texture.0, i32::from(self.plane));
            } else if self.unchanged() {
                return;
            }
            if self.plane != 0 {
                let create = !discard
                    && state.flags & self.plane != 0
                    && state.flags & 4 != 0
                    && state.whole == 0
                    && self.image == 0;
                if let Some(entry) = feo_sd_depth(texture.0, i32::from(create)).as_mut() {
                    self.depth_update(state, entry, discard);
                }
            } else if !discard
                && no_draws
                && state.whole == 0
                && self.image == 0
                && self.writer == 0
                && state.color_mask & (1 << self.index) != 0
            {
                let entry = &mut *feo_sd_color(texture.0);
                entry.valid = 1;
                entry.rgba = state.colors[self.index as usize];
            } else {
                feo_sd_invalidate(texture.0);
            }
        }
    }
}

fn combined_store(attachments: &[Attachment]) -> Option<Id> {
    // A sanitized plane of a compressed depth-stencil family must be stored
    // alongside the other plane, or the compressed blocks can become invalid.
    let family = attachments
        .iter()
        .rev()
        .find(|a| a.plane != 0 && a.sanitized != 0)?
        .family;
    (!family.is_null()
        && attachments
            .iter()
            .any(|a| a.plane != 0 && a.family == family && !a.unchanged()))
    .then_some(family)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_sd_finish(
    encoder: Id,
    entries: *mut Attachment,
    count: i32,
    clear: &ClearState,
    no_draws: i32,
) {
    let attachments = unsafe { core::slice::from_raw_parts_mut(entries, count as usize) };
    for a in attachments.iter_mut() {
        if a.state == 0 {
            a.state = 1;
            a.why = 6;
        }
    }
    let combined = combined_store(attachments);
    let stats = unsafe { &feo_sd_stats };
    for a in attachments {
        let discard = a.discard(combined);
        unsafe {
            a.finish(clear, encoder, discard, no_draws != 0);
            *stats.all = (*stats.all).wrapping_add(1);
            if discard {
                *stats.dead = (*stats.dead).wrapping_add(1);
                *stats.bytes = (*stats.bytes).wrapping_add(a.bytes);
                *stats.store = (*stats.store).wrapping_sub(a.bytes);
                if a.unchanged() {
                    *stats.saved = (*stats.saved).wrapping_add(a.bytes);
                }
            }
            feo_sd_dump(a, i32::from(discard));
        }
    }
}

// The contiguous dynamic part of S begins at st_vmask. Its address does
// not change across queue restores. Floats are copied by representation,
// preserving the recorded NaNs and the original viewport origin byte.
#[repr(C)]
struct Dynamic {
    stencil: [[u32; 2]; 3],
    offset: [u32; 3],
    viewports: [[u32; 4]; 16],
    depth: [u32; 2],
    origin: [u8; 16],
    has_viewport: i32,
    clamp: i32,
    patch: i32,
    width: u32,
    swizzle: [[u8; 4]; 16],
    blend: [u32; 4],
    alpha: u32,
    stride: [i64; 2],
    bounds: [u32; 3],
    push: [[u8; 2048]; 2],
    feedback: [Feedback; 4],
    capture: i32,
    discard: i32,
    pools: [i32; 2],
}

#[repr(C)]
struct Feedback {
    index: i32,
    _pad: MaybeUninit<i32>,
    address: u64,
    size: u64,
}

type Apply = unsafe extern "C" fn(*const u8);
#[repr(C)]
struct Replay {
    dynamic: *mut Dynamic,
    bindings: *mut c_void,
    images: *mut [u64; 32],
    restart: *mut [u32; 2],
    ed: *mut u32,
    dss: *mut i32,
    seq: *mut u64,
    push_generation: *mut u64,
    args: *mut u64,
    other: *mut u64,
    scissor: Apply,
    program: Apply,
    state: Apply,
    attr: Apply,
    stream: Apply,
    tex1: Apply,
    dirty: unsafe extern "C" fn(i32),
    dirty_all: unsafe extern "C" fn(),
    raster: unsafe extern "C" fn(),
}
const _: () = {
    assert!(offset_of!(Dynamic, viewports) == 36 && offset_of!(Dynamic, origin) == 300);
    assert!(offset_of!(Dynamic, blend) == 396 && offset_of!(Dynamic, stride) == 416);
    assert!(offset_of!(Dynamic, bounds) == 432 && offset_of!(Dynamic, push) == 444);
    assert!(offset_of!(Dynamic, feedback) == 4544 && offset_of!(Dynamic, pools) == 4648);
    assert!(size_of::<Replay>() == 152 && size_of::<Dynamic>() == 4656);
};
unsafe extern "C" {
    static feo_replay_state: Replay;
    fn feo_replay_handles(record: *const u8, error: i32);
    fn nvn_dpool_base(pool: *const c_void, texture: i32) -> i32;
    fn feo_bind_vertex(
        bindings: *mut c_void,
        first: u32,
        count: i32,
        data: *const [u64; 2],
        batch: i32,
    );
    fn feo_bind_ubo(bindings: *mut c_void, stage: i32, index: i32, address: u64, size: u64);
    fn feo_bind_ssbo(bindings: *mut c_void, stage: i32, index: i32, address: u64, size: u64);
    fn feo_bind_handles(
        bindings: *mut c_void,
        stage: i32,
        first: i32,
        count: i32,
        data: *const u64,
        sampler: i32,
    );
}

#[repr(C)]
struct CompactVertex {
    index: u32,
    size: u32,
    address: u64,
}

#[repr(C)]
struct CompactUniform {
    stage: u16,
    index: u16,
    size: u32,
    address: u64,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn state_bind_vbuf1(a: *const CompactVertex) {
    let b = unsafe { a.read_unaligned() };
    if b.index < 16 {
        unsafe {
            feo_bind_vertex(
                feo_replay_state.bindings,
                b.index,
                1,
                &[b.address, b.size.into()],
                0,
            );
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn state_bind_ubo_small(a: *const CompactUniform) {
    let b = unsafe { a.read_unaligned() };
    unsafe {
        feo_bind_ubo(
            feo_replay_state.bindings,
            b.stage.into(),
            b.index.into(),
            b.address,
            b.size.into(),
        );
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn state_bind_ubo(a: *const Buffer) {
    let b = unsafe { a.read_unaligned() };
    unsafe {
        feo_bind_ubo(
            feo_replay_state.bindings,
            b.stage,
            b.index,
            b.address,
            b.size,
        );
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn state_bind_ssbo(a: *const Buffer) {
    let b = unsafe { a.read_unaligned() };
    unsafe {
        feo_bind_ssbo(
            feo_replay_state.bindings,
            b.stage,
            b.index,
            b.address,
            b.size,
        );
    }
}

impl Replay {
    unsafe fn handles(&self, op: u32, a: *const u8) {
        let [stage, first, n, defer] = unsafe { a.cast::<[i32; 4]>().read_unaligned() };
        if op == 21 && !(0..=32).contains(&n) {
            unsafe {
                feo_replay_handles(a, 1);
            }
            return;
        }
        // Deferred bind records keep mutable inline space for their refresh.
        // Only the recorded handle count is present in short command lists.
        let handles = unsafe { a.add(24).cast::<u64>() };
        if defer != 0 && (1..=32).contains(&n) {
            let source = unsafe { a.add(16).cast::<*const u64>().read_unaligned() };
            if !source.is_null() {
                unsafe {
                    ptr::copy_nonoverlapping(
                        source.cast::<u8>(),
                        handles.cast_mut().cast(),
                        n as usize * 8,
                    );
                }
            }
        }
        if op == 35 {
            if !(0..7).contains(&stage)
                || !(0..=32).contains(&first)
                || !(0..=32 - first).contains(&n)
            {
                unsafe {
                    feo_replay_handles(a, 2);
                }
                return;
            }
            let dst = unsafe {
                &mut (&mut *self.images.add(stage as usize))[first as usize..(first + n) as usize]
            };
            let src = unsafe { core::slice::from_raw_parts(handles, n as usize) };
            if src != dst {
                dst.copy_from_slice(src);
                unsafe {
                    (self.dirty)(stage);
                }
            }
        } else {
            if op == 21 {
                unsafe {
                    feo_replay_handles(a, 0);
                }
            }
            unsafe {
                feo_bind_handles(self.bindings, stage, first, n, handles, i32::from(op == 22));
            }
        }
    }

    unsafe fn push_constants(&self, state: &mut Dynamic, a: *const u8) {
        let [compute, offset] = unsafe { a.cast::<[u16; 2]>().read_unaligned() };
        let n = unsafe { a.add(4).cast::<u32>().read_unaligned() as usize };
        let offset = offset as usize;
        let group = usize::from(compute != 0);
        let Some(dst) = state.push[group].get_mut(offset..offset + n) else {
            return;
        };
        let src = unsafe { core::slice::from_raw_parts(a.add(8), n) };
        if src == dst {
            return;
        }
        dst.copy_from_slice(src);
        unsafe {
            *self.seq = (*self.seq).wrapping_add(1);
            *self.push_generation.add(group) = *self.seq;
            for stage in if group == 1 { 5..6 } else { 0..5 } {
                *self.args.add(stage) = *self.seq;
                *self.other.add(stage) = *self.seq;
            }
        }
    }

    unsafe fn dynamic_op(&self, op: u32, a: *const u8) -> bool {
        const VIEWPORT: u32 = 2;
        const CLIP: u32 = 128;
        const BIAS: u32 = 64;
        const DEPTH_BOUNDS: u32 = 512;
        let s = unsafe { &mut *self.dynamic };
        // Only read the bytes actually recorded. Viewport records and
        // swizzles store the prefix fitting the requested range.
        let dirty = unsafe {
            match op {
                11 | 46 => {
                    let [first, n] = a.cast::<[u32; 2]>().read_unaligned().map(|x| x as usize);
                    if first + n > 16 {
                        return true;
                    }
                    if op == 11 {
                        for (i, slot) in (first..first + n).enumerate() {
                            s.viewports[slot] =
                                a.add(8 + i * 24).cast::<[u32; 4]>().read_unaligned();
                            s.origin[slot] = *a.add(24);
                        }
                        s.has_viewport = 1;
                        VIEWPORT | BIAS | CLIP
                    } else {
                        ptr::copy_nonoverlapping(
                            a.add(8),
                            s.swizzle.as_mut_ptr().add(first).cast(),
                            n * 4,
                        );
                        VIEWPORT
                    }
                }
                13 => {
                    s.depth = a.cast::<[u32; 2]>().read_unaligned();
                    VIEWPORT | BIAS | CLIP
                }
                23 => {
                    let [face, vmask, wmask, reference, which] =
                        a.cast::<[u32; 5]>().read_unaligned();
                    let slot = which.min(2) as usize;
                    for (f, value) in s.stencil[slot].iter_mut().enumerate() {
                        if face & (1 << f) != 0 {
                            *value = [vmask, wmask, reference][slot];
                        }
                    }
                    if which == 2 {
                        1
                    } else {
                        *self.dss = 1;
                        0
                    }
                }
                24 => {
                    s.offset = a.cast::<[u32; 3]>().read_unaligned();
                    BIAS
                }
                29 | 30 => {
                    // Keep the relative IDs in the record. The active queue's
                    // descriptor pool is resolved when replay reaches the draw.
                    let base = nvn_dpool_base(
                        a.cast::<*const c_void>().read_unaligned(),
                        i32::from(op == 29),
                    );
                    let pool = &mut s.pools[(op - 29) as usize];
                    if *pool != base {
                        *pool = base;
                        (self.dirty_all)();
                    }
                    0
                }
                32 => {
                    s.stride[usize::from(a.add(8).cast::<i32>().read_unaligned() != 0)] =
                        a.cast::<i64>().read_unaligned();
                    0
                }
                33 => {
                    s.blend = a.cast::<[u32; 4]>().read_unaligned();
                    256
                }
                40 => {
                    s.clamp = a.cast::<i32>().read_unaligned();
                    CLIP
                }
                43 => {
                    let index = a.cast::<u32>().read_unaligned() as usize;
                    if index < 4 {
                        s.feedback[index] = a.cast::<Feedback>().read_unaligned();
                    }
                    0
                }
                44 => {
                    s.capture = i32::from(matches!(a.cast::<i32>().read_unaligned(), 0 | 3));
                    0
                }
                45 => {
                    s.discard = a.cast::<i32>().read_unaligned();
                    (self.raster)();
                    4 | 8 | DEPTH_BOUNDS
                }
                48 => {
                    *self.restart = a.cast::<[u32; 2]>().read_unaligned();
                    0
                }
                52 => {
                    s.alpha = a.cast::<u32>().read_unaligned();
                    0
                }
                53 => {
                    self.push_constants(s, a);
                    0
                }
                58 => {
                    s.patch = a.cast::<i32>().read_unaligned();
                    0
                }
                59 => {
                    s.width = a.cast::<u32>().read_unaligned();
                    0
                }
                64 => {
                    s.bounds = a.cast::<[u32; 3]>().read_unaligned();
                    DEPTH_BOUNDS
                }
                _ => return false,
            }
        };
        unsafe {
            *self.ed |= dirty;
        }
        true
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn state_op(op: u32, a: *const u8) -> i32 {
    let state = unsafe { &feo_replay_state };
    unsafe {
        match op {
            12 => (state.scissor)(a),
            14 => (state.program)(a),
            15 => (state.state)(a),
            16 => (state.attr)(a),
            17 => (state.stream)(a),
            18 => {
                let [first, n] = a.cast::<[i32; 2]>().read_unaligned();
                feo_bind_vertex(state.bindings, first as u32, n, a.add(8).cast(), 1);
            }
            19 => state_bind_ubo(a.cast()),
            20 => state_bind_ssbo(a.cast()),
            21 | 22 | 35 => state.handles(op, a),
            47 => (state.tex1)(a),
            49 => state_bind_ubo_small(a.cast()),
            50 => state_bind_vbuf1(a.cast()),
            _ => return i32::from(state.dynamic_op(op, a)),
        }
    }
    1
}

// Lookahead begins immediately after the current replay command. Keep the
// pinned budget, continuation through submitted handles and indirect stop.
#[repr(C)]
struct Header {
    op: u32,
    size: u32,
}

#[repr(C)]
struct Command {
    address: *const u8,
    header: Header,
}

#[repr(C)]
#[derive(Default)]
struct Cursor {
    next: *const u8,
    returns: [*const u8; 8],
    depth: i32,
    handle: i32,
    bad: i32,
    pass_multi: i32,
}

unsafe extern "C" {
    fn feo_op_select(
        cursor: *mut Cursor,
        handles: *const u64,
        count: i32,
        budget: *mut i32,
        mode: u32,
    ) -> Command;
    fn feo_op_next(cursor: *mut Cursor, handles: *const u64, count: i32) -> Command;
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn dispatch_apply_f(
        count: usize,
        queue: Id,
        context: Id,
        work: unsafe extern "C" fn(Id, usize),
    );
    fn feo_pf_program(p: *const c_void, zero: *mut i32) -> i32;
    fn feo_pf_key(p: *const c_void, i: u32, key: *mut u8);
    fn feo_pf_stage(key: Id) -> i32;
    fn feo_pf_hybrid() -> i32;
    fn feo_pf_load(key: Id, stage: i32, zero: i32, generation: u32, hybrid: i32) -> Id;
    fn feo_pf_publish(key: Id, shader: Id);
    fn feo_pf_stats(got: u32, count: usize, duration: u64);
}

// Shader-map entries are lower-case hex, and a library can have two cache
// entries when its stage consumes the device's zero-depth setting.
fn shader_key(digest: [u8; 8]) -> [u8; 21] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut name = [0; 21];
    for (pair, b) in name[..16].as_chunks_mut::<2>().0.iter_mut().zip(digest) {
        pair[0] = HEX[(b >> 4) as usize];
        pair[1] = HEX[(b & 15) as usize];
    }
    name
}

unsafe fn retained_string(name: &[u8; 21]) -> Owned {
    // The final byte is always zero.
    let key = unsafe { CStr::from_ptr(name.as_ptr().cast()) };
    unsafe { Owned(objc_retain(crate::metal_library::string(key))) }
}

struct LibraryJob {
    name: Owned,
    key: Option<Owned>,
    stage: i32,
    zero: i32,
    loaded: Owned,
}

impl LibraryJob {
    fn cache_key(&self) -> Id {
        self.key.as_ref().unwrap_or(&self.name).0
    }
}

struct Work {
    jobs: *mut LibraryJob,
    generation: u32,
    hybrid: i32,
}

// dispatch_apply_f invokes exactly one worker per index and joins before
// returning. Each worker owns one result slot. Only immutable NSStrings
// cross threads, and the submit thread alone mutates the shader dictionary.
unsafe extern "C" fn load_library(context: Id, index: usize) {
    unsafe {
        let work = &*context.cast::<Work>();
        let job = &mut *work.jobs.add(index);
        job.loaded = Owned(feo_pf_load(
            job.name.0,
            job.stage,
            job.zero,
            work.generation,
            work.hybrid,
        ));
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_prefetch(
    next: *const u8,
    handles: *const u64,
    count: i32,
    cache: Id,
    generation: u32,
) {
    const CLOCK_UPTIME_RAW: u32 = 8;
    let mut cursor = Cursor {
        next,
        ..Cursor::default()
    };
    let mut budget = 200_000;
    let mut jobs = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    while budget > 0 {
        let command = unsafe { feo_op_select(&mut cursor, handles, count, &mut budget, 0) };
        if command.address.is_null() {
            break;
        }
        let p = unsafe {
            command
                .address
                .add(8)
                .cast::<*const c_void>()
                .read_unaligned()
        };
        let mut zero = 0;
        let n = unsafe { feo_pf_program(p, &mut zero) };
        for i in 0..n {
            let mut digest = [0u8; 8];
            unsafe {
                feo_pf_key(p, i as u32, digest.as_mut_ptr());
            }
            let mut bytes = shader_key(digest);
            let stage = unsafe { feo_pf_stage(retained_string(&bytes).0) };
            if stage < 0 {
                continue;
            }
            let depth = zero != 0 && matches!(stage, 0 | 2 | 4);
            if !seen.insert((digest, depth)) {
                continue;
            }
            bytes[16..18].copy_from_slice(b"_b");
            let name = unsafe { retained_string(&bytes) };
            let key = depth.then(|| {
                bytes[18..20].copy_from_slice(b"#z");
                unsafe { retained_string(&bytes) }
            });
            let job = LibraryJob {
                name,
                key,
                stage,
                zero,
                loaded: Owned(ptr::null_mut()),
            };
            if unsafe { send!(cache,c"objectForKey:",Id=>job.cache_key();Id) }.is_null() {
                jobs.push(job);
            }
        }
    }
    // One library loads just as quickly on demand.
    if jobs.len() < 2 {
        return;
    }
    unsafe {
        let start = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
        let mut work = Work {
            jobs: jobs.as_mut_ptr(),
            generation,
            hybrid: feo_pf_hybrid(),
        };
        dispatch_apply_f(
            jobs.len(),
            ptr::null_mut(),
            (&raw mut work).cast(),
            load_library,
        );
        let mut got = 0;
        for job in &jobs {
            if !job.loaded.0.is_null() {
                feo_pf_publish(job.cache_key(), job.loaded.0);
                got += 1;
            }
        }
        feo_pf_stats(
            got,
            jobs.len(),
            clock_gettime_nsec_np(CLOCK_UPTIME_RAW).wrapping_sub(start),
        );
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Formats {
    colors: [u32; 8],
    depth: u32,
    stencil: u32,
    samples: u32,
}

#[repr(C)]
struct Prediction {
    next: *const u8,
    handles: *const u64,
    count: i32,
    has_targets: i32,
    targets: *const Targets,
    formats: Formats,
    omit: u32,
}

// pso_key_fill clears the complete key, including its padding. The shader
// cache retains the borrowed objects until after this submission.
#[repr(C)]
struct Candidate {
    key: [u64; 53],
    vertex: Id,
    fragment: Id,
}

const _: () = {
    assert!(size_of::<Cursor>() == 88 && size_of::<Command>() == 16);
    assert!(size_of::<Prediction>() == 80 && size_of::<Formats>() == 44);
    assert!(size_of::<Candidate>() == 440 && offset_of!(Candidate, vertex) == 424);
};

unsafe extern "C" {
    fn feo_predict_format(rt: *const Targets, index: i32, samples: *mut u32) -> u32;
    fn feo_predict_program() -> Id;
    fn feo_predict_omit(rt: *const Targets, program: Id, old: u8) -> u8;
    fn feo_predict_key(program: Id, formats: &Formats, color: i32, out: *mut Candidate) -> i32;
    fn feo_predict_budget() -> Id;
    fn feo_predict_submit(candidate: &Candidate, hybrid: i32, guess: i32, budget: Id) -> i32;
}

struct PredictedTargets<'a> {
    rt: &'a Targets,
    formats: Formats,
    all: [u32; 8],
    duplicate: bool,
    omit: u8,
    known: bool,
}

impl<'a> PredictedTargets<'a> {
    unsafe fn current(p: &'a Prediction) -> Self {
        let rt = unsafe { &*p.targets };
        let duplicate = p.has_targets != 0
            && rt.count > 1
            && unsafe { feo_predict_omit(rt, ptr::null_mut(), 0) } != 0;
        let mut all = p.formats.colors;
        if duplicate {
            for (index, slot) in all.iter_mut().enumerate().take(rt.count()) {
                let fmt = unsafe { feo_predict_format(rt, index as i32, ptr::null_mut()) };
                if fmt != 0 && fmt != u32::MAX {
                    *slot = fmt;
                }
            }
        }
        Self {
            rt,
            formats: p.formats,
            all,
            duplicate,
            omit: p.omit as u8,
            known: true,
        }
    }

    unsafe fn changed(rt: &'a Targets) -> Self {
        const STENCIL: u32 = 253;
        const DEPTH_STENCIL: u32 = 260;
        let mut formats = Formats {
            samples: 1,
            ..Formats::default()
        };
        let mut all = [0; 8];
        let mut known = true;
        let omit = unsafe { feo_predict_omit(rt, ptr::null_mut(), 0) };
        // Only inspect textures already made. An eager upload of a future
        // target can close the encoder requesting this prediction.
        for (i, slot) in all.iter_mut().enumerate().take(rt.count()) {
            let fmt = unsafe { feo_predict_format(rt, i as i32, &mut formats.samples) };
            if fmt == u32::MAX {
                known = false;
                break;
            }
            *slot = fmt;
            if omit & (1 << i) == 0 {
                formats.colors[i] = fmt;
            }
        }
        let depth = unsafe { feo_predict_format(rt, 8, &mut formats.samples) };
        if depth == u32::MAX {
            known = false;
        } else {
            if depth != STENCIL {
                formats.depth = depth;
            }
            if matches!(depth, STENCIL | DEPTH_STENCIL) {
                formats.stencil = depth;
            }
        }
        Self {
            rt,
            formats,
            all,
            duplicate: rt.count > 1 && omit != 0,
            omit,
            known,
        }
    }

    unsafe fn draw(&mut self, program: Id) -> Formats {
        let mut result = self.formats;
        if self.duplicate {
            self.omit = unsafe { feo_predict_omit(self.rt, program, self.omit) };
            result.colors = core::array::from_fn(|i| {
                if self.omit & (1 << i) == 0 {
                    self.all[i]
                } else {
                    0
                }
            });
        }
        result
    }
}

struct Candidates<'a> {
    entries: &'a mut [Candidate],
    len: usize,
}

impl Candidates<'_> {
    fn add(&mut self, key: Candidate) {
        if self.len < self.entries.len()
            && !self.entries[..self.len].iter().any(|q| q.key == key.key)
        {
            self.entries[self.len] = key;
            self.len += 1;
        }
    }

    fn keys(&self) -> &[Candidate] {
        &self.entries[..self.len]
    }
}

// The exact attachment set comes first. Omitted depth and stencil are
// guesses, only for combinations that actually differ from the full key.
fn variants(f: Formats) -> impl Iterator<Item = Formats> {
    [
        Some(f),
        (f.depth != 0 || f.stencil != 0).then_some(Formats {
            depth: 0,
            stencil: 0,
            ..f
        }),
        (f.depth != 0 && f.stencil != 0).then_some(Formats { depth: 0, ..f }),
        (f.depth != 0 && f.stencil != 0).then_some(Formats { stencil: 0, ..f }),
    ]
    .into_iter()
    .flatten()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_predict(
    p: &Prediction,
    queues: *mut Candidate,
    admitted: &mut i32,
) -> i32 {
    const LIMIT: usize = 160;
    let (primary, guesses) =
        unsafe { core::slice::from_raw_parts_mut(queues, 2 * LIMIT) }.split_at_mut(LIMIT);
    let mut primary = Candidates {
        entries: primary,
        len: 0,
    };
    let mut guesses = Candidates {
        entries: guesses,
        len: 0,
    };
    let mut targets = unsafe { PredictedTargets::current(p) };
    let mut cursor = Cursor {
        next: p.next,
        ..Cursor::default()
    };
    let mut draws = 0;
    for _ in 0..200_000 {
        if primary.len == LIMIT {
            break;
        }
        let command = unsafe { feo_op_next(&mut cursor, p.handles, p.count) };
        if command.address.is_null() {
            break;
        }
        let payload = unsafe { command.address.add(8) };
        match command.header.op {
            8 => targets = unsafe { PredictedTargets::changed(&*payload.cast::<Targets>()) },
            9 | 10 => {}
            25 | 26 => {
                if !targets.known || unsafe { (*feo_replay_state.dynamic).discard } != 0 {
                    continue;
                }
                draws += 1;
                let program = unsafe { feo_predict_program() };
                if program.is_null() {
                    continue;
                }
                let f = unsafe { targets.draw(program) };
                let color = i32::from(f.colors.iter().any(|&c| c != 0));
                for (i, fmt) in variants(f).enumerate() {
                    let mut key = MaybeUninit::<Candidate>::uninit();
                    if unsafe { feo_predict_key(program, &fmt, color, key.as_mut_ptr()) } != 0 {
                        let list = if i == 0 { &mut primary } else { &mut guesses };
                        list.add(unsafe { key.assume_init() });
                    }
                }
            }
            op => unsafe {
                state_op(op, payload);
            },
        }
    }
    // Direct demand is never throttled by a speculative build. A queued
    // lookup also consumes one speculative slot even before it compiles.
    let hybrid = unsafe { feo_pf_hybrid() };
    let budget = Owned(unsafe { feo_predict_budget() });
    for key in primary.keys() {
        unsafe {
            feo_predict_submit(key, hybrid, 0, budget.0);
        }
    }
    let mut looked = 0;
    *admitted = 0;
    for key in guesses.keys() {
        if *admitted + looked >= 2 {
            break;
        }
        match unsafe { feo_predict_submit(key, hybrid, 1, budget.0) } {
            2 => looked += 1,
            n => *admitted += n,
        }
    }
    draws
}

// Prediction base lookups have a separate pool. Keep one serial queue per
// performance core, capped at four so compilation leaves room for rendering.
// Both the handles and round-robin position survive host device resets.
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};
use std::sync::OnceLock;

struct LookupQueues {
    handles: [usize; 4],
    count: u32,
    next: AtomicU32,
}

#[unsafe(link_section = "__DATA,__dm_keep")]
static LOOKUP_QUEUES: OnceLock<LookupQueues> = OnceLock::new();

#[repr(C)]
struct LookupStats {
    started: *const AtomicU64,
    done: *const AtomicU64,
    found: *const AtomicU64,
    ns: *const AtomicU64,
    admit: *const AtomicU64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct StorageMask {
    vertex: u32,
    fragment: u32,
}

struct Lookup {
    key: [u64; 53],
    full: Owned,
    pull: Owned,
    off: u64,
    pull_off: u64,
    mask: StorageMask,
    spec: i32,
    budget: Owned,
}

unsafe extern "C" {
    static feo_bg_stats: LookupStats;
    fn sysctlbyname(
        name: *const c_char,
        value: Id,
        length: *mut usize,
        new: Id,
        size: usize,
    ) -> i32;
    fn dispatch_queue_attr_make_with_qos_class(attr: Id, qos: u32, priority: i32) -> Id;
    fn dispatch_queue_create(label: *const c_char, attr: Id) -> Id;
    fn dispatch_async_f(queue: Id, context: Id, work: unsafe extern "C" fn(Id));
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    fn feo_bg_build(descriptor: Id, off: u64, mask: StorageMask, error: *mut Id) -> Id;
    fn feo_bg_pull(descriptor: Id, off: u64, mask: StorageMask);
    fn feo_bg_admit(key: *const [u64; 53], descriptor: Id, spec: i32, budget: Id) -> i32;
}

impl LookupQueues {
    fn create() -> Self {
        let mut cores = 0i32;
        let mut size = size_of::<i32>();
        let status = unsafe {
            sysctlbyname(
                c"hw.perflevel0.physicalcpu".as_ptr(),
                (&raw mut cores).cast(),
                &mut size,
                ptr::null_mut(),
                0,
            )
        };
        let count = if status == 0 {
            cores.clamp(2, 4) as u32
        } else {
            2
        };
        let mut handles = [0; 4];
        for handle in &mut handles[..count as usize] {
            unsafe {
                let attr = dispatch_queue_attr_make_with_qos_class(ptr::null_mut(), 0x19, 0);
                *handle = dispatch_queue_create(c"dm.nvn.pso-look".as_ptr(), attr) as usize;
            }
        }
        Self {
            handles,
            count,
            next: AtomicU32::new(0),
        }
    }

    fn take(&self) -> Id {
        self.handles[(self.next.fetch_add(1, SeqCst) % self.count) as usize] as Id
    }
}

unsafe extern "C" fn lookup_base(context: Id) {
    // The worker owns its captured descriptors and budget, exactly once.
    let job = unsafe { Box::from_raw(context.cast::<Lookup>()) };
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let stats = &feo_bg_stats;
        let start = clock_gettime_nsec_np(8);
        let mut error = ptr::null_mut();
        let mut pipeline = Owned(feo_bg_build(job.full.0, job.off, job.mask, &mut error));
        if pipeline.0.is_null() && !job.pull.0.is_null() {
            pipeline = Owned(feo_bg_build(job.pull.0, job.pull_off, job.mask, &mut error));
            if pipeline.0.is_null() {
                feo_bg_pull(job.pull.0, job.pull_off, job.mask);
            }
        }
        if !pipeline.0.is_null() {
            (*stats.found).fetch_add(1, SeqCst);
        } else if feo_bg_admit(&job.key, job.full.0, job.spec, job.budget.0) != 0 {
            (*stats.admit).fetch_add(1, SeqCst);
        }
        (*stats.ns).fetch_add(clock_gettime_nsec_np(8).wrapping_sub(start), SeqCst);
        (*stats.done).fetch_add(1, SeqCst);
        drop(pipeline);
        objc_autoreleasePoolPop(pool);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pso_bg_look(
    key: &[u64; 53],
    full: Id,
    pull: Id,
    off: u64,
    pull_off: u64,
    mask: StorageMask,
    spec: i32,
    budget: Id,
) {
    unsafe {
        (*feo_bg_stats.started).fetch_add(1, SeqCst);
        let queue = LOOKUP_QUEUES.get_or_init(LookupQueues::create).take();
        let job = Box::new(Lookup {
            key: *key,
            full: Owned(objc_retain(full)),
            pull: Owned(objc_retain(pull)),
            off,
            pull_off,
            mask,
            spec,
            budget: Owned(objc_retain(budget)),
        });
        dispatch_async_f(queue, Box::into_raw(job).cast(), lookup_base);
    }
}
