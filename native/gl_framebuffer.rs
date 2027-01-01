// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! GL framebuffer names, attachments and queries. The encoder entry guard
//! serializes access to the active state. The bridge keeps the Metal objects
//! and owns all retain/release operations, including replacing an attachment.
use crate::gl_raster::{
    Attachment as Snapshot, feo_gl_raster_color_index, feo_gl_raster_draw_buffers,
    feo_gl_raster_framebuffer,
};
use std::{ffi::c_void, mem::offset_of, ptr};

const INVALID_ENUM: i32 = 0x500;
const INVALID_VALUE: i32 = 0x501;
const INVALID_OPERATION: i32 = 0x502;
const READ_FRAMEBUFFER: u32 = 0x8ca8;
const DRAW_FRAMEBUFFER: u32 = 0x8ca9;
const FRAMEBUFFER: u32 = 0x8d40;
const RENDERBUFFER: u32 = 0x8d41;
const COLOR0: u32 = 0x8ce0;
const DEPTH: u32 = 0x1801;
const STENCIL: u32 = 0x1802;
const DEPTH_ATTACHMENT: u32 = 0x8d00;
const STENCIL_ATTACHMENT: u32 = 0x8d20;
const DEPTH_STENCIL_ATTACHMENT: u32 = 0x821a;
const TEXTURE_2D: u32 = 0xde1;
const CUBE_MAP: u32 = 0x8513;
const POSITIVE_X: u32 = 0x8515;
const NEGATIVE_Z: u32 = 0x851a;
const TEX_BUFFER: u32 = 0x8c2a;
const COLORS: usize = 8;
const DEPTH_SLOT: usize = COLORS;
const STENCIL_SLOT: usize = COLORS + 1;
const TEX: i32 = 1;
const RB: i32 = 2;
const NAME_LIMIT: u32 = 1 << 20;

// Texture and level prefixes are inspected in place. The Metal handle
// stays opaque, and the bridge owns any Objective-C messages.
#[repr(C)]
struct Level {
    data: *mut c_void,
    pitch: usize,
    size: usize,
    width: u32,
    height: u32,
    depth: u32,
}

#[repr(C)]
struct Texture {
    target: u32,
    made: i32,
    format: i32,
    levels: i32,
    storage_levels: i32,
    width: u32,
    height: u32,
    depth: u32,
    last_use: u64,
    generation: u64,
    pending: [[Level; 16]; 6],
    defined: u32,
    metal: *mut c_void,
}

#[repr(C)]
struct Renderbuffer {
    format: i32,
    internal: i32,
    width: u32,
    height: u32,
    textures: [*mut c_void; 2],
    generation: u64,
    bound: u8,
    references: u32,
}

#[repr(C)]
struct Binding {
    name: u32,
    object: *mut Renderbuffer,
}

#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq)]
struct Attachment {
    kind: i32,
    name: u32,
    level: i32,
    face: i32,
    texture: *mut Texture,
    renderbuffer: *mut Renderbuffer,
}

#[repr(C)]
struct Frame {
    slots: [Attachment; COLORS + 2],
    generation: u64,
    draw: [u8; COLORS],
    read: u8,
    bound: u8,
}

// These point to the table variables, not snapshots of the arrays. A name
// allocation can relocate an array while a glGen* call is in progress.
#[repr(C)]
struct Names<T> {
    slots: *mut *mut *mut T,
    count: *mut u32,
    capacity: *mut u32,
}

impl<T> Names<T> {
    unsafe fn get(&self, name: u32) -> *mut T {
        if name == 0 || name >= unsafe { *self.count } {
            return ptr::null_mut();
        }
        unsafe { *(*self.slots).add(name as usize) }
    }

    unsafe fn remove(&self, name: u32) {
        unsafe { (*self.slots).add(name as usize).write(ptr::null_mut()) };
    }
}

type New = unsafe extern "C" fn(*mut *mut *mut c_void, *mut u32, *mut u32, usize) -> u32;
type Ensure =
    unsafe extern "C" fn(*mut *mut *mut c_void, *mut u32, *mut u32, u32, usize) -> *mut c_void;

