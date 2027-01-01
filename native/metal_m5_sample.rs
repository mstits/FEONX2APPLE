// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Texture, sampler and image slots in a full argument-buffer encode.
//! All handles borrow their registration or submission arena under the
//! renderer's registration lock. Passes inspecting resources use exactly
//! the same chosen objects as the normal fast path.
use super::{
    resources::{contents, resource_id, root},
    *,
};
use std::{
    mem::MaybeUninit,
    ptr,
    sync::atomic::{AtomicI32, AtomicU32, Ordering::Relaxed},
};

const SAMP: u8 = 2;
const TEX: u8 = 3;
const IMG: u8 = 4;
const TBUF: u8 = 5;
const SAMPT: u8 = 11;
const TEXU: u8 = 13;
const SAMPU: u8 = 14;
const SAMPI: u8 = 15;
const TEXD: u8 = 17;
const SAMPD: u8 = 18;
const TEXA: u8 = 19;
const SAMPA: u8 = 20;
const TEXP: u8 = 22;
const SAMPP: u8 = 23;
const TEXH: u8 = 24;
const SAMPH: u8 = 25;
const IMGU: u8 = 30;
const TBUFU: u8 = 31;
const IMGP: u8 = 43;
const QUERY: u8 = 44;
const IMGQ: u8 = 45;
const META: u8 = 47;
const BUFFER: u8 = 9;

#[repr(C)]
#[derive(Default)]
struct Binding {
    kind: u8,
    rw: u8,
    tt: u8,
    pf: u8,
    reg: u16,
    aid: u16,
    off: u16,
    n: u16,
    soff: u16,
    sreg: u8,
    f1d: u8,
    atom: u8,
    fixw: u16,
    bw: u8,
    raw: u8,
    tbx: u16,
    sbx: u8,
    read: u8,
    ptex: u8,
}

#[repr(C)]
struct Registration {
    ok: i32,
    reserved: MaybeUninit<[u8; 88]>,
    target: i32,
    format: i32,
    flags: i32,
    samples: i32,
    width: u32,
    height: u32,
    desc: MaybeUninit<[u8; 20]>,
    bytes: u64,
    layer: u64,
    layout: MaybeUninit<[u8; 24]>,
    mem: Id,
    storage: MaybeUninit<[u8; 24]>,
    serial: u64,
    tail: MaybeUninit<[u8; 384]>,
}
#[repr(C)]
struct Views {
    key: *const c_char,
    logged: *mut u64,
    bindings: *const Binding,
    textures: *const u64,
    samplers: *const u64,
    normal: *const u64,
    border: *const u64,
    both: *const u64,
    normal_view: *const Id,
    border_view: *const Id,
    both_view: *const Id,
    factor: *const [f32; 4],
    zero_tex: *const u64,
    zero_image: *const u64,
    zero_buffer: *const u64,
    registry: *const Registration,
    rect: *const AtomicI32,
    reported: *const AtomicI32,
    pass: u64,
    count: i32,
    nb: i32,
    tex_base: i32,
    sampler_base: i32,
    check: i32,
    watch: i32,
    feedback: i32,
}
#[repr(C)]
struct Slots {
    slots: *mut u64,
    cache: Id,
    bias: *mut u32,
    mask: *mut u32,
    border: *mut [f32; 4],
    classes: *const u8,
    addresses: *mut u64,
    lengths: *mut u64,
    count: *mut i32,
    overflow: *mut i32,
    log: i32,
    rect: i32,
    has_border: i32,
}
#[repr(C)]
struct Allocation {
    offset: usize,
    cpu: *mut u8,
    gpu: u64,
}

const _: () = {
    assert!(size_of::<Registration>() == 600);
    assert!(std::mem::offset_of!(Registration, mem) == 176);
    assert!(size_of::<Binding>() == 28);
    assert!(size_of::<Views>() == 184);
    assert!(size_of::<Slots>() == 96);
};

