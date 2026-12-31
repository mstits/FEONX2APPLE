// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// NVN IDs index a bound descriptor pool. Metal keeps one table per kind,
// so two pools may use the same guest ID at distinct host bases. A large
// texture pool grows as IDs are registered. Only moving an existing range
// requires serialization with submission. Replay just reads its atomic base.
use core::{
    ffi::{c_char, c_void},
    sync::atomic::{AtomicBool, AtomicI32, Ordering},
};
use std::sync::{Mutex, MutexGuard, TryLockError};

type Ptr = *const c_void;
unsafe extern "C" {
    fn dm_log(format: *const c_char, ...);
    fn feo_nvn_logging() -> i32;
    fn feo_nvn_host_work(delta: i32);
    fn feo_nvn_lock_submit(enter: i32);
    fn mtl_set_tex_pool_n(n: i32);
    fn mtl_set_samp_pool_n(n: i32);
    fn mtl_tex_pool_move(from: i32, to: i32, count: i32);
    fn mtl_reg_tex(slot: i32, texture: Ptr, view: Ptr);
    fn mtl_reg_image(slot: i32, texture: Ptr, view: Ptr);
    fn mtl_reg_samp(slot: i32, params: Ptr);
    fn mtl_unreg_tex_range(base: i32, count: i32);
    fn mtl_unreg_samp_range(base: i32, count: i32);
}

const IDS: i32 = 1 << 20;
const LIMIT: i32 = IDS - 1;
const PART_SIZE: i32 = 4096;
const PARTS: usize = 64;
const PART_FLAG: i32 = 1 << 30;

#[repr(C)]
#[derive(Clone, Copy)]
struct Pool {
    memory: Ptr,
    offset: i64,
    count: i32,
    base: i32,
}
const _: () = assert!(size_of::<Pool>() == 24);

impl Pool {
    fn part(self) -> Option<usize> {
        (self.base >= PART_FLAG).then_some(self.base as usize & (PARTS - 1))
    }

    fn host_base(self, texture: bool) -> i32 {
        if !texture {
            return (!self.base).max(0);
        }
        match self.part() {
            Some(k) => BASE[k].load(Ordering::SeqCst),
            None => self.base.max(0),
        }
    }
}

struct Range {
    base: i32,
    size: i32,
    used: bool,
}

impl Range {
    fn overlaps(&self, base: i32, size: i32) -> bool {
        self.base < base + size && base < self.base + self.size
    }
}

struct Table {
    ranges: Vec<Range>,
    next: i32,
    end: i32,
}

impl Table {
    const EMPTY: Self = Self {
        ranges: Vec::new(),
        next: 0,
        end: 0,
    };

    fn add(&mut self, base: i32, size: i32) {
        self.ranges.push(Range {
            base,
            size,
            used: true,
        });
        self.next = self.next.max(base + size);
    }

    fn update_end(&mut self, base: i32, count: i32, texture: bool) {
        // The all-ones ID is reserved for handle overflow except at base 0.
        let end = (base + count).min(if base == 0 { IDS } else { LIMIT });
        if end > self.end {
            self.end = end;
            unsafe {
                if texture {
                    mtl_set_tex_pool_n(end)
                } else {
                    mtl_set_samp_pool_n(end)
                }
            }
        }
    }

    fn fixed(&mut self, count: i32, size: i32) -> Option<i32> {
        for range in &mut self.ranges {
            if !range.used && range.size >= size && (range.base == 0 || count <= LIMIT - range.base)
            {
                range.used = true;
                return Some(range.base);
            }
        }
        let base = self.next;
        if count > LIMIT - base {
            return None;
        }
        self.add(base, size);
        Some(base)
    }

    fn drop_free(&mut self, base: i32, size: i32) {
        // swap_remove preserves the pinned allocator's first-fit order.
        self.next = 0;
        let mut i = 0;
        while i < self.ranges.len() {
            let r = &self.ranges[i];
            if !r.used && r.overlaps(base, size) {
                self.ranges.swap_remove(i);
            } else {
                self.next = self.next.max(r.base + r.size);
                i += 1;
            }
        }
    }

