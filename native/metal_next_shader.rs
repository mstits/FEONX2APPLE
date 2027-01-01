// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Shader state shared by a pass, stage composition and queue restores.
//! The submit thread serializes draws. A combined program is a ring slot,
//! so restoring S must resolve the saved stage tuple again before a draw.

use crate::metal_library::{Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send};
use core::{
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr,
    sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering},
};

type Text = *const c_char;
type Opaque<const N: usize> = [MaybeUninit<u8>; N];

#[repr(C)]
struct Program {
    magic: u32,
    data: Opaque<100>,
    serial: u64,
}

type Source = *const Program;
#[repr(C)]
struct Draw {
    program: Source,
    _bindings: Opaque<24>,
    stages: [Source; 5],
    blend: [u64; 8],
    color: u32,
    channels: u32,
    _samples: Opaque<12>,
    polygon: u32,
    depth: u64,
    _resources: Opaque<{ 31680 - 168 }>,
    read: [u32; 2],
    write: [u32; 2],
    _offset: Opaque<20>,
    viewport: [[f32; 4]; 16],
    range: [f32; 2],
    _origins: Opaque<16>,
    has_viewport: i32,
    _clamp: i32,
    patch: i32,
    line: f32,
    _push: Opaque<{ 36324 - 32012 }>,
    discard: i32,
    _pools: Opaque<8>,
}

#[repr(C)]
struct Texture {
    _data: Opaque<120>,
    serial: u64,
}
#[repr(C)]
struct Targets {
    count: i32,
    colors: [*const Texture; 8],
    _views: Opaque<136>,
    depth: *const Texture,
    _depth_view: Opaque<24>,
}
#[repr(C)]
struct Render {
    targets: Targets,
    has_targets: i32,
    _clears: Opaque<352>,
    scissor: [i32; 4],
    has_scissor: i32,
    _dup: Opaque<8>,
}

#[repr(C)]
struct Reflection {
    count: i32,
    _abi: Opaque<12>,
    bindings: *const c_void,
    _data: Opaque<266>,
    constant_len: u16,
    _flags: Opaque<4>,
    color_mask: u8,
    color_known: u8,
    _formats: Opaque<34>,
    components: u32,
    components_known: u8,
    _tail: Opaque<63>,
    constants: *mut u8,
}
#[repr(C)]
#[derive(Copy, Clone)]
struct Stage {
    bindings: *const c_void,
    count: i32,
    readonly: u32,
}

#[repr(C)]
struct Driver {
    draw: *mut Draw,
    render: *const Render,
    encoder: *const Id,
    order: *mut i32,
    barrier: *mut i32,
    late: *mut i32,
    draws: *mut i32,
    barriers: *mut u64,
    pass: *const u64,
    written: *mut i32,
    stages: *mut i32,
    epoch: *mut u64,
    stores: Id,
    store_count: *const i32,
    pending: *mut u32,
    duplicates: *const u8,
    warning: *const AtomicI32,
    visibility: unsafe extern "C" fn() -> usize,
    trace: unsafe extern "C" fn(Text, Text),
    end: unsafe extern "C" fn(),
    skip: *mut i32,
    tiled: *mut i32,
    initialized: *mut i32,
    pipeline_dirty: *mut i32,
    depth_dirty: *mut i32,
    dynamic_dirty: *mut u32,
    dynamic_mask: u32,
    unaligned: *mut u32,
    vertex_dirty: *mut u32,
    clean: *mut u16,
    constants: *mut [u64; 7],
    feedback: *const AtomicU64,
    generations: [*mut u64; 4],
    args_dirty: unsafe extern "C" fn(),
    teardown: *const AtomicI32,
    bump: unsafe extern "C" fn(),
}

