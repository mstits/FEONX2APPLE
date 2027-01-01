// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Queue-bound replay state. The caller holds the submission lock for every
//! operation. Do not keep a Rust borrow of a live descriptor over a callback:
//! registering a texture may relocate the entire table, and a saved program
//! may be one of the inputs to the next combination.
use core::{
    mem::{MaybeUninit, offset_of},
    ptr,
    sync::atomic::{AtomicU32, Ordering},
};

#[repr(C)]
#[derive(Clone, Copy)]
struct Program {
    data: [MaybeUninit<u8>; 104],
    serial: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Texture {
    data: [MaybeUninit<u8>; 120],
    serial: u64,
}

type Shader = *const Program;
type Image = *const Texture;

#[repr(C)]
struct Bindings {
    program: Shader,
    compute: Shader,
    ray: Shader,
    restart: [u32; 2],
    stages: [Shader; 5],
}

#[repr(C)]
struct Draw {
    bound: Bindings,
    // Fixed-function state and resource bindings are copied verbatim.
    rest: [MaybeUninit<u8>; 36328 - size_of::<Bindings>()],
    texture_base: i32,
    sampler_base: i32,
}

#[repr(C)]
struct Render {
    count: i32,
    _pad: [MaybeUninit<u8>; 4],
    colors: [Image; 8],
    views: [MaybeUninit<u8>; 136],
    depth: Image,
    depth_view: [MaybeUninit<u8>; 24],
    has_targets: i32,
    rest: [MaybeUninit<u8>; 380],
}

#[repr(C)]
struct Queue {
    serial: u64,
    draw: Draw,
    render: Render,
    targets: [Texture; 9],
    pinned: [u64; 9],
    programs: [Program; 7],
    skip: i32,
    next: *mut Queue,
}

type View = [MaybeUninit<u8>; 16];

#[repr(C)]
struct Registration {
    ok: i32,
    view_state: [MaybeUninit<u8>; 72],
    used: u32,
    view_types: [MaybeUninit<u8>; 8],
    texture: Texture,
    view: View,
    has_view: i32,
    links: [MaybeUninit<u8>; 272],
    gone: i32,
    transient: [MaybeUninit<u8>; 10],
    evicted: u8,
    metadata: [MaybeUninit<u8>; 69],
    used_sub: u64,
}

const _: () = {
    assert!(size_of::<Draw>() == 36336 && offset_of!(Draw, texture_base) == 36328);
    assert!(size_of::<Render>() == 624 && offset_of!(Render, depth) == 208);
    assert!(offset_of!(Render, has_targets) == 240 && offset_of!(Bindings, stages) == 32);
    assert!(size_of::<Queue>() == 38992 && offset_of!(Queue, programs) == 38192);
    assert!(size_of::<Registration>() == 600 && offset_of!(Registration, texture) == 88);
    assert!(offset_of!(Registration, gone) == 508 && offset_of!(Registration, evicted) == 522);
    assert!(offset_of!(Registration, used_sub) == 592);
};

#[repr(C)]
struct Driver {
    draw: *mut Draw,
    render: *mut Render,
    active: *mut *mut Queue,
    first: *mut *mut Queue,
    replay: *mut Texture,
    skip: *mut i32,
    relaxed: *mut i32,
    tiled: *mut i32,
    reset: unsafe extern "C" fn(),
    restore: unsafe extern "C" fn(),
    resolve: unsafe extern "C" fn(),
    combine: unsafe extern "C" fn(Shader, i32) -> Shader,
    dirty: unsafe extern "C" fn(),
    pipeline_dirty: unsafe extern "C" fn(),
    pin: unsafe extern "C" fn(u64),
    unpin: unsafe extern "C" fn(u64),
    snapshot: unsafe extern "C" fn(*mut Program, Shader),
    release: unsafe extern "C" fn(*mut Program),
    find: unsafe extern "C" fn(u64) -> Shader,
    log: unsafe extern "C" fn(Shader, i32, i32),
}

impl Bindings {
    fn all(&self) -> [Shader; 7] {
        let [v, f, g, t, m] = self.stages;
        [v, f, g, t, m, self.compute, self.ray]
    }