    fn find(&self, size: i32) -> Option<i32> {
        let mut base = 0;
        while let Some(r) = self
            .ranges
            .iter()
            .find(|r| r.used && r.overlaps(base, size))
        {
            base = r.base + r.size;
        }
        (base <= IDS - size).then_some(base)
    }

    fn retire(&mut self, base: i32) {
        if let Some(r) = self.ranges.iter_mut().find(|r| r.base == base) {
            r.used = false;
        }
    }
}

struct Registry {
    textures: Table,
    samplers: Table,
    sizes: [i32; PARTS],
}

static REGISTRY: Mutex<Registry> = Mutex::new(Registry::EMPTY);
static BASE: [AtomicI32; PARTS] = [const { AtomicI32::new(0) }; PARTS];

fn align(n: i32) -> i32 {
    (n + 255) & !255
}

enum Reach {
    Slot(i32),
    NeedSubmit,
    Full,
}

impl Registry {
    const EMPTY: Self = Self {
        textures: Table::EMPTY,
        samplers: Table::EMPTY,
        sizes: [0; PARTS],
    };

    fn table(&mut self, texture: bool) -> &mut Table {
        if texture {
            &mut self.textures
        } else {
            &mut self.samplers
        }
    }

    fn allocate(&mut self, pool: &mut Pool, count: i32, texture: bool) -> Option<i32> {
        let size = align(count);
        if (!texture || count <= LIMIT - PART_SIZE)
            && let Some(base) = self.table(texture).fixed(count, size)
        {
            pool.base = if texture { base } else { !base };
            return Some(base);
        }
        if !texture {
            return None;
        }
        let k = self.sizes.iter().rposition(|size| *size == 0)?;
        let size = size.min(PART_SIZE);
        let base = self.textures.find(size)?;
        self.textures.drop_free(base, size);
        self.textures.add(base, size);
        self.sizes[k] = size;
        BASE[k].store(base, Ordering::SeqCst);
        pool.base = PART_FLAG | k as i32;
        Some(base)
    }

    // Grow in place if possible, then try a new range, first with spare
    // capacity and then with the minimum that covers the requested ID.
    fn reach(&mut self, k: usize, id: i32, count: i32, submit: bool) -> Reach {
        let had = self.sizes[k];
        if had == 0 {
            return Reach::Full;
        }
        let base = BASE[k].load(Ordering::SeqCst);
        let table = &mut self.textures;
        let least = align(id + 1);
        let mut size = had;
        while size <= id {
            size *= 2;
        }
        size = size.min(align(count));
        while size > had {
            let here = size.min(IDS - base);
            if id < here
                && (base == 0 || base + id < LIMIT)
                && !table
                    .ranges
                    .iter()
                    .any(|r| r.used && r.base != base && r.overlaps(base, here))
                && let Some(range) = table.ranges.iter_mut().find(|r| r.used && r.base == base)
            {
                range.size = here;
                self.sizes[k] = here;
                table.drop_free(base, here);
                break;
            }
            if !submit {
                return Reach::NeedSubmit;
            }
            if let Some(to) = table.find(size)
                && (to == 0 || to + id < LIMIT)
            {
                table.drop_free(to, size);
                table.add(to, size);
                unsafe { mtl_tex_pool_move(base, to, had) };
                table.retire(base);
                table.drop_free(base, had);
                BASE[k].store(to, Ordering::SeqCst);
                self.sizes[k] = size;
                table.update_end(to, count, true);
                return Reach::Slot(to + id);
            }
            if size == least {
                return Reach::Full;
            }
            size = least;
        }
        if base != 0 && base + id >= LIMIT {
            Reach::Full
        } else {
            Reach::Slot(base + id)
        }
    }
}