const _: () = {
    assert!(size_of::<Draw>() == 36336 && offset_of!(Draw, stages) == 32);
    assert!(
        offset_of!(Draw, blend) == 72
            && offset_of!(Draw, color) == 136
            && offset_of!(Draw, channels) == 140
    );
    assert!(offset_of!(Draw, polygon) == 156 && offset_of!(Draw, depth) == 160);
    assert!(offset_of!(Draw, read) == 31680 && offset_of!(Draw, write) == 31688);
    assert!(offset_of!(Draw, viewport) == 31716 && offset_of!(Draw, range) == 31972);
    assert!(offset_of!(Draw, has_viewport) == 31996 && offset_of!(Draw, patch) == 32004);
    assert!(offset_of!(Draw, line) == 32008 && offset_of!(Draw, discard) == 36324);
    assert!(size_of::<Targets>() == 240 && offset_of!(Targets, depth) == 208);
    assert!(
        size_of::<Render>() == 624
            && offset_of!(Render, scissor) == 596
            && offset_of!(Render, has_scissor) == 612
    );
    assert!(
        size_of::<Stage>() == 16
            && size_of::<Program>() == 112
            && offset_of!(Program, serial) == 104
    );
    assert!(size_of::<Reflection>() == 408 && offset_of!(Reflection, bindings) == 16);
    assert!(offset_of!(Reflection, color_mask) == 296 && offset_of!(Reflection, components) == 332);
    assert!(size_of::<Driver>() == 312 && offset_of!(Driver, generations) == 256);
};

unsafe extern "C" {
    static feo_shader_draw_driver: Driver;
    fn dm_log(format: Text, ...);
    fn objc_storeStrong(slot: *mut Id, obj: Id);
    fn feo_draw_effects(stages: *const [Stage; 6]) -> u32;
    fn feo_draw_barrier(writes: i32, order: i32, late: i32, merged: i32, draws: i32) -> i32;
    fn feo_draw_written(
        stores: Id,
        n: i32,
        pending: u32,
        raster: u32,
        image: i32,
        depth: i32,
        stencil: i32,
    ) -> u32;
    fn feo_pipeline_written(
        colors: *const [*const Texture; 8],
        count: i32,
        outputs: u32,
        components: u32,
        enabled: u32,
        blend: u64,
    ) -> u8;
    fn stencil_face_may_write(
        write: u32,
        read: u32,
        compare: u8,
        fail: u8,
        zfail: u8,
        pass: u8,
        depth: i32,
    ) -> i32;
}

// Public ivars of the two ARC objects have non-fragile offsets. The program
// owns each stage. Read borrowed fields directly, and publish new strong
// references with the same write barrier that clang uses.
macro_rules! fields {
    ($name:ident,$class:literal,$($field:ident:$ty:ty),+ $(,)?) => {
        #[derive(Copy,Clone)]
        struct $name(Id);
        impl $name {
            $(
                #[inline]
                unsafe fn $field(self) -> *mut $ty {
                    unsafe extern "C" {
                        #[link_name=concat!("OBJC_IVAR_$_",$class,".",stringify!($field))]
                        static OFFSET: i32;
                    }
                    unsafe {self.0.byte_offset(OFFSET as isize).cast()}
                }
            )+
        }
    };
}
fields!(Linked,"NvProg",sh:[Id;6],c_sw:i8,c_iw:i8,feo_late:i8);
fields!(Shader,"NvShader",rf:Reflection,sb_ro:u32,key:[c_char;24],ae:Id,arg_len:usize,c1buf:Id,c1_zero:u8,c1_gpu:u64,c1off:usize,geo_vertices:u32,msl_lib:u8);

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_shader_bare(width: *mut usize, height: *mut usize) {
    unsafe {
        let d = &feo_shader_draw_driver;
        let s = &*d.draw;
        let r = &*d.render;
        let extent = |i: usize| {
            let edge = if s.has_viewport != 0 {
                // Preserve float addition before promotion and MAX's NaN behavior.
                let low = s.viewport[0][i];
                let high = low + s.viewport[0][i + 2];
                f64::from(if low < high { high } else { low })
            } else if r.has_scissor != 0 {
                f64::from(r.scissor[i]) + f64::from(r.scissor[i + 2])
            } else {
                1.0
            };
            if edge.is_nan() {
                16384
            } else {
                edge.ceil().clamp(1.0, 16384.0) as usize
            }
        };
        *width = extent(0);
        *height = extent(1);
    }
}