#[repr(C)]
struct Host {
    frames: Names<Frame>,
    buffers: Names<Renderbuffer>,
    draw: *mut u32,
    read: *mut u32,
    render: *mut Binding,
    pending: *const i32,
    pending_frame: *const u32,
    open: *const i32,
    pass_frame: *const u32,
    new: New,
    ensure: Ensure,
    texture: unsafe extern "C" fn(u32) -> *mut Texture,
    init_texture: unsafe extern "C" fn(*mut Texture, u32),
    assign: unsafe extern "C" fn(*mut Binding, u32, *mut Renderbuffer),
    release: unsafe extern "C" fn(*mut Renderbuffer),
    set: unsafe extern "C" fn(*mut Attachment, Attachment),
    destroy: unsafe extern "C" fn(*mut Frame),
    flush: unsafe extern "C" fn(),
    end: unsafe extern "C" fn(),
    trace: unsafe extern "C" fn(u32),
}

const _: () = {
    assert!(size_of::<Level>() == 40 && offset_of!(Level, width) == 24);
    assert!(offset_of!(Texture, pending) == 48 && offset_of!(Texture, metal) == 3896);
    assert!(size_of::<Host>() == 192 && size_of::<Binding>() == 16);
    assert!(size_of::<Renderbuffer>() == 48 && offset_of!(Renderbuffer, bound) == 40);
    assert!(size_of::<Attachment>() == 32 && offset_of!(Attachment, texture) == 16);
    assert!(size_of::<Frame>() == 344 && offset_of!(Frame, generation) == 320);
    assert!(offset_of!(Frame, bound) == 337 && offset_of!(Texture, width) == 20);
};

impl Host {
    unsafe fn create<T>(&self, table: &Names<T>) -> u32 {
        unsafe {
            (self.new)(
                table.slots.cast(),
                table.count,
                table.capacity,
                size_of::<T>(),
            )
        }
    }

    unsafe fn ensure<T>(&self, table: &Names<T>, name: u32) -> *mut T {
        unsafe {
            (self.ensure)(
                table.slots.cast(),
                table.count,
                table.capacity,
                name,
                size_of::<T>(),
            )
            .cast()
        }
    }

    unsafe fn target(&self, target: u32) -> u32 {
        unsafe {
            if target == READ_FRAMEBUFFER {
                *self.read
            } else {
                *self.draw
            }
        }
    }

    unsafe fn flush_if_pending(&self, frame: u32) {
        unsafe {
            if *self.pending != 0 && *self.pending_frame == frame {
                (self.flush)();
            }
        }
    }

    // The pending clear addresses the old images. Flushing may itself close
    // a pass, so inspect the encoder state only after the callback returns.
    unsafe fn before_change(&self, frame: u32) {
        unsafe {
            self.flush_if_pending(frame);
            if *self.open != 0 && *self.pass_frame == frame {
                (self.end)();
            }
        }
    }
}

impl Frame {
    fn initialize(&mut self, bound: bool) {
        self.draw[0] = 1;
        self.read = 1;
        self.bound = u8::from(bound);
    }
}