// Mirror dm_host_mutex_lock on the registration path. Only a blocked lock
// releases the guest core. An enclosing native-work scope stays intact.
fn registration_lock() -> MutexGuard<'static, Registry> {
    match REGISTRY.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => {
            unsafe { feo_nvn_host_work(1) };
            let guard = REGISTRY.lock();
            unsafe { feo_nvn_host_work(-1) };
            guard.unwrap()
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_nvn_reset_pools() {
    let mut registry = REGISTRY.lock().unwrap();
    *registry = Registry::EMPTY;
    for base in &BASE {
        base.store(0, Ordering::Relaxed);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_dpool_base(pool: *const Pool, texture: i32) -> i32 {
    if pool.is_null() {
        return 0;
    }
    unsafe { pool.read_unaligned() }.host_base(texture != 0)
}

fn kind(texture: bool) -> *const c_char {
    if texture {
        c"texture".as_ptr()
    } else {
        c"sampler".as_ptr()
    }
}

unsafe fn initialize(dst: *mut Pool, memory: Ptr, offset: i64, count: i32, texture: bool) -> u8 {
    let mut pool = Pool {
        memory,
        offset,
        count: 0,
        base: if texture { 0 } else { -1 },
    };
    // Guest storage may contain stale IDs even when initialization fails.
    unsafe { dst.write_unaligned(pool) };
    if count <= 0 || count > LIMIT + i32::from(texture) {
        unsafe {
            dm_log(
                c"[dm] [RED] %s pool of %d entries refused".as_ptr(),
                kind(texture),
                count,
            )
        };
        return 0;
    }
    let mut registry = REGISTRY.lock().unwrap();
    let Some(base) = registry.allocate(&mut pool, count, texture) else {
        drop(registry);
        unsafe {
            dm_log(
                c"[dm] [RED] %s descriptor table has no range for %d entries".as_ptr(),
                kind(texture),
                count,
            )
        };
        return 0;
    };
    registry.table(texture).update_end(base, count, texture);
    pool.count = count;
    unsafe { dst.write_unaligned(pool) };
    drop(registry);
    if unsafe { feo_nvn_logging() } != 0 {
        let suffix = if pool.part().is_some() {
            c", part range"
        } else {
            c""
        };
        unsafe {
            dm_log(
                c"[dm] [nvn] %s pool n=%d, host base=%d%s".as_ptr(),
                kind(texture),
                count,
                base,
                suffix.as_ptr(),
            )
        };
    }
    1
}

unsafe fn finalize(dst: *mut Pool, texture: bool) {
    let mut pool = unsafe { dst.read_unaligned() };
    if pool.count == 0 {
        return;
    }
    let base = pool.host_base(texture);
    let part = pool.part().filter(|_| texture);
    let count = part.map_or(pool.count, |k| REGISTRY.lock().unwrap().sizes[k]);
    // The caller has finished using this pool. Retire registrations before
    // making the range available, without holding the registry across Metal.
    unsafe {
        if texture {
            mtl_unreg_tex_range(base, count);
        } else {
            mtl_unreg_samp_range(base, count);
        }
        pool.count = 0;
        pool.base = if texture { 0 } else { -1 };
        dst.write_unaligned(pool);
    }
    let mut registry = REGISTRY.lock().unwrap();
    registry.table(texture).retire(base);
    if let Some(k) = part {
        registry.textures.drop_free(base, count);
        registry.sizes[k] = 0;
    }
}

unsafe fn checked(pool: *const Pool, id: i32, texture: bool) -> Option<Pool> {
    static WARNED: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
    let mut count = 0;
    if !pool.is_null() {
        let pool = unsafe { pool.read_unaligned() };
        count = pool.count;
        if (0..count).contains(&id) {
            return Some(pool);
        }
    }
    if !WARNED[texture as usize].swap(true, Ordering::Relaxed) {
        let reason = if count == 0 {
            c"a refused pool"
        } else {
            c"an out-of-range slot"
        };
        unsafe {
            dm_log(
                c"[dm] [RED] %s ID %d registered into %s (pool size %d): dropped".as_ptr(),
                kind(texture),
                id,
                reason.as_ptr(),
                count,
            )
        };
    }
    None
}

unsafe fn register(
    pool: *const Pool,
    id: i32,
    tex: Ptr,
    view: Ptr,
    write: unsafe extern "C" fn(i32, Ptr, Ptr),
) {
    let Some(pool) = (unsafe { checked(pool, id, true) }) else {
        return;
    };
    let Some(k) = pool.part() else {
        unsafe { write(pool.host_base(true) + id, tex, view) };
        return;
    };
    for submit in [false, true] {
        // Always acquire the submission lock first on a move. Recheck the
        // range after reacquiring the registry as another thread may grow it.
        if submit {
            unsafe { feo_nvn_lock_submit(1) };
        }
        let mut registry = registration_lock();
        let reach = registry.reach(k, id, pool.count, submit);
        if let Reach::Slot(slot) = reach {
            unsafe { write(slot, tex, view) };
        }
        drop(registry);
        if submit {
            unsafe { feo_nvn_lock_submit(0) };
        }
        match reach {
            Reach::NeedSubmit => continue,
            Reach::Slot(_) => return,
            Reach::Full => break,
        }
    }
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        unsafe {
            dm_log(c"[dm] [RED] texture descriptor table has no room for ID %d of a pool of %d entries: dropped".as_ptr(), id, pool.count)
        };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTexturePoolRegisterTexture(
    pool: *const Pool,
    id: i32,
    tex: Ptr,
    view: Ptr,
) {
    unsafe { register(pool, id, tex, view, mtl_reg_tex) };
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTexturePoolRegisterImage(
    pool: *const Pool,
    id: i32,
    tex: Ptr,
    view: Ptr,
) {
    unsafe { register(pool, id, tex, view, mtl_reg_image) };
}

unsafe fn sampler(pool: *const Pool, id: i32, sampler: Ptr) {
    if let Some(pool) = unsafe { checked(pool, id, false) } {
        // Both sampler and sampler builder hold samp_par at byte eight.
        unsafe { mtl_reg_samp(pool.host_base(false) + id, sampler.byte_add(8)) };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnSamplerPoolRegisterSampler(pool: *const Pool, id: i32, s: Ptr) {
    unsafe { sampler(pool, id, s) };
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnSamplerPoolRegisterSamplerBuilder(pool: *const Pool, id: i32, s: Ptr) {
    unsafe { sampler(pool, id, s) };
}

macro_rules! pool_api {
    ($texture:literal, $init:ident, $fini:ident, $mem:ident, $off:ident, $size:ident, $label:ident) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $init(pool: *mut Pool, memory: Ptr, offset: i64, count: i32) -> u8 {
            unsafe { initialize(pool, memory, offset, count, $texture) }
        }
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $fini(pool: *mut Pool) {
            unsafe { finalize(pool, $texture) }
        }
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $mem(pool: *const Pool) -> Ptr {
            unsafe { pool.read_unaligned().memory }
        }
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $off(pool: *const Pool) -> i64 {
            unsafe { pool.read_unaligned().offset }
        }
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $size(pool: *const Pool) -> i32 {
            unsafe { pool.read_unaligned().count }
        }
        #[unsafe(no_mangle)]
        extern "C" fn $label(_: *mut Pool, _: *const c_char) {}
    };
}

pool_api!(
    true,
    h_nvnTexturePoolInitialize,
    h_nvnTexturePoolFinalize,
    h_nvnTexturePoolGetMemoryPool,
    h_nvnTexturePoolGetMemoryOffset,
    h_nvnTexturePoolGetSize,
    h_nvnTexturePoolSetDebugLabel
);
pool_api!(
    false,
    h_nvnSamplerPoolInitialize,
    h_nvnSamplerPoolFinalize,
    h_nvnSamplerPoolGetMemoryPool,
    h_nvnSamplerPoolGetMemoryOffset,
    h_nvnSamplerPoolGetSize,
    h_nvnSamplerPoolSetDebugLabel
);