unsafe extern "C" {
    fn feo_m5_pass(fmt: *const c_char, ...);
    fn abort() -> !;
}
unsafe extern "C-unwind" {
    fn feo_m5_verify(obj: Id, key: *const c_char, reg: i32);
    fn feo_m5_zero_id() -> i32;
    fn feo_m5_c2(stage: i32, off: u32) -> u64;
    fn feo_m5_bound(stage: i32, reg: i32, image: i32) -> u64;
    fn feo_m5_local(rc: Id, stage: i32, reg: i32, off: i32) -> u32;
    fn feo_m5_combined(rc: Id, stage: i32, b: &Binding) -> u32;
    fn feo_m5_pushed(stage: i32, off: i32) -> u32;
    fn feo_m5_sid(rc: Id, stage: i32, b: &Binding, k: i32) -> i32;
    fn feo_m5_sample_tid(sh: Id, stage: i32, b: &Binding) -> i32;
    fn feo_m5_known(sid: i32) -> i32;
    fn feo_m5_sample_state(sid: i32) -> Id;
    fn feo_m5_state_rid(sid: i32) -> u64;
    fn feo_m5_missing_state() -> Id;
    fn feo_m5_rect(tid: i32) -> i32;
    fn feo_m5_rect_view(sid: i32, border: i32, rid: *mut u64) -> Id;
    fn feo_m5_filtered(tid: i32) -> i32;
    fn feo_m5_lone(sh: Id, stage: i32, sid: i32);
    fn feo_m5_texture(tid: i32, obj: *mut Id, tt: *mut u8, pf: *mut u32) -> u64;
    fn feo_m5_valid_view(tid: i32, t: Id) -> i32;
    fn feo_m5_rows(
        tid: i32,
        t: Id,
        b: &Binding,
        k: i32,
        bias: *mut u32,
        rid: *mut u64,
        tt: *mut u8,
        pf: *mut u32,
    ) -> Id;
    fn feo_m5_fit(tid: i32, t: Id, tt: i32, pf: i32, rid: *mut u64) -> Id;
    fn feo_m5_pixel_class(pf: u32) -> i32;
    fn feo_m5_mismatch(sh: Id, stage: i32, reg: i32, tid: i32, t: Id, tt: i32, why: *const c_char);
    fn feo_m5_missing_resource(kind: i32, tt: i32, pf: i32) -> Id;
    fn feo_m5_copy_view(tid: i32, t: Id, rid: *mut u64) -> Id;
    fn feo_m5_feedback(stage: i32, tid: i32, b: &Binding, t: Id, image: i32, rid: *mut u64) -> Id;
    fn feo_m5_image_view(tid: i32, b: &Binding, rid: *mut u64, real: *mut i32, tt: *mut u8) -> Id;
    fn feo_m5_supports_atomic(t: Id, b: &Binding) -> i32;
    fn feo_m5_write_range(addr: u64, len: u64);
    fn feo_m5_sample_pool(sampler: i32, tt: i32, pf: i32, base: i32, out: *mut Id) -> u64;
    fn feo_m5_feedback_pool(b: &Binding) -> Id;
    fn feo_m5_query_table(base: i32) -> Id;
    fn feo_m5_query_row(tid: i32, out: *mut u32);
    fn feo_m5_resource_table(stage: i32, b: &Binding, out: *mut Id) -> u64;
    fn feo_m5_row_take(n: usize, out: *mut Id) -> Allocation;
    fn feo_m5_record_tex(t: Id, reg: i32, tid: i32, serial: u64, image: i32);
    fn feo_m5_record_sampler(stage: i32, reg: i32, sid: i32, log: i32, real: i32);
    fn feo_m5_dumping() -> i32;
    fn feo_m5_lead(tid: i32, t: Id) -> u32;
    fn feo_m5_block_bytes(tid: i32) -> i32;
}

fn texture_id(handle: u64) -> i32 {
    if handle == 0 {
        return -1;
    }
    let tid = (handle & 0xfffff) as i32;
    if tid == 0 {
        unsafe { feo_m5_zero_id() }
    } else {
        tid
    }
}
fn sampler_id(handle: u64) -> i32 {
    if handle != 0 && handle >> 20 == 0 {
        -1
    } else {
        (handle >> 20) as i32
    }
}
fn resolve(value: u64, tex: i32, samp: i32) -> u64 {
    let word = value as u32;
    let tid = u64::from(word & 0xfffff);
    let sid = u64::from(word >> 20);
    let t = if tid == 0 {
        0
    } else {
        tid.wrapping_add(tex as u64).min(0xfffff)
    };
    let s = if sid == 0 {
        0
    } else {
        sid.wrapping_add(samp as u64) << 20
    };
    t | s
}
fn tex_type(t: Id) -> usize {
    send!(t,c"textureType";usize)
}
fn format(t: Id) -> usize {
    send!(t,c"pixelFormat";usize)
}
fn address(b: Id) -> u64 {
    send!(b,c"gpuAddress";u64)
}
fn real_name(ok: bool) -> *const c_char {
    if ok {
        c"real".as_ptr()
    } else {
        c"dummy".as_ptr()
    }
}
fn kind_name(sampler: bool) -> *const c_char {
    if sampler {
        c"sampler".as_ptr()
    } else {
        c"texture".as_ptr()
    }
}
fn dimensions(t: Id) -> (usize, usize, usize, usize, usize, usize, usize) {
    let parent = send!(t,c"parentTexture";Id);
    let level = if parent.is_null() {
        0
    } else {
        send!(t,c"parentRelativeLevel";usize)
    };
    let slice = if parent.is_null() {
        0
    } else {
        send!(t,c"parentRelativeSlice";usize)
    };
    (
        send!(t,c"width";usize),
        send!(t,c"height";usize),
        send!(t,c"depth";usize),
        level,
        send!(t,c"mipmapLevelCount";usize),
        slice,
        send!(t,c"arrayLength";usize),
    )
}
#[derive(Default)]
struct Texture {
    object: Id,
    rid: u64,
    ty: u8,
    pixel: u32,
}
impl Texture {
    fn get(tid: i32, want_pixel: bool) -> Self {
        let mut t = Self::default();
        if tid >= 0 {
            t.rid = unsafe {
                feo_m5_texture(
                    tid,
                    &mut t.object,
                    &mut t.ty,
                    if want_pixel { &mut t.pixel } else { null_mut() },
                )
            };
        }
        t
    }
    fn validate(&mut self, tid: i32) {
        if !self.object.is_null() && unsafe { feo_m5_valid_view(tid, self.object) } == 0 {
            self.object = null_mut();
            self.rid = 0;
        }
    }
    fn copy(&mut self, tid: i32) {
        self.object = unsafe { feo_m5_copy_view(tid, self.object, &mut self.rid) };
    }
}