const CREATE_FRAME: u32 = 1;
const GEN_RENDER: u32 = 2;

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_fb_generate(host: &Host, op: u32, count: i32, names: *mut u32) -> i32 {
    if count < 0 && op == CREATE_FRAME {
        return INVALID_VALUE;
    }
    for i in 0..count {
        // The host returns zeroed storage and owns one reference for a
        // renderbuffer's name, separately from bindings and attachments.
        unsafe {
            let name = if op == GEN_RENDER {
                let name = host.create(&host.buffers);
                (*host.buffers.get(name)).references = 1;
                name
            } else {
                let name = host.create(&host.frames);
                (*host.frames.get(name)).initialize(op == CREATE_FRAME);
                name
            };
            names.add(i as usize).write_unaligned(name);
        }
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_fb_bind(host: &Host, target: u32, name: u32) -> i32 {
    unsafe {
        if name != 0 {
            let frame = host.frames.get(name);
            if frame.is_null() {
                if name > NAME_LIMIT {
                    return 0;
                }
                (*host.ensure(&host.frames, name)).initialize(true);
            } else {
                (*frame).bound = 1;
            }
        }
        if target != DRAW_FRAMEBUFFER {
            *host.read = name;
        }
        let old = *host.draw;
        if target != READ_FRAMEBUFFER && old != name {
            (host.trace)(name);
            host.flush_if_pending(old);
            *host.draw = name;
        }
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_rb_bind(host: &Host, name: u32) -> i32 {
    unsafe {
        let mut object = host.buffers.get(name);
        if name != 0 {
            if object.is_null() {
                if name > NAME_LIMIT {
                    return 0;
                }
                object = host.ensure(&host.buffers, name);
                (*object).references = 1;
            }
            (*object).bound = 1;
        }
        (host.assign)(host.render, name, object);
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_fb_delete(host: &Host, render: i32, count: i32, names: *const u32) {
    for i in 0..count {
        let name = unsafe { names.add(i as usize).read_unaligned() };
        unsafe {
            if render == 0 {
                let frame = host.frames.get(name);
                if frame.is_null() {
                    continue;
                }
                host.before_change(name);
                (host.destroy)(frame);
                host.frames.remove(name);
                if *host.draw == name {
                    *host.draw = 0;
                }
                if *host.read == name {
                    *host.read = 0;
                }
            } else {
                let object = host.buffers.get(name);
                if object.is_null() {
                    continue;
                }
                host.buffers.remove(name);
                if (*host.render).object == object {
                    (host.assign)(host.render, 0, ptr::null_mut());
                }
                // Only detach from the two current framebuffers. A different
                // context or unbound frame retains its own reference.
                let (draw, read) = (*host.draw, *host.read);
                if draw != 0 {
                    feo_gl_fb_detach(host, draw, RB, object.cast());
                }
                if read != 0 && read != draw {
                    feo_gl_fb_detach(host, read, RB, object.cast());
                }
                (host.release)(object);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_fb_detach(host: &Host, name: u32, kind: i32, object: *const c_void) {
    let frame = unsafe { host.frames.get(name) };
    if frame.is_null() || object.is_null() {
        return;
    }
    let mut changed = false;
    for i in 0..COLORS + 2 {
        // No references to the frame or its slots survive a callback.
        let slot = unsafe { &raw mut (*frame).slots[i] };
        let a = unsafe { slot.read() };
        let same = if kind == TEX {
            a.texture.cast()
        } else {
            a.renderbuffer.cast()
        };
        if a.kind == kind && ptr::eq(object, same) {
            if !changed {
                unsafe { host.before_change(name) };
                changed = true;
            }
            unsafe { (host.set)(slot, Attachment::default()) };
        }
    }
    if changed {
        unsafe { (*frame).generation = (*frame).generation.wrapping_add(1) };
    }
}

fn selected_slot(attachment: u32) -> Option<usize> {
    match attachment {
        COLOR0..=0x8ce7 => Some((attachment - COLOR0) as usize),
        DEPTH_ATTACHMENT | DEPTH_STENCIL_ATTACHMENT => Some(DEPTH_SLOT),
        STENCIL_ATTACHMENT => Some(STENCIL_SLOT),
        _ => None,
    }
}

const LAYER: u32 = 0;
const IMAGE: u32 = 1;
const BUFFER: u32 = 2;
const NAMED: u32 = 3;
const NO_FRAME: i32 = -1;
const UNKNOWN_SLOT: i32 = -2;

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_fb_attach(
    host: &Host,
    target: u32,
    attachment: u32,
    op: u32,
    name: u32,
    level: i32,
    detail: i32,
) -> i32 {
    let named = op == NAMED;
    let fb = if named {
        target
    } else {
        unsafe { host.target(target) }
    };
    let frame = unsafe { host.frames.get(fb) };
    let mut next = Attachment::default();
    if name != 0 {
        next.name = name;
        next.level = level;
        if op == BUFFER {
            next.kind = RB;
            next.renderbuffer = unsafe { host.buffers.get(name) };
        } else {
            next.kind = TEX;
            next.texture = unsafe { (host.texture)(name) };
        }
    }
    // A first 2D attachment initializes a texture even if the framebuffer
    // or attachment subsequently fails validation.
    if op == IMAGE && name != 0 {
        let ty = detail as u32;
        if (POSITIVE_X..=NEGATIVE_Z).contains(&ty) {
            next.face = (ty - POSITIVE_X) as i32;
        }
        if !next.texture.is_null() && unsafe { (*next.texture).target } == 0 {
            let target = if ty == TEXTURE_2D {
                TEXTURE_2D
            } else {
                CUBE_MAP
            };
            unsafe { (host.init_texture)(next.texture, target) };
        }
    } else if op == LAYER && name != 0 {
        next.face = detail;
    }
    if frame.is_null() || (named && unsafe { (*frame).bound } == 0) {
        return if named { INVALID_OPERATION } else { NO_FRAME };
    }
    if named && name != 0 {
        let Some(texture) = (unsafe { next.texture.as_ref() }) else {
            return INVALID_VALUE;
        };
        if texture.target == 0 {
            return INVALID_VALUE;
        }
        if texture.target == TEX_BUFFER {
            return INVALID_OPERATION;
        }
        if !(0..16).contains(&level) {
            return INVALID_VALUE;
        }
    }
    let Some(index) = selected_slot(attachment) else {
        return if named { INVALID_ENUM } else { UNKNOWN_SLOT };
    };
    if name != 0 && next.texture.is_null() && next.renderbuffer.is_null() {
        return INVALID_OPERATION;
    }
    let both = attachment == DEPTH_STENCIL_ATTACHMENT;
    unsafe {
        if (*frame).slots[index] == next && (!both || (*frame).slots[STENCIL_SLOT] == next) {
            return 0;
        }
        host.before_change(fb);
        (host.set)(&raw mut (*frame).slots[index], next);
        if both {
            (host.set)(&raw mut (*frame).slots[STENCIL_SLOT], next);
        }
        (*frame).generation = (*frame).generation.wrapping_add(1);
    }
    0
}

// Pinned g_fmt indices, independent of Metal's pixel-format enum.
const SRGBA8: i32 = 2;
const D32F: i32 = 18;
const D32FS8: i32 = 19;
const WINDOW: [i32; 6] = [8, 8, 8, 8, 24, 8];

fn bits(format: i32, component: usize) -> i32 {
    let sizes = match format {
        0..=2 => [8, 8, 8, 8, 0, 0],
        3 => [8, 0, 0, 0, 0, 0],
        4 => [8, 8, 0, 0, 0, 0],
        8 | 16 => [16, 16, 16, 16, 0, 0],
        9 | 50 => [32, 32, 32, 32, 0, 0],
        10 | 48 => [16, 0, 0, 0, 0, 0],
        11 | 51 => [16, 16, 0, 0, 0, 0],
        12 => [32, 0, 0, 0, 0, 0],
        13 | 49 => [32, 32, 0, 0, 0, 0],
        14 => [11, 11, 10, 0, 0, 0],
        15 => [10, 10, 10, 2, 0, 0],
        17 => [0, 0, 0, 0, 16, 0],
        D32F => [0, 0, 0, 0, 32, 0],
        D32FS8 => [0, 0, 0, 0, 32, 8],
        20 => [0, 0, 0, 0, 0, 8],
        _ => [0; 6],
    };
    sizes.get(component).copied().unwrap_or(0)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_fb_bits(host: &Host, component: u32) -> i32 {
    let name = unsafe { *host.draw };
    if name == 0 {
        return WINDOW.get(component as usize).copied().unwrap_or(0);
    }
    let Some(frame) = (unsafe { host.frames.get(name).as_ref() }) else {
        return 0;
    };
    let slot = match component {
        0..=3 => 0,
        4 => DEPTH_SLOT,
        _ => STENCIL_SLOT,
    };
    let a = frame.slots[slot];
    let format = unsafe {
        match a.kind {
            TEX => a
                .texture
                .as_ref()
                .filter(|t| t.width != 0 || t.made != 0)
                .map(|t| t.format),
            RB => a
                .renderbuffer
                .as_ref()
                .filter(|r| r.width != 0)
                .map(|r| r.format),
            _ => None,
        }
    };
    bits(format.unwrap_or(-1), component as usize)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_rb_query(
    buffer: *const Renderbuffer,
    param: u32,
    es: i32,
    dst: *mut i32,
) -> i32 {
    let rb = unsafe { buffer.as_ref() };
    let value = match param {
        0x8cab => 0, // SAMPLES
        0x8d42 => rb.map_or(0, |r| r.width as i32),
        0x8d43 => rb.map_or(0, |r| r.height as i32),
        0x8d44 => rb
            .map(|r| r.internal)
            .filter(|&v| v != 0)
            .unwrap_or(if es != 0 { 0x8056 } else { 0x1908 }),
        0x8d50..=0x8d55 => rb
            .filter(|r| r.width != 0)
            .map_or(0, |r| bits(r.format, (param - 0x8d50) as usize)),
        _ => {
            unsafe { dst.write_unaligned(0) };
            return 0;
        }
    };
    unsafe { dst.write_unaligned(value) };
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_fb_query(
    host: &Host,
    target: u32,
    attachment: u32,
    param: u32,
    dst: *mut i32,
) -> i32 {
    if !matches!(target, FRAMEBUFFER | READ_FRAMEBUFFER | DRAW_FRAMEBUFFER) {
        return INVALID_ENUM;
    }
    let name = unsafe { host.target(target) };
    let mut image = Attachment::default();
    let (kind, format) = if name == 0 {
        let format = match attachment {
            DEPTH | STENCIL => D32FS8,
            0x400 | 0x402 | 0x404 | 0x405 => SRGBA8,
            _ => return INVALID_ENUM,
        };
        (0x8218, format) // FRAMEBUFFER_DEFAULT
    } else {
        let Some(frame) = (unsafe { host.frames.get(name).as_ref() }) else {
            return INVALID_OPERATION;
        };
        let Some(slot) = selected_slot(attachment) else {
            return INVALID_ENUM;
        };
        image = frame.slots[slot];
        if attachment == DEPTH_STENCIL_ATTACHMENT && image != frame.slots[STENCIL_SLOT] {
            return INVALID_OPERATION;
        }
        unsafe {
            match image.kind {
                TEX if !image.texture.is_null() => (0x1702, (*image.texture).format),
                RB if !image.renderbuffer.is_null() => (RENDERBUFFER, (*image.renderbuffer).format),
                _ => (0, -1),
            }
        }
    };
    let value = match param {
        0x8cd0 => kind as i32,
        0x8cd1 if name != 0 => {
            if kind == 0 {
                0
            } else {
                image.name as i32
            }
        }
        0x8cd2 if kind == 0x1702 => image.level,
        _ if format < 0 => return INVALID_OPERATION,
        0x8216 if name == 0 && attachment == DEPTH => WINDOW[4],
        0x8212..=0x8217 => bits(format, (param - 0x8212) as usize),
        0x8210 => {
            if format == SRGBA8 {
                0x8c40
            } else {
                0x2601
            }
        }
        0x8211 => {
            if matches!(attachment, STENCIL | STENCIL_ATTACHMENT) || matches!(format, 48..=50) {
                0x1405 // UNSIGNED_INT
            } else if matches!(format, 8..=14 | D32F) || (name != 0 && format == D32FS8) {
                0x1406 // FLOAT
            } else {
                0x8c17 // UNSIGNED_NORMALIZED
            }
        }
        _ => return INVALID_ENUM,
    };
    // GL leaves the caller's destination untouched on error.
    unsafe { dst.write_unaligned(value) };
    0
}

impl Frame {
    fn color(&self, draw: i32) -> Option<&Attachment> {
        let index = if draw < 0 {
            self.read
        } else {
            *self.draw.get(draw as usize)?
        };
        self.slots[..COLORS].get(usize::from(index.checked_sub(1)?))
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_fb_active(host: &Host, default_draw: u32) -> u8 {
    let name = unsafe { *host.draw };
    if name == 0 {
        return u8::from(default_draw != 0);
    }
    let Some(frame) = (unsafe { host.frames.get(name).as_ref() }) else {
        return 0;
    };
    let mut active = 0;
    for slot in 0..COLORS {
        if frame.color(slot as i32).is_some_and(|a| a.kind != 0) {
            active |= 1 << slot;
        }
    }
    active
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_fb_color(
    host: &Host,
    name: u32,
    draw: i32,
    level: *mut i32,
    slice: *mut i32,
) -> *const Attachment {
    let frame = unsafe { host.frames.get(name).as_ref() };
    let Some(a) = frame.and_then(|f| f.color(draw)) else {
        return ptr::null();
    };
    unsafe {
        level.write(a.level);
        slice.write(a.face);
    }
    a
}

type Samples = unsafe extern "C" fn(*const Attachment) -> u32;

impl Attachment {
    unsafe fn snapshot(&self, samples: Samples) -> Snapshot {
        let mut info = Snapshot {
            kind: self.kind,
            format: -1,
            level: self.level,
            face: self.face,
            ..Snapshot::default()
        };
        // An attachment retains the object. A completeness query must never
        // allocate a pending texture just to inspect its first mip level.
        unsafe {
            if self.kind == TEX
                && let Some(t) = self.texture.as_ref()
            {
                info.target = t.target;
                info.width = t.width;
                info.height = t.height;
                info.depth = t.depth;
                info.levels = t.levels;
                info.storage_levels = t.storage_levels;
                info.defined = t.defined;
                info.made = u8::from(t.made != 0);
                info.allocated = u8::from(!t.metal.is_null());
                info.format = t.format;
                if let Some(levels) = t.pending.get(self.face as usize) {
                    info.pending = u8::from(levels[0].width != 0);
                }
                info.samples = if t.metal.is_null() { 1 } else { samples(self) };
            } else if self.kind == RB
                && let Some(r) = self.renderbuffer.as_ref()
            {
                info.width = r.width;
                info.height = r.height;
                info.format = r.format;
                info.allocated = u8::from(!r.textures[0].is_null());
                info.samples = samples(self);
            }
        }
        // Uncompressed color formats precede the depth formats, followed by
        // the four integer and normalized additions at the end of g_fmt.
        info.color = u8::from(matches!(info.format, 0..=16 | 48..=51));
        info
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_fb_status(
    name: u32,
    frame: *const Frame,
    target: u32,
    named: i32,
    samples: Samples,
) -> i32 {
    // A negative result carries a GL error to the original guarded entry.
    if !matches!(target, FRAMEBUFFER | READ_FRAMEBUFFER | DRAW_FRAMEBUFFER) {
        return -INVALID_ENUM;
    }
    if name == 0 {
        return 0x8cd5;
    }
    let frame = unsafe { frame.as_ref() };
    if named != 0 && frame.is_none_or(|f| f.bound == 0) {
        return -INVALID_OPERATION;
    }
    let Some(f) = frame else { return 0x8cd7 };
    let slots = std::array::from_fn(|i| unsafe { f.slots[i].snapshot(samples) });
    let same = f.slots[DEPTH_SLOT] == f.slots[STENCIL_SLOT];
    feo_gl_raster_framebuffer(&slots, i32::from(same)) as i32
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_fb_draw(
    name: u32,
    frame: *mut Frame,
    default: *mut u32,
    count: i32,
    buffers: *const u32,
    before: unsafe extern "C" fn(u32),
) -> u32 {
    let mut draw = [0; COLORS];
    let error = unsafe { feo_gl_raster_draw_buffers(name, count, buffers, &mut draw) };
    if error != 0 {
        return error;
    }
    unsafe {
        if frame.is_null() {
            let next = if count != 0 {
                buffers.read_unaligned()
            } else {
                0
            };
            if *default != next {
                before(name);
                *default = next;
            }
        } else if (*frame).draw != draw {
            before(name);
            (*frame).draw = draw;
            (*frame).generation = (*frame).generation.wrapping_add(1);
        }
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_fb_read(
    name: u32,
    frame: *mut Frame,
    default: *mut u8,
    buffer: u32,
) -> i32 {
    let index = feo_gl_raster_color_index(name, buffer);
    if index < 0 {
        return INVALID_OPERATION;
    }
    unsafe {
        if frame.is_null() {
            *default = index as u8;
        } else {
            (*frame).read = index as u8;
        }
    }
    0
}