    fn remove(&mut self, program: Shader, host: Shader) -> bool {
        let mut hit = false;
        for slot in
            self.stages
                .iter_mut()
                .chain([&mut self.program, &mut self.compute, &mut self.ray])
        {
            if *slot == program || (!host.is_null() && *slot == host) {
                *slot = ptr::null();
                hit = true;
            }
        }
        hit
    }
}

impl Driver {
    unsafe fn preserve_targets(&self) {
        unsafe {
            let render = self.render;
            if (*render).has_targets == 0 {
                return;
            }
            let active = *self.active;
            let owned = if active.is_null() {
                self.replay
            } else {
                (&raw mut (*active).targets).cast()
            };
            // A previous snapshot can become another slot's source. Capture
            // every changed entry before overwriting any of them.
            let mut next = [MaybeUninit::<Texture>::uninit(); 9];
            let mut pending = 0u32;
            for (i, copy) in next.iter_mut().enumerate() {
                let source = if i == 8 {
                    (*render).depth
                } else if (i as i32) < (*render).count {
                    (*render).colors[i]
                } else {
                    ptr::null()
                };
                if !active.is_null() {
                    let serial = source.as_ref().map_or(0, |t| t.serial);
                    let old = (*active).pinned[i];
                    if serial != old {
                        (self.pin)(serial);
                        (self.unpin)(old);
                        (*active).pinned[i] = serial;
                    }
                }
                if !source.is_null() && source != owned.add(i) {
                    copy.write(*source);
                    pending |= 1 << i;
                }
            }
            while pending != 0 {
                let i = pending.trailing_zeros() as usize;
                pending &= pending - 1;
                owned.add(i).write(next[i].assume_init());
                if i == 8 {
                    (*render).depth = owned.add(i)
                } else {
                    (*render).colors[i] = owned.add(i)
                }
            }
        }
    }

    unsafe fn release_programs(&self, q: *mut Queue) {
        unsafe {
            for i in 0..7 {
                if (*q).programs[i].serial != 0 {
                    (self.release)(&raw mut (*q).programs[i]);
                }
            }
        }
    }

    unsafe fn preserve_programs(&self) {
        unsafe {
            let q = *self.active;
            if q.is_null() {
                return;
            }
            let bound = (*self.draw).bound.all();
            let owned = (&raw mut (*q).programs).cast::<Program>();
            let range = owned.addr()..owned.add(7).addr();
            if bound
                .iter()
                .all(|p| p.is_null() || range.contains(&p.addr()))
            {
                return;
            }
            let mut next = [core::mem::zeroed::<Program>(); 7];
            let mut count = 0;
            let mut selected = [ptr::null(); 7];
            for (p, out) in bound.into_iter().zip(&mut selected) {
                if p.is_null() {
                    continue;
                }
                let i = next[..count]
                    .iter()
                    .position(|it| it.serial == (*p).serial)
                    .unwrap_or_else(|| {
                        (self.snapshot)(&mut next[count], p);
                        count += 1;
                        count - 1
                    });
                *out = owned.add(i);
            }
            // Pin each distinct new serial before releasing the old snapshots.
            self.release_programs(q);
            (*q).programs = next;
            (*self.draw).bound.stages.copy_from_slice(&selected[..5]);
            (*self.draw).bound.compute = selected[5];
            (*self.draw).bound.ray = selected[6];
            (*self.draw).bound.program = (self.combine)(ptr::null(), 0);
            (self.dirty)();
        }
    }

    unsafe fn reset_state(&self) {
        unsafe {
            (self.reset)();
            self.render.write_bytes(0, 1);
        }
    }

    unsafe fn locate(&self, serial: u64) -> *mut *mut Queue {
        unsafe {
            let mut cursor = self.first;
            while !(*cursor).is_null() && (**cursor).serial != serial {
                cursor = &raw mut (**cursor).next;
            }
            cursor
        }
    }