struct Encoder<'a> {
    shader: Id,
    stage: i32,
    b: &'a Binding,
    io: &'a Slots,
    v: &'a Views,
}
impl Encoder<'_> {
    fn reg(&self) -> i32 {
        i32::from(self.b.reg)
    }
    fn registration(&self, tid: i32) -> Option<&Registration> {
        ((0..self.v.count).contains(&tid)).then(|| unsafe { &*self.v.registry.add(tid as usize) })
    }
    fn serial(&self, tid: i32) -> u64 {
        self.registration(tid).map_or(0, |t| t.serial)
    }
    fn store(&self, k: usize, rid: u64, obj: Id) {
        unsafe {
            *self.io.slots.add(self.b.aid as usize + k) = rid;
        }
        self.check(obj);
    }
    fn check(&self, obj: Id) {
        if self.v.check != 0 {
            unsafe { feo_m5_verify(obj, self.v.key, self.reg()) };
        }
    }
    fn dummy_index(&self) -> usize {
        (self.b.tt as usize % 10) * 4 + (self.b.pf as usize & 3)
    }
    fn dummy(&self, kind: i32) -> Texture {
        let b = self.b;
        let object = unsafe { feo_m5_missing_resource(kind, i32::from(b.tt), i32::from(b.pf)) };
        let rid = match kind {
            0 => unsafe { *self.v.zero_tex.add(self.dummy_index()) },
            1 => unsafe { *self.v.zero_image.add(self.dummy_index()) },
            2 => unsafe { *self.v.zero_buffer.add(b.pf as usize & 3) },
            _ => resource_id(object),
        };
        Texture {
            object,
            rid,
            ty: b.tt,
            pixel: 0,
        }
    }
    fn uniform_tid(&self, h: u32) -> i32 {
        let id = h & 0xfffff;
        if id != 0 {
            (id as i32).wrapping_add(self.v.tex_base)
        } else {
            texture_id(u64::from(h))
        }
    }
    fn local(&self, b: &Binding, k: usize) -> i32 {
        let h = unsafe {
            feo_m5_local(
                self.io.cache,
                self.stage,
                b.reg.into(),
                i32::from(b.off) + 8 * k as i32,
            )
        };
        self.uniform_tid(h)
    }
    fn bound(&self) -> i32 {
        match self.b.kind {
            TEXU | TBUFU => {
                self.uniform_tid(unsafe { feo_m5_combined(self.io.cache, self.stage, self.b) })
            }
            IMGU => self.local(self.b, 0),
            IMGQ => self.uniform_tid(unsafe { feo_m5_pushed(self.stage, self.b.off.into()) }),
            _ => texture_id(unsafe {
                feo_m5_bound(self.stage, self.reg(), i32::from(self.b.kind == IMG))
            }),
        }
    }
    fn handle(&self, k: usize, sampler: bool) -> u64 {
        if k >= if sampler { 128 } else { 256 } {
            return 0;
        }
        let values = if sampler {
            self.v.samplers
        } else {
            self.v.textures
        };
        let h = unsafe { *values.add(k) };
        resolve(h, self.v.tex_base, self.v.sampler_base)
    }
    fn c2(&self, k: usize) -> u64 {
        unsafe { feo_m5_c2(self.stage, u32::from(self.b.off) + 8 * k as u32) }
    }
    fn bias(&self, k: usize, lead: u32) {
        if !self.io.bias.is_null() {
            unsafe {
                *self.io.bias.add(self.b.tbx as usize - 1 + k) = lead;
            }
        }
    }
    fn bind_buffer(&self, t: &mut Texture, tid: i32, k: usize) {
        if self.b.tbx == 0 {
            t.copy(tid);
        } else if !self.io.bias.is_null() {
            self.bias(k, unsafe { feo_m5_lead(tid, t.object) });
        }
    }

    fn rows(&self, t: &mut Texture, tid: i32, k: usize, single: bool) {
        if t.object.is_null()
            || t.ty != BUFFER
            || self.b.tt != 2
            || (self.b.f1d == 0 && !(single && self.b.kind == TEXU))
        {
            return;
        }
        let mut rid = 0;
        let obj = unsafe {
            feo_m5_rows(
                tid,
                t.object,
                self.b,
                k as i32,
                self.io.bias,
                &mut rid,
                &mut t.ty,
                if single { &mut t.pixel } else { null_mut() },
            )
        };
        if !obj.is_null() {
            t.object = obj;
            t.rid = rid;
        }
    }
    fn feedback(&self, t: &mut Texture, tid: i32, image: bool) -> bool {
        if self.v.feedback == 0 {
            return false;
        }
        let obj = unsafe {
            feo_m5_feedback(
                self.stage,
                tid,
                self.b,
                t.object,
                i32::from(image),
                &mut t.rid,
            )
        };
        if obj.is_null() {
            return false;
        }
        t.object = obj;
        t.ty = tex_type(obj) as u8;
        if !image {
            t.pixel = format(obj) as u32;
        }
        true
    }

    // Uniform, c2 and dynamic arrays share view validation and row
    // conversion. Only the dynamic buffer table uses typed zero buffers.
    fn texture_array(&self) {
        let b = self.b;
        let mut real = 0u64;
        for k in 0..usize::from(b.n) {
            let tid = match b.kind {
                TEXU => {
                    let id = self.local(b, k);
                    if self.registration(id).is_some_and(|r| r.ok != 0) {
                        id
                    } else {
                        -1
                    }
                }
                TEXD if k < 128 => {
                    let idx = if unsafe { *self.v.textures.add(k) } == 0 {
                        128 + k
                    } else {
                        k
                    };
                    texture_id(self.handle(idx, false))
                }
                TEXD => -1,
                _ => texture_id(self.c2(k)),
            };
            let mut tex = Texture::get(tid, false);
            let found = !tex.object.is_null();
            tex.validate(tid);
            if b.kind == TEXD && b.tt == BUFFER {
                if tex.object.is_null() || tex.ty != BUFFER {
                    tex = self.dummy(2);
                } else {
                    self.bind_buffer(&mut tex, tid, k);
                }
            } else {
                self.rows(&mut tex, tid, k, false);
                if !tex.object.is_null() && tex.ty != b.tt {
                    tex.object =
                        unsafe { feo_m5_fit(tid, tex.object, b.tt.into(), -1, &mut tex.rid) };
                }
                if tex.object.is_null() {
                    tex = self.dummy(0);
                } else if b.kind != TEXD && (k < 64 || b.kind == TEXU) {
                    real |= 1u64.wrapping_shl(k as u32);
                }
            }
            if self.io.log != 0 && tid >= 0 {
                let name = match b.kind {
                    TEXD => c"texd",
                    TEXU => c"texu",
                    _ => c"texa",
                };
                unsafe {
                    feo_m5_pass(
                        c"B %llu st%d %s [%d] tid=%d %s".as_ptr(),
                        self.v.pass,
                        self.stage,
                        name.as_ptr(),
                        k as i32,
                        tid,
                        real_name(found),
                    )
                };
            }
            if b.kind == TEXD {
                if found
                    && tex.rid != 0
                    && tex.rid != unsafe { *self.v.zero_buffer.add(b.pf as usize & 3) }
                    && tex.rid != unsafe { *self.v.zero_tex.add(self.dummy_index()) }
                {
                    real |= 1u64.wrapping_shl(k as u32);
                }
            } else if b.tt == BUFFER {
                if b.kind == TEXU {
                    tex.copy(tid);
                } else {
                    self.bind_buffer(&mut tex, tid, k);
                }
            }
            self.store(k, tex.rid, tex.object);
        }
        self.log_array(real);
    }
    fn first(&self, bit: u64) -> bool {
        let old = unsafe { *self.v.logged };
        if old & bit != 0 {
            return false;
        }
        unsafe { *self.v.logged = old | bit };
        true
    }
    fn log_array(&self, real: u64) {
        static COUNTS: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];
        let (bit, index) = match self.b.kind {
            TEXD => (1, 0),
            TEXU => (4, 1),
            _ => (8, 2),
        };
        if !self.first(bit) || COUNTS[index].fetch_add(1, Relaxed) >= 32 {
            return;
        }
        let n = i32::from(self.b.n);
        unsafe {
            match self.b.kind {
                TEXD=>dm_log(c"[dm] [nvn-mtl] shader %s (stage %d): dynamic texture handles, slots %#llx of its %d-entry array hold %s".as_ptr(),self.v.key,self.stage,real,n,if self.b.tt==BUFFER {c"buffer textures".as_ptr()}else{c"textures".as_ptr()}),
                TEXU=>dm_log(c"[dm] [nvn-mtl] shader %s (stage %d): an array of %d handles in uniform slot %d, elements %#llx hold textures".as_ptr(),self.v.key,self.stage,n,self.reg(),real),
                _=>dm_log(c"[dm] [nvn-mtl] shader %s (stage %d): an array of %d driver-table handles from c2 byte %#x, elements %#llx hold textures".as_ptr(),self.v.key,self.stage,n,u32::from(self.b.off),real),
            }
        }
    }

    fn sampler_array(&self) {
        let b = self.b;
        let paired = if b.kind == SAMPU && b.ptex != 0 && i32::from(b.ptex) <= self.v.nb {
            let t = unsafe { &*self.v.bindings.add(b.ptex as usize - 1) };
            (t.kind == TEXU).then_some(t)
        } else {
            None
        };
        let extra = if b.kind == SAMPA && b.soff != 0 {
            unsafe { feo_m5_c2(self.stage, b.soff.into()) }
        } else {
            0
        };
        for k in 0..usize::from(b.n) {
            let (sid, handle, combined) = match b.kind {
                SAMPA => {
                    let th = self.c2(k);
                    let h = th | extra;
                    let mut id = if b.soff != 0 && extra == 0 {
                        (h >> 20) as i32
                    } else {
                        sampler_id(h)
                    };
                    if extra != 0 && th >> 20 != 0 && unsafe { feo_m5_known(id) } == 0 {
                        id = 0;
                    }
                    (id, th, true)
                }
                SAMPD => {
                    let id = (self.handle(k, true) >> 20) as i32;
                    if id == 0 && k < 256 {
                        let h = self.handle(k, false);
                        (sampler_id(h), h, true)
                    } else {
                        (id, 0, false)
                    }
                }
                _ => {
                    let mut id = unsafe { feo_m5_sid(self.io.cache, self.stage, b, k as i32) };
                    if unsafe { feo_m5_known(id) } == 0 {
                        id = 0;
                    }
                    let driver = b.soff != 0 && b.sreg == 255;
                    if self.io.log != 0 && (id != 0 || (driver && k == 0)) {
                        unsafe {
                            feo_m5_pass(
                                c"B %llu st%d sampu [%d] sid=%d%s".as_ptr(),
                                self.v.pass,
                                self.stage,
                                k as i32,
                                id,
                                if driver {
                                    c" from c2".as_ptr()
                                } else {
                                    c"".as_ptr()
                                },
                            )
                        };
                    }
                    (id, 0, true)
                }
            };
            let (mut obj, mut rid) = self.sampler_state(sid);
            let rect = if b.kind == SAMPU {
                self.io.rect != 0
            } else {
                unsafe { (*self.v.rect).load(Relaxed) != 0 }
            };
            if !obj.is_null() && combined && (rect || self.raised(sid)) {
                let tid = if b.kind != SAMPU {
                    texture_id(handle)
                } else if let Some(t) = paired {
                    self.local(t, k)
                } else if b.raw == 0 && (b.soff == 0 || b.sreg == 255) {
                    self.local(b, k)
                } else {
                    -1
                };
                if tid >= 0 || b.kind != SAMPU {
                    if unsafe { feo_m5_rect(tid) } != 0 {
                        let mut r = 0;
                        let view = unsafe { feo_m5_rect_view(sid, 0, &mut r) };
                        if !view.is_null() {
                            obj = view;
                            rid = r;
                        }
                    } else if self.raised(sid) && unsafe { feo_m5_filtered(tid) } == 0 {
                        (obj, rid) = self.original(sid);
                    }
                }
            }
            self.store_sampler(k, obj, rid);
        }
    }
    fn sampler_state(&self, sid: i32) -> (Id, u64) {
        let obj = if sid == 0 {
            null_mut()
        } else {
            unsafe { feo_m5_sample_state(sid) }
        };
        let rid = unsafe { feo_m5_state_rid(if obj.is_null() { 0 } else { sid }) };
        (obj, rid)
    }
    fn raised(&self, sid: i32) -> bool {
        sid > 0 && unsafe { *self.v.normal.add(sid as usize) != 0 }
    }
    fn original(&self, sid: i32) -> (Id, u64) {
        unsafe {
            feo_m5_lone(self.shader, self.stage, sid);
            (
                *self.v.normal_view.add(sid as usize),
                *self.v.normal.add(sid as usize),
            )
        }
    }
    fn store_sampler(&self, k: usize, mut obj: Id, rid: u64) {
        if self.v.check != 0 && obj.is_null() {
            obj = unsafe { feo_m5_missing_state() };
        }
        self.store(k, rid, obj);
    }
    fn sampler(&self) {
        let b = self.b;
        let bw = b.bw != 0;
        if bw && self.io.has_border == 0 && self.io.log == 0 && self.v.watch == 0 {
            self.store_sampler(0, null_mut(), unsafe { feo_m5_state_rid(0) });
            return;
        }
        let sid = unsafe { feo_m5_sid(self.io.cache, self.stage, b, -1) };
        let (mut obj, mut rid) = self.sampler_state(sid);
        let tid = if !obj.is_null() && (self.io.rect != 0 || self.raised(sid)) {
            unsafe { feo_m5_sample_tid(self.shader, self.stage, b) }
        } else {
            -1
        };
        let rect = tid >= 0 && unsafe { feo_m5_rect(tid) } != 0;
        let lone = !rect
            && !obj.is_null()
            && self.raised(sid)
            && tid >= 0
            && unsafe { feo_m5_filtered(tid) } == 0;
        let i = sid as usize;
        if bw && !obj.is_null() && sid > 0 && unsafe { !(*self.v.border_view.add(i)).is_null() } {
            let both = lone && unsafe { !(*self.v.both_view.add(i)).is_null() };
            let (views, ids) = if both {
                (self.v.both_view, self.v.both)
            } else {
                (self.v.border_view, self.v.border)
            };
            unsafe {
                obj = *views.add(i);
                rid = *ids.add(i);
                let slot = usize::from(b.bw) - 1;
                *self.io.mask |= 1u32 << slot;
                self.io.border.add(slot).write(*self.v.factor.add(i));
            }
            if rect {
                let mut r = 0;
                let view = unsafe { feo_m5_rect_view(sid, 1, &mut r) };
                if !view.is_null() {
                    obj = view;
                    rid = r;
                }
            }
        } else if rect && !bw && !obj.is_null() {
            let mut r = 0;
            let view = unsafe { feo_m5_rect_view(sid, 0, &mut r) };
            if !view.is_null() {
                obj = view;
                rid = r;
            }
        } else if lone && !bw {
            (obj, rid) = self.original(sid);
        }
        self.store_sampler(0, obj, rid);
        if self.io.log != 0 || self.v.watch != 0 {
            unsafe {
                feo_m5_record_sampler(
                    self.stage,
                    self.reg(),
                    sid,
                    self.io.log,
                    i32::from(!obj.is_null()),
                )
            };
        }
    }
    fn texture(&self) {
        let b = self.b;
        let tid = self.bound();
        let mut t = Texture::get(tid, true);
        if !self.feedback(&mut t, tid, false) {
            t.validate(tid);
        }
        if !t.object.is_null()
            && unsafe { feo_m5_dumping() } != 0
            && let Some(r) = self.registration(tid)
        {
            unsafe {
                feo_m5_pass(
                    c"R %llu st%d ser=%llu".as_ptr(),
                    self.v.pass,
                    self.stage,
                    r.serial,
                )
            };
        }
        if self.io.log != 0 {
            self.log_texture(tid, t.object);
        }
        self.watch(tid, t.object, false);
        self.rows(&mut t, tid, 0, true);
        if !t.object.is_null() && t.ty != b.tt {
            let mut rid = 0;
            let view = unsafe { feo_m5_fit(tid, t.object, b.tt.into(), b.pf.into(), &mut rid) };
            if !view.is_null() {
                t = Texture {
                    object: view,
                    rid,
                    ty: tex_type(view) as u8,
                    pixel: format(view) as u32,
                };
            } else {
                let reject = t.ty == BUFFER || b.tt == BUFFER;
                let why = if reject {
                    c"a buffer texture: the slot reads 0 (dummy)"
                } else {
                    c"bound as is"
                };
                let reg = if b.kind == TEX { self.reg() } else { -1 };
                unsafe {
                    feo_m5_mismatch(
                        self.shader,
                        self.stage,
                        reg,
                        tid,
                        t.object,
                        b.tt.into(),
                        why.as_ptr(),
                    )
                };
                if reject {
                    t.object = null_mut();
                }
            }
        }
        if !t.object.is_null() && b.pf == 0 && unsafe { feo_m5_pixel_class(t.pixel) } != 0 {
            let mut rid = 0;
            let fit = unsafe { feo_m5_fit(tid, t.object, -1, 0, &mut rid) };
            if !fit.is_null() {
                t.object = fit;
                t.rid = rid;
            }
        }
        if t.object.is_null() {
            t = self.dummy(0);
        } else if b.tt == BUFFER {
            t.copy(tid);
        }
        self.store(0, t.rid, t.object);
    }
    fn watch(&self, tid: i32, t: Id, image: bool) {
        if self.v.watch != 0 && self.stage == 1 && !t.is_null() {
            unsafe { feo_m5_record_tex(t, self.reg(), tid, self.serial(tid), i32::from(image)) };
        }
    }
    fn log_texture(&self, tid: i32, t: Id) {
        let (w, h, d, level, levels, slice, len) = dimensions(t);
        let parent = send!(t,c"parentTexture";Id);
        let view = if parent.is_null() { t } else { parent };
        let serial = if t.is_null() { 0 } else { self.serial(tid) };
        let channels = send!(t,c"swizzle";u32).to_ne_bytes();
        unsafe {
            feo_m5_pass(c"B %llu st%d tex reg%d tid=%d %s ser=%llu fmt=%lu %lux%lux%lu view_lv=%lu+%lu view_sl=%lu array=%lu target=%lu swz=%d%d%d%d mtl=%p".as_ptr(),
            self.v.pass,self.stage,self.reg(),tid,real_name(!t.is_null()),serial,format(t),w,h,d,level,levels,slice,len,tex_type(t),
            i32::from(channels[0]),i32::from(channels[1]),i32::from(channels[2]),i32::from(channels[3]),view)
        };
    }
    fn buffer(&self) {
        let tid = self.bound();
        let mut t = Texture::get(tid, false);
        if !t.object.is_null() && t.ty != BUFFER {
            unsafe {
                feo_m5_mismatch(
                    self.shader,
                    self.stage,
                    self.reg(),
                    tid,
                    t.object,
                    BUFFER.into(),
                    c"a buffer slot: it reads 0 (dummy)".as_ptr(),
                )
            };
            t.object = null_mut();
        }
        if self.io.log != 0 {
            let (fmt, width, mem) = self
                .registration(tid)
                .map_or((0, 0, null_mut()), |r| (r.format, r.width, r.mem));
            let serial = if t.object.is_null() {
                0
            } else {
                self.serial(tid)
            };
            unsafe {
                feo_m5_pass(
                    c"B %llu st%d tbuf reg%d tid=%d %s ser=%llu fmt=%#x n=%u mem=%p".as_ptr(),
                    self.v.pass,
                    self.stage,
                    self.reg(),
                    tid,
                    real_name(!t.object.is_null()),
                    serial,
                    fmt,
                    width,
                    mem,
                )
            };
        }
        if t.object.is_null() {
            t = self.dummy(2);
        } else {
            self.bind_buffer(&mut t, tid, 0);
        }
        self.store(0, t.rid, t.object);
    }
    fn first_notice(&self, which: usize) -> bool {
        unsafe { (*self.v.reported.add(which)).fetch_add(1, Relaxed) == 0 }
    }
    fn write_range(&self, tid: i32, t: &Texture) {
        let Some(r) = self
            .registration(tid)
            .filter(|r| r.ok != 0 && !r.mem.is_null())
        else {
            return;
        };
        let bytes = if t.ty == BUFFER {
            if r.target != 10 {
                return;
            }
            let bpb = unsafe { feo_m5_block_bytes(tid) };
            u64::from(r.width).wrapping_mul(bpb as u64)
        } else {
            if r.flags & 0x50 == 0 || send!(root(t.object),c"buffer";Id).is_null() {
                return;
            }
            let rows = u64::from(r.height.max(1));
            (r.layer / rows) * rows
        };
        if bytes == 0 {
            return;
        }
        let addr = r.mem as u64;
        // Both typed buffers and linear images alias pool memory. Track the
        // write before any later substitution of the atomic write sink.
        unsafe {
            feo_m5_write_range(addr, bytes);
            let i = *self.io.count as usize;
            if i < 4 {
                *self.io.addresses.add(i) = addr;
                *self.io.lengths.add(i) = bytes;
                *self.io.count += 1;
            } else {
                *self.io.overflow = 1;
            }
        }
    }
    fn atomic_image(&self, tid: i32, t: &mut Texture, real: bool) -> bool {
        static REPORTED: AtomicU32 = AtomicU32::new(0);
        if unsafe { feo_m5_supports_atomic(t.object, self.b) } == 0 {
            if real && self.first_notice(93) {
                let base = root(t.object);
                let writable = send!(base,c"usage";usize) & 2 != 0;
                let mode = if writable {
                    c"shader-writable"
                } else {
                    c"not shader-writable"
                };
                unsafe {
                    dm_log(c"[dm] [nvn-mtl] [RED] image atomics on a texture Metal cannot run them on (shader %s stage %d slot %d texture ID %d: Metal format %lu of base format %lu, type %lu for %u, %s): they go to a write sink".as_ptr(),
                    self.v.key,self.stage,self.reg(),tid,format(t.object),format(base),tex_type(t.object),u32::from(self.b.tt),mode.as_ptr())
                };
            }
            *t = self.dummy(if self.b.atom == 2 { 4 } else { 3 });
            return false;
        }
        if self.first(2)
            && let Some(r) = self.registration(tid).filter(|r| r.ok != 0)
            && REPORTED.fetch_add(1, Relaxed) < 8
        {
            let layout = if r.target == 10 || r.flags & 0x50 != 0 {
                c"linear"
            } else {
                c"block-linear"
            };
            unsafe {
                dm_log(c"[dm] [nvn-mtl] shader %s (stage %d): image atomics on image slot %d, texture ID %d (target %d, %s, %llu bytes)".as_ptr(),
                self.v.key,self.stage,self.reg(),tid,r.target,layout.as_ptr(),r.bytes)
            };
        }
        real
    }
    fn image(&self) {
        let b = self.b;
        if !self.io.classes.is_null() {
            if b.kind != IMG || b.reg >= 8 {
                unsafe {
                    dm_log(
                        c"[dm] [nvn-mtl] FATAL [RED] unsupported RT image binding class or slot"
                            .as_ptr(),
                    );
                    abort();
                }
            }
            let component = match b.pf {
                2 => 1,
                1 => 2,
                0 => 0,
                _ => 3,
            };
            if unsafe { *self.io.classes.add(b.reg as usize) } != component {
                let sink = self.dummy(1);
                self.store(0, resource_id(sink.object), sink.object);
                return;
            }
        }
        let tid = self.bound();
        let mut t = Texture::default();
        let mut valid = 0;
        t.object = unsafe { feo_m5_image_view(tid, b, &mut t.rid, &mut valid, &mut t.ty) };
        let mut real = valid != 0;
        let writable = b.rw != 0 || b.atom != 0;
        if real
            && !writable
            && !self.feedback(&mut t, tid, true)
            && unsafe { feo_m5_valid_view(tid, t.object) } == 0
        {
            t = self.dummy(1);
            real = false;
        }
        if real {
            self.watch(tid, t.object, true);
            if t.ty == BUFFER {
                let lead = unsafe { feo_m5_lead(tid, t.object) };
                if b.tbx != 0 {
                    self.bias(0, lead);
                } else if lead != 0 && self.first_notice(119) {
                    unsafe {
                        dm_log(c"[dm] [nvn-mtl] [RED] buffer image whose view starts %u elements before it (below Metal's view alignment), in shader %s (stage %d) with no offset table entry for it (an array of images, or past %d of them): its accesses land %u elements early".as_ptr(),
                        lead,self.v.key,self.stage,512i32,lead)
                    };
                }
            }
            if writable {
                self.write_range(tid, &t);
            }
        }
        if b.atom != 0 {
            real = self.atomic_image(tid, &mut t, real);
        }
        if unsafe { feo_m5_dumping() } != 0 {
            let (w, h, _, _, _, slice, len) = dimensions(t.object);
            let serial = if real { self.serial(tid) } else { 0 };
            unsafe {
                feo_m5_pass(c"W %llu st%d reg%d tid=%d %s ser=%llu fmt=%lu %lux%lu view_sl=%lu array=%lu target=%lu shader wants target %u".as_ptr(),
                self.v.pass,self.stage,self.reg(),tid,real_name(real),serial,format(t.object),w,h,slice,len,tex_type(t.object),u32::from(b.tt))
            };
        }
        self.store(0, t.rid, t.object);
    }

    fn allocate<T>(&self, row: &T) -> (Id, u64) {
        let mut object = null_mut();
        let block = unsafe { feo_m5_row_take(size_of::<T>(), &mut object) };
        unsafe {
            ptr::copy_nonoverlapping(ptr::from_ref(row).cast::<u8>(), block.cpu, size_of::<T>())
        };
        (object, block.gpu)
    }
    fn pool(&self) {
        let b = self.b;
        let sampler = b.kind == SAMPP;
        let base = if sampler {
            self.v.sampler_base
        } else {
            self.v.tex_base
        };
        let mut buf = if self.stage == 1 && !sampler {
            unsafe { feo_m5_feedback_pool(b) }
        } else {
            null_mut()
        };
        let gpu = if !buf.is_null() {
            address(buf)
        } else if sampler {
            unsafe { feo_m5_sample_pool(1, 0, 0, base, &mut buf) }
        } else {
            unsafe { feo_m5_sample_pool(0, b.tt.into(), b.pf.into(), base, &mut buf) }
        };
        self.store(0, gpu, buf);
        if b.f1d != 0 {
            let mut row = [0, gpu, 0, 0, 0];
            let mut tables = [buf, null_mut(), null_mut(), null_mut()];
            for i in 0..3 {
                row[i + 2] = unsafe {
                    feo_m5_sample_pool(
                        0,
                        BUFFER.into(),
                        i as i32,
                        self.v.tex_base,
                        &mut tables[i + 1],
                    )
                };
            }
            row[0] = tables
                .iter()
                .map(|&t| u64::from(unsafe { contents(t).cast::<u32>().read_unaligned() }))
                .min()
                .unwrap_or(0);
            let (header, addr) = self.allocate(&row);
            for &obj in &tables[1..] {
                self.check(obj);
            }
            self.store(0, addr, header);
        }
        if self.io.log != 0 {
            unsafe {
                feo_m5_pass(
                    c"B %llu st%d %s pool base %d".as_ptr(),
                    self.v.pass,
                    self.stage,
                    kind_name(sampler),
                    base,
                )
            };
        }
    }
    fn table(&self) {
        let mut table = null_mut();
        let gpu = unsafe { feo_m5_resource_table(self.stage, self.b, &mut table) };
        self.store(0, gpu, table);
        if self.io.log != 0 {
            if self.b.kind == IMGP {
                unsafe {
                    feo_m5_pass(
                        c"B %llu st%d image pool base %d".as_ptr(),
                        self.v.pass,
                        self.stage,
                        self.v.tex_base,
                    )
                };
            } else {
                unsafe {
                    feo_m5_pass(
                        c"B %llu st%d %s table of uniform slot %d +%#x".as_ptr(),
                        self.v.pass,
                        self.stage,
                        kind_name(self.b.kind == SAMPH),
                        self.reg(),
                        u32::from(self.b.off),
                    )
                };
            }
        }
    }
    fn query(&self) {
        if self.b.kind == QUERY {
            let table = unsafe { feo_m5_query_table(self.v.tex_base) };
            self.store(0, address(table), table);
            if self.io.log != 0 {
                unsafe {
                    feo_m5_pass(
                        c"B %llu st%d texture query table base %d".as_ptr(),
                        self.v.pass,
                        self.stage,
                        self.v.tex_base,
                    )
                };
            }
        } else {
            let tid = self.bound();
            let mut row = [0u32; 6];
            if (0..self.v.count).contains(&tid) {
                unsafe { feo_m5_query_row(tid, row.as_mut_ptr()) };
            }
            let (table, gpu) = self.allocate(&row);
            self.store(0, gpu, table);
            if self.io.log != 0 {
                unsafe {
                    feo_m5_pass(
                        c"B %llu st%d texmeta reg%d tid=%d %ux%ux%u l=%u s=%u m=%u".as_ptr(),
                        self.v.pass,
                        self.stage,
                        self.reg(),
                        tid,
                        row[0],
                        row[1],
                        row[2],
                        row[3],
                        row[4],
                        row[5],
                    )
                };
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_encode_resource(
    shader: Id,
    stage: i32,
    b: &Binding,
    io: &Slots,
    v: &Views,
) -> i32 {
    let e = Encoder {
        shader,
        stage,
        b,
        io,
        v,
    };
    match b.kind {
        TEXU if b.n != 0 => e.texture_array(),
        SAMPU if b.n != 0 => e.sampler_array(),
        TEXA | TEXD => e.texture_array(),
        SAMPA | SAMPD => e.sampler_array(),
        SAMP | SAMPT | SAMPU | SAMPI => e.sampler(),
        TEX | TEXU => e.texture(),
        IMG | IMGU | IMGQ => e.image(),
        TBUF | TBUFU => e.buffer(),
        TEXP | SAMPP => e.pool(),
        TEXH | SAMPH | IMGP => e.table(),
        QUERY | META => e.query(),
        _ => return 0,
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn relative_handles() {
        for n in 0..4096u64 {
            let id = n * 257 & 0xfffff;
            let value = id | (n << 20);
            let moved = resolve(value, 3, 7);
            if n == 0 {
                assert_eq!(moved, 0);
            } else {
                assert_eq!(sampler_id(moved), n as i32 + 7);
                assert_eq!(moved & 0xfffff, (id + 3).min(0xfffff));
            }
        }
        assert_eq!(sampler_id(12), -1);
        assert_eq!(sampler_id(0), 0);
    }
}