impl Linked {
    #[cold]
    unsafe fn analyze(self) {
        unsafe {
            let stages = (*self.sh()).map(|object| {
                if object.is_null() {
                    return Stage {
                        bindings: ptr::null(),
                        count: 0,
                        readonly: 0,
                    };
                }
                let sh = Shader(object);
                let rf = sh.rf();
                Stage {
                    bindings: (*rf).bindings,
                    count: (*rf).count,
                    readonly: *sh.sb_ro(),
                }
            });
            let mask = feo_draw_effects(&stages);
            // Zero means the immutable reflection hasn't been examined yet.
            *self.c_sw() = 1 + (mask & 7) as i8;
            *self.c_iw() = 1 + i8::from(mask & 7 != 0);
            *self.feo_late() = 1 + i8::from(mask & 8 != 0);
        }
    }

    unsafe fn writes(self) -> i32 {
        unsafe {
            if self.0.is_null() {
                return 0;
            }
            if *self.c_sw() == 0 {
                self.analyze();
            }
            i32::from(*self.c_sw()) - 1
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn prog_swrites(program: Id) -> i32 {
    unsafe { Linked(program).writes() }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn order_note(program: Id) {
    unsafe {
        let d = &feo_shader_draw_driver;
        if program.is_null() || *d.late != 0 {
            return;
        }
        let p = Linked(program);
        if *p.feo_late() == 0 {
            p.analyze();
        }
        *d.late = i32::from(*p.feo_late()) - 1;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn swrite_note(program: Id) {
    unsafe {
        let d = &feo_shader_draw_driver;
        let writes = Linked(program).writes();
        if writes != 0 {
            *d.stages |= writes;
            *d.written = 1;
            *d.epoch = (*d.epoch).wrapping_add(1);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn order_draw(program: Id, merged: i32) {
    static SEEN: AtomicU32 = AtomicU32::new(0);
    unsafe {
        let d = &feo_shader_draw_driver;
        let encoder = *d.encoder;
        if encoder.is_null() {
            return;
        }
        let order = *d.order;
        let action = feo_draw_barrier(Linked(program).writes(), order, *d.late, merged, *d.draws);
        if action == 0 {
            return;
        }
        if action > 0 {
            // Metal vertex/fragment stage bits coincide with the barrier mask.
            send!(encoder,c"barrierAfterEncoderStages:beforeEncoderStages:visibilityOptions:",
                usize=>1,usize=>(action&3) as usize,usize=>(d.visibility)();());
            *d.order = 0;
            *d.barrier = 1;
            *d.barriers = (*d.barriers).wrapping_add(1);
            if action & 1 != 0 {
                *d.draws = 0;
            }
        }
        let why = if order != 0 {
            c"a shader write after an ordering barrier"
        } else {
            c"a vertex-stage write after draws of the pass"
        };
        let what = if action < 0 {
            c"split here"
        } else {
            c"barrier from the vertex stage in the pass"
        };
        let bit = 1 << (2 * u32::from(order != 0) + u32::from(action < 0));
        if SEEN.load(Ordering::Relaxed) & bit == 0
            && SEEN.fetch_or(bit, Ordering::Relaxed) & bit == 0
        {
            dm_log(
                c"[dm] [nvn-mtl] %s: %s (first case pass %llu)".as_ptr(),
                why.as_ptr(),
                what.as_ptr(),
                *d.pass,
            );
        }
        (d.trace)(why.as_ptr(), what.as_ptr());
        if action < 0 {
            (d.end)();
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rt_draw_write_slots(targets: *const Targets, fragment: Id) -> u8 {
    unsafe {
        let s = &*feo_shader_draw_driver.draw;
        if fragment.is_null() || s.discard != 0 {
            return 0;
        }
        let rf = Shader(fragment).rf();
        let mask = if (*rf).color_known != 0 {
            u32::from((*rf).color_mask)
        } else {
            u32::MAX
        };
        let components = if (*rf).components_known != 0 {
            (*rf).components
        } else {
            u32::MAX
        };
        feo_pipeline_written(
            &raw const (*targets).colors,
            (*targets).count,
            mask,
            s.channels & components,
            s.color & 255,
            s.blend[0],
        )
    }
}

impl Draw {
    fn stencil_write(&self) -> bool {
        let state = self.depth;
        if state & 64 == 0 {
            return false;
        }
        // ds_st packs two compare functions, then the three stencil ops
        // for the front face followed by the three for the back face.
        let field = |shift: usize| ((state >> shift) & 15) as u8;
        (0..2).any(|i| {
            let ops = 15 + i * 12;
            unsafe {
                stencil_face_may_write(
                    self.write[i],
                    self.read[i],
                    field(7 + i * 4),
                    field(ops),
                    field(ops + 4),
                    field(ops + 8),
                    (state & 1) as i32,
                ) != 0
            }
        })
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn stencil_draw_may_write() -> i32 {
    unsafe { i32::from((*feo_shader_draw_driver.draw).stencil_write()) }
}

#[cold]
unsafe fn duplicate_slots(d: &Driver, program: Id, duplicates: u8) {
    unsafe {
        let targets = &(*d.render).targets;
        let fragment = if program.is_null() {
            ptr::null_mut()
        } else {
            (*Linked(program).sh())[1]
        };
        let mut missing = rt_draw_write_slots(targets, fragment) & duplicates;
        while missing != 0 {
            let i = missing.trailing_zeros();
            missing &= missing - 1;
            if (*d.warning).fetch_add(1, Ordering::Relaxed) == 0 {
                dm_log(c"[dm] [nvn-mtl] [RED] color slot %d holds the same texture as an earlier slot (ser=%llu) and this draw writes it (mask %#x): these writes are lost".as_ptr(),
                    i, (*targets.colors[i as usize]).serial, ((*d.draw).channels>>(4*i))&15);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn udc_note_draw(program: Id, raster: u32) {
    unsafe {
        let d = &feo_shader_draw_driver;
        let p = Linked(program);
        let s = &*d.draw;
        let r = &*d.render;
        let has_depth = !r.targets.depth.is_null();
        let depth = has_depth && s.depth & 3 == 3;
        let stencil = has_depth && s.stencil_write();
        let duplicates = *d.duplicates;
        if duplicates == 0 && !program.is_null() && *p.c_iw() == 1 {
            let mask = (raster & 255) | (u32::from(depth) << 8) | (u32::from(stencil) << 9);
            if mask & *d.pending == 0 {
                return;
            }
        }
        if !program.is_null() && *p.c_iw() == 0 {
            p.analyze();
        }
        let image = !program.is_null() && *p.c_iw() > 1;
        if duplicates != 0 && r.has_targets != 0 {
            duplicate_slots(d, program, duplicates);
        }
        *d.pending = feo_draw_written(
            d.stores,
            *d.store_count,
            *d.pending,
            raster,
            image.into(),
            depth.into(),
            stencil.into(),
        );
    }
}

// The pipeline tuple cache and the backing ring have the same lifetime.
// Neither may be borrowed across a build, which can look up program objects.
#[repr(C)]
struct Cache {
    keys: [[u64; 5]; 512],
    index: [u16; 1024],
    count: u32,
    next: u32,
}
unsafe extern "C" {
    fn prog_serial_del(serial: u64);
    fn prog_serial_put(serial: u64, program: Id);
    fn prog_get_ref(source: Source) -> Id;
    fn prog_fold_gs(program: Id);
    fn prog_stage_mask(source: Source) -> u8;
    fn nvn_new_serial() -> u64;
    fn feo_pipeline_stages(
        cache: *mut Cache,
        programs: *mut Program,
        bound: *mut [Source; 5],
        current: Source,
        program: Source,
        stages: i32,
        mask: u8,
        build: unsafe extern "C" fn(*mut Program),
    ) -> Source;
}

unsafe extern "C" fn build(out: *mut Program) {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    unsafe {
        if (*out).serial != 0 {
            prog_serial_del((*out).serial);
        }
        let object = Owned(send!(objc_getClass(c"NvProg".as_ptr()),c"new";Id));
        let stages = Linked(object.0).sh();
        for (i, input) in (*feo_shader_draw_driver.draw)
            .stages
            .into_iter()
            .enumerate()
        {
            if input.is_null() {
                continue;
            }
            let src = prog_get_ref(input);
            if !src.is_null() {
                objc_storeStrong(&raw mut (*stages)[i], (*Linked(src).sh())[i]);
            }
        }
        prog_fold_gs(object.0);
        out.write_bytes(0, 1);
        (*out).magic = u32::from_le_bytes(*b"PROG");
        (*out).serial = nvn_new_serial();
        prog_serial_put((*out).serial, object.0);
        if COUNT.fetch_add(1, Ordering::Relaxed) == 0 {
            let key = |s: Id| {
                if s.is_null() {
                    c"-".as_ptr()
                } else {
                    Shader(s).key().cast_const().cast::<c_char>()
                }
            };
            dm_log(c"[dm] [nvn-mtl] per-stage program binding: first combined program (vertex %s fragment %s)".as_ptr(),key((*stages)[0]),key((*stages)[1]));
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn bind_stages(program: Source, stages: i32) -> Source {
    static mut CACHE: MaybeUninit<Cache> = MaybeUninit::zeroed();
    static mut RING: MaybeUninit<[Program; 512]> = MaybeUninit::zeroed();
    unsafe {
        let state = feo_shader_draw_driver.draw;
        let mask = if !program.is_null() && stages & 1 != 0 {
            prog_stage_mask(program)
        } else {
            0
        };
        feo_pipeline_stages(
            (&raw mut CACHE).cast(),
            (&raw mut RING).cast(),
            &raw mut (*state).stages,
            (*state).program,
            program,
            stages,
            mask,
            build,
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn prog_resolve() {
    static RESTORES: AtomicU32 = AtomicU32::new(0);
    unsafe {
        let d = &feo_shader_draw_driver;
        let fresh = bind_stages(ptr::null(), 0);
        if fresh == (*d.draw).program {
            return;
        }
        (*d.draw).program = fresh;
        *d.pipeline_dirty = 1;
        let n = RESTORES.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        if n == 0 || n.is_power_of_two() {
            dm_log(c"[dm] [nvn-mtl] combined program taken again after a state restore: its ring slot had been reused (%u times so far)".as_ptr(),n);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn state_restore_caches() {
    unsafe {
        let d = &feo_shader_draw_driver;
        (d.args_dirty)();
        for size in &mut *d.constants {
            *size = size.wrapping_add(1);
        }
        (*d.feedback).fetch_add(1, Ordering::Release);
        *d.dynamic_dirty = d.dynamic_mask;
        for generation in d.generations {
            *generation = (*generation).wrapping_add(1);
        }
        *d.unaligned = 1 << 16; // force a rescan on the next vertex bind
        *d.vertex_dirty = 0xffff;
        *d.clean = 0;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_shader_reset() {
    // nvn_obj.h bitfield order on arm64. Numeric NVN defaults are verified
    // against the pin during adaptation and by the byte-for-byte reset test.
    const BLEND: u64 = (2 << 3) | (1 << 10) | (2 << 17) | (1 << 24) | (1 << 31) | (1 << 34);
    const COLOR: u32 = (3 << 8) | (8 << 12);
    const POLYGON: u32 = (1 << 2) | (2 << 3);
    const DEPTH: u64 = 2 | (2 << 2) | (8 << 7) | (8 << 11) | (0x111111 << 15);
    unsafe {
        let d = &feo_shader_draw_driver;
        *d.skip = 0;
        *d.tiled = 0;
        *d.initialized = 1;
        d.draw.write_bytes(0, 1);
        *d.pipeline_dirty = 1;
        *d.depth_dirty = 1;
        state_restore_caches();
        let state = &mut *d.draw;
        state.blend = core::array::from_fn(|i| BLEND | i as u64);
        state.color = COLOR;
        state.channels = u32::MAX;
        state.polygon = POLYGON;
        state.depth = DEPTH;
        state.read = [255; 2];
        state.write = [255; 2];
        state.range[1] = 1.0;
        state.patch = 3;
        state.line = 1.0;
        if (*d.teardown).load(Ordering::SeqCst) != 0 {
            (d.bump)();
        }
    }
}

fields!(Sibling,"MslSibLib",program:i32,slot_idx:u8,shmap_path:Id,msl_dir:Id,
    tables_lock:c_void,tables_loaded:AtomicI32,c1_full_valid:i32,c1_full:Id,cb_ext:Id);

#[repr(C)]
struct Catalog {
    directory: *const Id,
    siblings: *const Id,
    valid: *mut i32,
    full: *mut Id,
    extents: *mut Id,
    chain: unsafe extern "C" fn() -> Text,
    read: unsafe extern "C" fn(Id) -> Id,
    game: unsafe extern "C" fn(i32) -> Id,
}

#[repr(C)]
struct Tables {
    game: Id,
    inputs: Id,
    full: Id,
    extents: Id,
}
const _: () = {
    assert!(size_of::<Catalog>() == 64 && size_of::<Tables>() == 32);
    assert!(
        offset_of!(Reflection, constant_len) == 290 && offset_of!(Reflection, constants) == 400
    );
};
unsafe extern "C" {
    static feo_shader_catalog: Catalog;
    fn feo_manifest_tables(
        map: Id,
        dir: Id,
        chain: Text,
        read: unsafe extern "C" fn(Id) -> Id,
    ) -> Tables;
    fn pthread_mutex_lock(lock: Id) -> i32;
    fn pthread_mutex_unlock(lock: Id) -> i32;
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn feo_m3_shader_arguments(r: *const Reflection) -> usize;
    fn feo_m3_constants(
        banks: *const c_void,
        device: Id,
        src: *const u8,
        len: usize,
        name: Text,
        force: i32,
        guard: Id,
        output: *mut Id,
        gpu: *mut u64,
        offset: *mut usize,
    ) -> i32;
    fn free(p: Id);
    fn getenv(name: Text) -> *mut c_char;
}

impl Catalog {
    unsafe fn sibling(&self, index: u8) -> Option<Sibling> {
        unsafe {
            let libs = *self.siblings;
            let i = usize::from(index).checked_sub(1)?;
            if i >= send!(libs,c"count";usize) {
                return None;
            }
            let obj = send!(libs,c"objectAtIndexedSubscript:",usize=>i;Id);
            (!obj.is_null()).then_some(Sibling(obj))
        }
    }

    unsafe fn publish(&self, path: Id, dir: Id, expected: Id, sibling: Option<Sibling>) {
        unsafe {
            let t = feo_manifest_tables(path, dir, (self.chain)(), self.read);
            let (prefix, valid, full, extents) = match sibling {
                Some(s) => (c"sibling ", s.c1_full_valid(), s.c1_full(), s.cb_ext()),
                None => (c"", self.valid, self.full, self.extents),
            };
            let utf8 = |obj: Id| send!(obj,c"UTF8String";Text);
            if t.inputs.is_null() {
                dm_log(c"[dm] [nvn-mtl] [RED] %sshader library %s has no stamp (inputs.tsv): no full dmsh_build.py run made it as it is, so c1_full.tsv and cb_extent.tsv are not taken".as_ptr(),prefix.as_ptr(),utf8(dir));
            } else if !t.game.is_null()
                && !expected.is_null()
                && !send!(t.game,c"isEqual:",Id=>expected;bool)
            {
                dm_log(
                    c"[dm] [nvn-mtl] [RED] %sshader library %s was built for game %s, not %s"
                        .as_ptr(),
                    prefix.as_ptr(),
                    utf8(dir),
                    utf8(t.game),
                    utf8(expected),
                );
            } else {
                dm_log(
                    c"[dm] [nvn-mtl] %sshader library stamp: game %s, inputs %s".as_ptr(),
                    prefix.as_ptr(),
                    utf8(t.game),
                    utf8(t.inputs),
                );
            }
            // A stale table leaves the old field alone. A fresh one is
            // retained independently of the loading thread's autorelease pool.
            if t.full.is_null() {
                dm_log(c"[dm] [nvn-mtl] [RED] %sc1_full.tsv is stale or missing (its header must name this library's chain and inputs; a full dmsh_build.py run makes it); every c1 gets its own 64 KiB".as_ptr(),prefix.as_ptr());
            } else {
                objc_storeStrong(full, t.full);
                *valid = 1;
            }
            if t.extents.is_null() {
                dm_log(c"[dm] [nvn-mtl] %scb_extent.tsv is stale or missing: uniform reads are taken to reach the whole binding".as_ptr(),prefix.as_ptr());
            } else {
                objc_storeStrong(extents, t.extents);
                let count = send!(t.extents,c"count";usize);
                dm_log(
                    c"[dm] [nvn-mtl] %suniform read extents: %lu shaders (cb_extent.tsv)".as_ptr(),
                    prefix.as_ptr(),
                    count,
                );
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn msl_dir_at(index: u8) -> Id {
    unsafe {
        let table = &feo_shader_catalog;
        match table.sibling(index) {
            Some(s) => *s.msl_dir(),
            None => *table.directory,
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_register(program: i32, slot: u8, path: Id, dir: Id) {
    unsafe {
        let lib = Owned(send!(objc_getClass(c"MslSibLib".as_ptr()),c"new";Id));
        let s = Sibling(lib.0);
        *s.program() = program;
        *s.slot_idx() = slot;
        objc_storeStrong(s.shmap_path(), path);
        objc_storeStrong(s.msl_dir(), dir);
        send!(*feo_shader_catalog.siblings,c"addObject:",Id=>lib.0;());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_primary(path: Id, dir: Id, game: Id) {
    unsafe { feo_shader_catalog.publish(path, dir, game, None) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_extents(index: u8) -> Id {
    unsafe {
        let table = &feo_shader_catalog;
        let Some(s) = table.sibling(index) else {
            return *table.extents;
        };
        msl_sib_tables_load(s.0);
        *s.cb_ext()
    }
}

// The shader warm-up probe also loads a sibling directly, before a
// reflection asks for its uniform extents.
#[unsafe(no_mangle)]
#[inline(never)]
unsafe extern "C" fn msl_sib_tables_load(object: Id) {
    if object.is_null() {
        return;
    }
    unsafe {
        let s = Sibling(object);
        let table = &feo_shader_catalog;
        let ready = &*s.tables_loaded();
        if ready.load(Ordering::Acquire) == 0 {
            let lock = s.tables_lock();
            pthread_mutex_lock(lock);
            if ready.load(Ordering::Relaxed) == 0 {
                let game = (table.game)(*s.program());
                table.publish(*s.shmap_path(), *s.msl_dir(), game, Some(s));
                ready.store(1, Ordering::Release);
            }
            pthread_mutex_unlock(lock);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn shader_arg_len(shader: Id) -> usize {
    if shader.is_null() {
        return 0;
    }
    unsafe {
        let s = Shader(shader);
        let length = s.arg_len();
        if *length == 0 {
            let encoder = *s.ae();
            *length = if encoder.is_null() {
                feo_m3_shader_arguments(s.rf())
            } else {
                send!(encoder,c"encodedLength";usize)
            };
        }
        *length
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_shader_store(
    shader: Id,
    lock: *mut u32,
    banks: *const c_void,
    device: Id,
) {
    unsafe {
        let s = Shader(shader);
        os_unfair_lock_lock(lock);
        if (*s.c1buf()).is_null() && *s.c1_zero() == 0 {
            let t = &feo_shader_catalog;
            let (valid, guard) = match t.sibling(*s.msl_lib()) {
                Some(sib) => (*sib.c1_full_valid(), *sib.c1_full()),
                None => (*t.valid, *t.full),
            };
            let force = *s.geo_vertices() != 0 || valid == 0;
            let rf = s.rf();
            let result = feo_m3_constants(
                banks,
                device,
                (*rf).constants,
                usize::from((*rf).constant_len),
                s.key().cast(),
                force.into(),
                guard,
                s.c1buf(),
                s.c1_gpu(),
                s.c1off(),
            );
            if result < 0 {
                os_unfair_lock_unlock(lock);
                dm_log(c"[dm] [nvn-mtl] FATAL c1 buffer block allocation failed".as_ptr());
                std::process::abort();
            }
            *s.c1_zero() = u8::from(result == 0);
            free((*rf).constants.cast());
            (*rf).constants = ptr::null_mut();
        }
        os_unfair_lock_unlock(lock);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_shader_workaround(lock: *mut u32, cached: *mut i32) -> i32 {
    unsafe {
        os_unfair_lock_lock(lock);
        if *cached < 0 {
            let value = getenv(c"DM_NVN_METALWA".as_ptr());
            let mut on = false;
            if !value.is_null() && *value != 0 {
                on = core::ffi::CStr::from_ptr(value) != c"0";
                let mode = if on { c"on" } else { c"off" };
                dm_log(
                    c"[dm] [nvn-mtl] Metal compiler workaround KK3: %s (DM_NVN_METALWA)".as_ptr(),
                    mode.as_ptr(),
                );
            }
            *cached = on.into();
        }
        let result = *cached;
        os_unfair_lock_unlock(lock);
        result
    }
}

use crate::metal_helpers::Map;
type Retire = unsafe extern "C" fn(Id);
struct Sink {
    retire: Option<Retire>,
    drop: Id,
}

unsafe extern "C" {
    fn feo_pipeline_rotate(
        hot: *mut Map,
        evict: *mut Map,
        warm: *mut Map,
        trimmed: *mut Map,
        retire: unsafe extern "C" fn(Id, *const c_void),
        context: *const c_void,
    ) -> u32;
}

unsafe extern "C" fn release(value: Id, context: *const c_void) {
    unsafe {
        // The map transfers its +1. An array retains again before the
        // local owner goes away, just as the renderer's ARC release did.
        let object = Owned(value);
        let sink = &*context.cast::<Sink>();
        if !sink.drop.is_null() {
            send!(sink.drop,c"addObject:",Id=>object.0;());
        } else if let Some(retire) = sink.retire {
            retire(object.0);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pso_gen_drain_warm(
    warm: *mut Map,
    trimmed: *mut Map,
    retire: Option<Retire>,
    drop: Id,
) -> u32 {
    let sink = Sink { retire, drop };
    unsafe {
        feo_pipeline_rotate(
            ptr::null_mut(),
            ptr::null_mut(),
            warm,
            trimmed,
            release,
            (&raw const sink).cast(),
        )
    }
}