    unsafe fn activate(&self, serial: u64) {
        unsafe {
            let prev = *self.active;
            if !prev.is_null() && (*prev).serial == serial {
                return;
            }
            // A relaxed barrier at the previous queue's end cannot order this
            // queue's vertex and indirect fetches after its event wait.
            *self.relaxed = 0;
            *self.tiled = 0;
            if !prev.is_null() {
                ptr::copy_nonoverlapping(self.draw, &raw mut (*prev).draw, 1);
                ptr::copy_nonoverlapping(self.render, &raw mut (*prev).render, 1);
                (*prev).skip = *self.skip;
            }
            let mut q = *self.locate(serial);
            if q.is_null() {
                // Zero is a valid initial value for each field and pointer.
                q = Box::into_raw(Box::<Queue>::new_zeroed().assume_init());
                (*q).serial = serial;
                (*q).next = *self.first;
                *self.first = q;
                self.reset_state();
            } else {
                ptr::copy_nonoverlapping(&raw const (*q).draw, self.draw, 1);
                ptr::copy_nonoverlapping(&raw const (*q).render, self.render, 1);
                *self.skip = (*q).skip;
                (self.resolve)();
            }
            *self.active = q;
            (self.restore)();
        }
    }

    unsafe fn forget(&self, serial: u64) {
        unsafe {
            let cursor = self.locate(serial);
            let q = *cursor;
            if q.is_null() {
                return;
            }
            *cursor = (*q).next;
            if *self.active == q {
                *self.active = ptr::null_mut();
                self.reset_state();
            }
            self.release_programs(q);
            for serial in (*q).pinned {
                (self.unpin)(serial);
            }
            drop(Box::from_raw(q));
        }
    }

    unsafe fn forget_program(&self, program: Shader) {
        unsafe {
            let host = if !program.is_null() && (*program).serial != 0 {
                (self.find)((*program).serial)
            } else {
                ptr::null()
            };
            let before = (*self.draw).bound.top();
            let active = (*self.draw).bound.remove(program, host);
            if active {
                (*self.draw).bound.program = (self.combine)(ptr::null(), 0);
            }
            if before != (*self.draw).bound.top() {
                (self.pipeline_dirty)();
            }
            let mut inactive = 0;
            let mut q = *self.first;
            while !q.is_null() {
                if q != *self.active && (*q).draw.bound.remove(program, host) {
                    inactive += 1;
                }
                q = (*q).next;
            }
            if active || inactive != 0 {
                (self.log)(program, i32::from(active), inactive);
            }
        }
    }

