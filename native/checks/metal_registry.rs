// Synthetic events drive identical extracted renderer paths in both binaries.
#[cfg(feo_port)]
#[path = "../border.rs"]
mod border;
#[cfg(feo_port)]
#[path = "../metal_helpers.rs"]
mod metal_helpers;
#[cfg(feo_port)]
#[path = "../metal_registry.rs"]
mod metal_registry;
use std::{
    ffi::c_void,
    ptr,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};

unsafe extern "C" {
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    static g_ser_gen: AtomicU64;
    static g_prun_gen: AtomicU64;
    static g_cur_frame: AtomicU64;
    static g_sub_open: AtomicU64;
    static g_fence: AtomicU64;
    static mut g_sub_serial: u64;
    fn fixture_texture(
        id: i32,
        serial: u64,
        pool: usize,
        addr: usize,
        len: usize,
        target: i32,
        flags: i32,
        view: i32,
    ) -> i32;
    fn fixture_sample(id: i32, span: i32, transient: i32, stale: i32);
    fn fixture_finalize(pool: usize);
    fn fixture_sampler(id: i32, mask: u32);
    fn fixture_digest() -> u64;
    fn mtl_reg_tex_gone(id: i32);
    fn mtl_unreg_tex_range(base: i32, count: i32);
    fn mtl_reg_samp(id: i32, p: *const [u32; 10]);
    fn mtl_unreg_samp_range(base: i32, count: i32);
    fn treg_sampled_pkg_add(id: i32);
    fn treg_sampled_pkg_del(id: i32);
    fn treg_sampled_pkg_notes(full: i32);
    fn treg_sparse_notes();
    fn treg_retire_serial(serial: u64);
    fn treg_drop_serial_views(serials: *const u64, n: u32);
    fn treg_ghost_touch_sub();
    fn treg_finish_submission();
    fn ser_sync();
}