    unsafe fn relocate(&self, from: i32, to: i32) {
        unsafe {
            if (*self.draw).texture_base == from {
                (*self.draw).texture_base = to;
                (self.dirty)();
            }
            let mut q = *self.first;
            while !q.is_null() {
                if q != *self.active && (*q).draw.texture_base == from {
                    (*q).draw.texture_base = to;
                }
                q = (*q).next;
            }
        }
    }
}

impl Bindings {
    fn top(&self) -> [Shader; 3] {
        [self.program, self.compute, self.ray]
    }
}

const WORDS: usize = (1 << 20) / 32;
const TYPES: usize = 10;

#[repr(C)]
struct Registry {
    table: *mut *mut Registration,
    count: *const i32,
    done: *mut u32,
    todo: *mut u32,
    typed: *mut u32,
    register: unsafe extern "C" fn(i32, *const Texture, *const View) -> i32,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_queue_move(
    reg: *const Registry,
    from: i32,
    to: i32,
    n: i32,
    gpu: *mut AtomicU32,
) {
    unsafe {
        let r = &*reg;
        for i in 0..n {
            if from + i >= *r.count {
                break;
            }
            let old = (*r.table).add((from + i) as usize);
            if (*old).ok == 0 || (*old).gone != 0 {
                continue;
            }
            let (desc, view, used, stamp, evicted) = (
                (*old).texture,
                (*old).view,
                (*old).used,
                (*old).used_sub,
                (*old).evicted,
            );
            let view = if (*old).has_view != 0 {
                &raw const view
            } else {
                ptr::null()
            };
            (r.register)(to + i, &desc, view);
            let new = (*r.table).add((to + i) as usize);
            (*new).used = used;
            (*new).used_sub = stamp;
            (*new).evicted = evicted;
        }
        // All three arguments are multiples of 256. Copy the marked ID words
        // by type, then atomically clear the GPU's old sections.
        let first = (from / 32) as usize;
        let next = (to / 32) as usize;
        let words = (n / 32) as usize;
        for bits in [r.done, r.todo] {
            move_words(bits, first, next, words);
        }
        for section in 0..TYPES {
            let offset = WORDS * section;
            move_words(r.typed.add(offset), first, next, words);
            if !gpu.is_null() {
                for i in first..first + words {
                    (*gpu.add(offset + i)).store(0, Ordering::Relaxed);
                }
            }
        }
        for i in 0..n {
            (r.register)(from + i, ptr::null(), ptr::null());
        }
    }
}

unsafe fn move_words(bits: *mut u32, src: usize, dst: usize, count: usize) {
    unsafe {
        if src.abs_diff(dst) >= count {
            ptr::copy_nonoverlapping(bits.add(src), bits.add(dst), count);
            bits.add(src).write_bytes(0, count);
        } else {
            for i in 0..count {
                *bits.add(dst + i) = *bits.add(src + i);
                *bits.add(src + i) = 0;
            }
        }
    }
}

unsafe extern "C" {
    static feo_queue_driver: Driver;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_queue_preserve_targets() {
    unsafe { feo_queue_driver.preserve_targets() }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_queue_preserve_programs() {
    unsafe { feo_queue_driver.preserve_programs() }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_queue_activate(serial: u64) {
    unsafe { feo_queue_driver.activate(serial) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_queue_forget(serial: u64) {
    unsafe { feo_queue_driver.forget(serial) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_prog_forget(program: Shader) {
    unsafe { feo_queue_driver.forget_program(program) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_queue_relocate(from: i32, to: i32) {
    unsafe { feo_queue_driver.relocate(from, to) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::AtomicI64;

    static PINS: AtomicI64 = AtomicI64::new(0);
    static SNAPSHOTS: AtomicI64 = AtomicI64::new(0);
    unsafe extern "C" fn noop() {}
    unsafe extern "C" fn pin(s: u64) {
        if s != 0 {
            PINS.fetch_add(1, Ordering::Relaxed);
        }
    }
    unsafe extern "C" fn unpin(s: u64) {
        if s != 0 {
            PINS.fetch_sub(1, Ordering::Relaxed);
        }
    }
    unsafe extern "C" fn combine(_: Shader, _: i32) -> Shader {
        ptr::null()
    }
    unsafe extern "C" fn snapshot(out: *mut Program, source: Shader) {
        unsafe { out.write(*source) };
        SNAPSHOTS.fetch_add(1, Ordering::Relaxed);
    }
    unsafe extern "C" fn release(_: *mut Program) {
        SNAPSHOTS.fetch_sub(1, Ordering::Relaxed);
    }
    unsafe extern "C" fn find(_: u64) -> Shader {
        ptr::null()
    }
    unsafe extern "C" fn log(_: Shader, _: i32, _: i32) {}
    unsafe extern "C" fn register(_: i32, _: *const Texture, _: *const View) -> i32 {
        0
    }

    #[test]
    fn reordered_targets_and_distinct_program_pins() {
        unsafe {
            let mut draw = Box::<Draw>::new_zeroed().assume_init();
            let mut render = core::mem::zeroed::<Render>();
            let mut active = ptr::null_mut();
            let mut first = ptr::null_mut();
            let mut replay = core::mem::zeroed::<[Texture; 9]>();
            let (mut skip, mut relaxed, mut tiled) = (0, 1, 1);
            let driver = Driver {
                draw: &mut *draw,
                render: &mut render,
                active: &mut active,
                first: &mut first,
                replay: replay.as_mut_ptr(),
                skip: &mut skip,
                relaxed: &mut relaxed,
                tiled: &mut tiled,
                reset: noop,
                restore: noop,
                resolve: noop,
                combine,
                dirty: noop,
                pipeline_dirty: noop,
                pin,
                unpin,
                snapshot,
                release,
                find,
                log,
            };
            let textures = core::array::from_fn::<_, 9, _>(|i| Texture {
                data: [MaybeUninit::uninit(); 120],
                serial: i as u64 + 1,
            });
            let programs = core::array::from_fn::<_, 7, _>(|i| Program {
                data: [MaybeUninit::uninit(); 104],
                serial: i as u64 + 1,
            });
            for round in 1..=512usize {
                driver.activate(round as u64);
                render.has_targets = 1;
                render.count = 8;
                for (color, texture) in render.colors.iter_mut().zip(&textures) {
                    *color = texture;
                }
                render.depth = &textures[8];
                driver.preserve_targets();
                let shift = round % 8;
                render.colors.rotate_left(shift);
                driver.preserve_targets();
                for (i, &color) in render.colors.iter().enumerate() {
                    assert_eq!((*color).serial, ((i + shift) % 8 + 1) as u64);
                }
                let distinct = round % 7 + 1;
                for i in 0..5 {
                    draw.bound.stages[i] = &programs[i % distinct];
                }
                draw.bound.compute = &programs[5 % distinct];
                draw.bound.ray = &programs[6 % distinct];
                driver.preserve_programs();
                driver.preserve_programs();
                assert_eq!(SNAPSHOTS.load(Ordering::Relaxed), distinct as i64);
                assert_eq!(PINS.load(Ordering::Relaxed), 9);
                for (i, slot) in draw.bound.all().into_iter().enumerate() {
                    assert_eq!((*slot).serial, (i % distinct + 1) as u64);
                }
                let p = draw.bound.stages[0];
                driver.forget_program(p);
                assert!(!draw.bound.all().contains(&p));
                draw.texture_base = 256;
                driver.relocate(256, 512);
                assert_eq!(draw.texture_base, 512);
                driver.forget(round as u64);
                assert!(active.is_null() && first.is_null());
                assert_eq!(SNAPSHOTS.load(Ordering::Relaxed), 0);
                assert_eq!(PINS.load(Ordering::Relaxed), 0);
            }
        }
    }

    #[test]
    fn relocating_windows_moves_all_descriptor_types() {
        let mut table = ptr::null_mut();
        let mut done = vec![0u32; WORDS];
        let mut todo = vec![0u32; WORDS];
        let mut typed = vec![0u32; WORDS * TYPES];
        let mut gpu = vec![0u32; WORDS * TYPES];
        let registry = Registry {
            table: &mut table,
            count: &0,
            done: done.as_mut_ptr(),
            todo: todo.as_mut_ptr(),
            typed: typed.as_mut_ptr(),
            register,
        };
        for round in 1..=512usize {
            let a = round * 8;
            let b = a + 8192;
            let n = 8 * (round % 16 + 1);
            done[a..a + n].fill(round as u32);
            todo[a..a + n].fill(!(round as u32));
            for i in 0..TYPES {
                let x = i * WORDS + a;
                typed[x..x + n].fill((i + round) as u32);
                gpu[x..x + n].fill(u32::MAX);
            }
            unsafe {
                feo_queue_move(
                    &registry,
                    (a * 32) as i32,
                    (b * 32) as i32,
                    (n * 32) as i32,
                    gpu.as_mut_ptr().cast(),
                )
            };
            assert!(
                done[a..a + n]
                    .iter()
                    .chain(&todo[a..a + n])
                    .all(|v| *v == 0)
            );
            assert!(done[b..b + n].iter().all(|v| *v == round as u32));
            assert!(todo[b..b + n].iter().all(|v| *v == !(round as u32)));
            for i in 0..TYPES {
                let x = i * WORDS + a;
                let y = i * WORDS + b;
                assert!(
                    typed[x..x + n]
                        .iter()
                        .chain(&gpu[x..x + n])
                        .all(|v| *v == 0)
                );
                assert!(typed[y..y + n].iter().all(|v| *v == (i + round) as u32));
            }
        }
    }
}