#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_now() -> u64 {
    unsafe { g_cur_frame.load(Relaxed) }
}
#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_log_now() -> u64 {
    nvn_dirty_now()
}
#[unsafe(no_mangle)]
extern "C" fn nvn_sparse_gen() -> u64 {
    nvn_dirty_now() / 2
}
#[unsafe(no_mangle)]
extern "C" fn nvn_sparse_shadow_gen() -> u64 {
    nvn_dirty_now() / 3
}
#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_sparse_writes() -> u64 {
    nvn_dirty_now() / 5
}
#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_sparse_log_now() -> u64 {
    nvn_dirty_now() / 7
}
#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_since_span(
    _span: *const c_void,
    _addr: usize,
    _len: usize,
    stamp: u64,
) -> i32 {
    i32::from((stamp ^ nvn_dirty_now()) & 3 != 0)
}
unsafe fn pages(cursor: *mut u64, out: *mut usize, max: usize, generation: u64) -> i32 {
    if unsafe { cursor.replace(generation) } == generation {
        return 0;
    }
    if generation.is_multiple_of(29) {
        return -1;
    }
    let n = (generation as usize * 37) % (max + 1);
    for i in 0..n {
        unsafe {
            out.add(i)
                .write(0x1000000 + ((i % 91 * 859 + generation as usize) % 1024) * 16384)
        }
    }
    n as i32
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_dirty_log_take(cursor: *mut u64, out: *mut usize, max: usize) -> i32 {
    unsafe { pages(cursor, out, max, nvn_dirty_now()) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_dirty_sparse_log_take(
    cursor: *mut u64,
    out: *mut usize,
    max: usize,
) -> i32 {
    unsafe { pages(cursor, out, max, nvn_dirty_sparse_log_now()) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn sp_dedup_blks(pages: *const usize, n: i32, blocks: *mut u64) -> i32 {
    for i in 0..n as usize {
        unsafe { blocks.add(i).write((*pages.add(i) >> 16) as u64) }
    }
    n
}
unsafe fn ranges(cursor: *mut u64, out: *mut [u64; 2], max: usize, generation: u64) -> i32 {
    if unsafe { cursor.replace(generation) } == generation {
        return 0;
    }
    if generation.is_multiple_of(31) {
        return -1;
    }
    let n = if generation.is_multiple_of(43) {
        max
    } else {
        (generation as usize * 7) % 17
    };
    for i in 0..n {
        let lo = 0x1000000 + ((i as u64 * 257 + generation) % 1024) * 16384;
        let len = if generation.is_multiple_of(19) {
            1 << 27
        } else {
            (i % 6) as u64 * 65536
        };
        unsafe { out.add(i).write([lo, lo + len]) }
    }
    n as i32
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_dirty_add_take(cursor: *mut u64, out: *mut [u64; 2], max: usize) -> i32 {
    unsafe { ranges(cursor, out, max, nvn_dirty_now()) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_sparse_notes(cursor: *mut u64, out: *mut [u64; 2], max: i32) -> i32 {
    unsafe { ranges(cursor, out, max as usize, nvn_sparse_gen()) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_sparse_shadow_notes(
    cursor: *mut u64,
    out: *mut [u64; 2],
    max: i32,
) -> i32 {
    unsafe { ranges(cursor, out, max as usize, nvn_sparse_shadow_gen()) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn prun_notes_take(
    cursor: *mut u64,
    out: *mut [u64; 2],
    _objects: *mut *const c_void,
    nb: *mut i32,
    max: i32,
) -> i32 {
    unsafe {
        let n = ranges(cursor, out, max as usize, g_prun_gen.load(Relaxed));
        *nb = n;
        n
    }
}

fn round(seed: usize, check: bool) -> u64 {
    unsafe {
        let frame = seed as u64 + 1;
        g_cur_frame.store(frame, Relaxed);
        g_prun_gen.store(frame / 4, Relaxed);
        g_sub_serial = frame;
        g_sub_open.store(if seed & 1 == 0 { frame } else { 0 }, Relaxed);
        g_fence.store(frame - 1, Relaxed);
        let mut result = 0u64;
        for i in 0..480 {
            let x = seed * 659 + i * 379;
            let id = if i == 479 {
                1025 + (seed % 32) as i32
            } else {
                i as i32
            };
            let pool = if i < 90 { 1 } else { x % 13 };
            let serial = (x % 157) as u64;
            let target = [1, 2, 7, 10][x % 4];
            let view = if x.is_multiple_of(7) { 7 } else { -1 };
            let addr = match x % 101 {
                0 => 0,
                1 => usize::MAX - 400,
                _ => 0x1000000 + (x % 1024) * 16384,
            };
            let n = [
                0,
                1,
                16384,
                65536,
                262144,
                262145,
                410000,
                1 << 24,
                (1 << 24) + 1,
            ][x % 9];
            let put =
                || fixture_texture(id, serial, pool, addr, n, target, (x & 0x54) as i32, view);
            let code = put();
            result = result.wrapping_mul(33).wrapping_add(code as u64);
            if x.is_multiple_of(17) {
                assert_eq!(put(), 1)
            }
            fixture_sample(
                id,
                i32::from(!x.is_multiple_of(13)),
                i32::from(i < 120),
                i32::from(x.is_multiple_of(47)),
            );
            if x.is_multiple_of(23) {
                treg_sampled_pkg_del(id);
                treg_sampled_pkg_add(id)
            }
            if x.is_multiple_of(101) {
                mtl_reg_tex_gone(id);
                assert_eq!(put(), 1)
            }
            let mut param = [0u32; 10];
            param[0] = 0x04040000;
            param[1] = 4;
            param[2] = x as u32;
            param[6] = 0.3f32.to_bits();
            mtl_reg_samp(id, &param);
            fixture_sampler(id, [1, 3, 15, 16, 48, 63][x % 6]);
            mtl_reg_samp(id, &param);
            if x.is_multiple_of(17) {
                mtl_reg_samp(id, ptr::null())
            }
        }
        treg_sampled_pkg_notes(i32::from(seed.is_multiple_of(11)));
        treg_sampled_pkg_notes(0);
        treg_sparse_notes();
        treg_sparse_notes();
        treg_ghost_touch_sub();
        if check {
            result ^= fixture_digest()
        }
        g_ser_gen.fetch_add(
            if seed.is_multiple_of(37) {
                32769
            } else {
                1 + frame % 23
            },
            Relaxed,
        );
        ser_sync();
        treg_retire_serial(frame % 157);
        treg_drop_serial_views([frame % 157, 1, 27].as_ptr(), 3);
        treg_finish_submission();
        fixture_finalize(1 + seed % 3);
        let base = (seed % 131) as i32 - 68;
        let count = if seed.is_multiple_of(19) {
            i32::MAX
        } else {
            (seed % 521) as i32
        };
        mtl_unreg_tex_range(base, count);
        mtl_unreg_samp_range(base, count);
        if check {
            result ^= fixture_digest()
        }
        mtl_unreg_tex_range(-1, i32::MAX);
        mtl_unreg_samp_range(0, i32::MAX);
        if check {
            result ^= fixture_digest()
        }
        result
    }
}
fn main() {
    if let Some(name) = std::env::args().nth(1) {
        const CLOCK_THREAD_CPUTIME_ID: u32 = 16;
        let cpu_ns = || unsafe { clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID) };
        let mut times = Vec::new();
        for i in 0..17 {
            let start = cpu_ns();
            for n in 0..64 {
                std::hint::black_box(round(i * 64 + n, false));
            }
            times.push((cpu_ns() - start) / 64);
        }
        times.sort_unstable();
        println!(
            "{name} median {} thread CPU ns per 480-descriptor round",
            times[8]
        );
    } else {
        for n in 0..256 {
            println!("{n} {:016x}", round(n, true))
        }
    }
}
