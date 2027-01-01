// Replay the same synthetic clock and transfer the same retained Foundation
// objects through the original CAMetalDisplayLink delegate and the Rust port.
// A presentation with a nonzero pin either hands it off or releases it.
#[cfg(port)]
#[path = "../metal_m8_link.rs"]
mod link;
#[cfg(port)]
#[path = "../pacing.rs"]
mod pacing;
#[cfg(port)]
#[path = "../renderer.rs"]
mod renderer;

use std::ffi::{CStr, c_char, c_void};
use std::ptr::null_mut;

type Id = *mut c_void;
#[repr(C)]
struct Item {
    texture: [u64; 15],
    serial: u64,
    src: Id,
    period: f64,
    frame: u64,
    crop: [i32; 4],
    queued: f64,
    event: u64,
    snap: u64,
    submit: u64,
    generated: u64,
    other: Id,
    flags: u32,
}
#[repr(C)]
#[derive(Debug)]
struct Range(f32, f32, f32);

unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Id;
    fn objc_msgSend();
    fn objc_storeStrong(slot: *mut Id, object: Id);
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    fn CFRelease(value: *const c_void);
    fn CFRetain(value: *const c_void) -> *const c_void;
    fn CFGetRetainCount(value: Id) -> i64;
    fn pthread_join(thread: Id, result: *mut Id) -> i32;
    fn pthread_mutex_lock(mu: Id) -> i32;
    fn pthread_mutex_unlock(mu: Id) -> i32;
    fn pthread_cond_timedwait_relative_np(cv: Id, mu: Id, delay: *const [i64; 2]) -> i32;
    static mut g_pq_mu: [u64; 8];
    static mut g_pq_cv: [u64; 6];
    static mut g_link_th: Id;
    static mut g_link_th_valid: i32;
    static mut g_test_link_hold: i32;
    fn link_sync();
    fn link_range(mode: i32) -> Range;
    fn link_latency() -> i32;
    fn present_start();
    fn mtl_set_fstep_fine(on: i32);
    fn mtl_set_vrr_fps(fps: i32);
    fn mtl_set_present_cap_fps(fps: i32);
    fn mtl_set_present_suspended(on: i32);
    fn mtl_present_discard(on: i32);
    fn mtl_drop_queued_presents();

    static mut g_pq: [Item; 8];
    static mut g_pq_in: u64;
    static mut g_pq_read: u64;
    static mut g_pq_done: u64;
    static mut g_dm_present_link: i32;
    static mut g_link: Id;
    static mut g_link_started: i32;
    static mut g_link_owns_layer: i32;
    static mut g_link_mode: i32;
    static mut g_link_applied: i32;
    static mut g_link_vperiod: f64;
    static mut g_link_vhalf: f64;
    static mut g_link_drain_on: i32;
    static mut g_link_latch_on: i32;
    static mut g_link_drain_req: i32;
    static mut g_link_latch_late_gpu: u64;
    static mut g_link_latched: u64;
    static mut g_link_latch_exits: u64;
    static mut g_link_latch_out: u64;
    static mut g_link_latch_misses: u32;
    static mut g_link_held: u64;
    static mut g_link_dropped: u64;
    static mut g_link_empty: u64;
    static mut g_link_hold_until: f64;
    static mut g_link_hold_tick: u64;
    static mut g_link_tick_n: u64;
    static mut g_link_tick_ns: u64;
    static mut g_link_waiter: u64;
    static mut g_link_waiter_end: i32;
    static mut g_link_blocked_ns: u64;
    static mut g_link_probe_pending: i32;
    static mut g_link_probe_at: u64;
    static mut g_present_latency: i32;
    static mut g_present_link_env: i32;
    static mut g_present_stop: i32;
    static mut g_present_started: i32;
    static mut g_present_th: Id;
    static mut g_present_cap_fps: i32;
    static mut g_vrr_active_fps: i32;
    static mut g_vrr_no_link: i32;
    static mut g_covered: i32;
    static mut g_stall_t0: u64;
    static mut g_rescue_mode: i32;
    static mut g_rescue_back_at: u64;
    static mut g_fg_owed: i32;
    static mut g_fg_shown: u64;
    static mut g_fg_late: u64;
    static mut g_fg_steady: i32;
    static mut g_fg_paused_late: u64;
    static mut g_fg_paused_behind: u64;
    static mut feo_gpu_frames: [[u64; 70]; 1024];
}

macro_rules! send {
    ($obj:expr, $name:literal $(, $ty:ty => $arg:expr)*; $ret:ty) => {{
        let invoke: unsafe extern "C" fn(Id, Id $(, $ty)*) -> $ret =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        invoke($obj, sel_registerName($name.as_ptr()) $(, $arg)*)
    }};
}
unsafe fn new(class: &CStr) -> Id {
    unsafe { send!(objc_getClass(class.as_ptr()), c"new"; Id) }
}

// Only the classic presentation thread runs concurrently. It is joined
// before changing any inputs or inspecting the resulting state.
static mut STEP: u64 = 0;
static mut HZ: i32 = 60;
static mut FPS: i32 = 60;
static mut MATCH: i32 = 0;
static mut TEXTURE: Id = null_mut();
static mut CLASSIC: bool = false;
static mut LAYER: bool = false;
#[unsafe(no_mangle)]
extern "C" fn now_ns() -> u64 {
    unsafe { 1_000_000_000 + STEP * 16_666_667 }
}
#[unsafe(no_mangle)]
extern "C" fn CACurrentMediaTime() -> f64 {
    now_ns() as f64 / 1e9
}
#[unsafe(no_mangle)]
extern "C" fn front_window_covered() -> i32 {
    unsafe { i32::from(STEP.is_multiple_of(17)) }
}
#[unsafe(no_mangle)]
extern "C" fn front_screen_variable_refresh() -> i32 {
    unsafe { i32::from(STEP & 8 != 0) }
}
#[unsafe(no_mangle)]
extern "C" fn front_fullscreen() -> i32 {
    unsafe { i32::from(STEP & 4 != 0) }
}
#[unsafe(no_mangle)]
extern "C" fn front_screen_max_fps() -> i32 {
    unsafe { HZ }
}
#[unsafe(no_mangle)]
extern "C" fn front_screen_match(rate: i32) {
    unsafe { MATCH = rate }
}
#[unsafe(no_mangle)]
extern "C" fn front_metal_layer() -> Id {
    unsafe { if LAYER { TEXTURE } else { null_mut() } }
}
#[unsafe(no_mangle)]
extern "C" fn mtl_snap_on() -> i32 {
    unsafe { i32::from(STEP & 64 != 0) }
}
#[unsafe(no_mangle)]
extern "C" fn fg_on() -> i32 {
    unsafe { i32::from(STEP & 16 != 0) }
}
#[unsafe(no_mangle)]
extern "C" fn mtl_fps_target() -> i32 {
    unsafe { FPS }
}
#[unsafe(no_mangle)]
extern "C" fn mtl_tex_unpin(serial: u64) {
    println!("unpin {serial}");
}
#[unsafe(no_mangle)]
extern "C" fn snap_commit_wait(v: u64) {
    println!("snap {v}");
}
#[unsafe(no_mangle)]
extern "C" fn sub_commit_wait(v: u64) {
    println!("submit {v}");
}
#[unsafe(no_mangle)]
extern "C" fn present_ring_free() {
    println!("free");
}
#[unsafe(no_mangle)]
extern "C" fn gpu_keep_wake() {
    println!("wake");
}
#[unsafe(no_mangle)]
extern "C" fn pres_seen(ticket: u64, time: f64) {
    println!("seen {ticket} {time}");
}
#[unsafe(no_mangle)]
unsafe extern "C" fn present_now(
    source: Id,
    serial: u64,
    period: f64,
    frame: u64,
    ticket: u64,
    crop: *const i32,
    event: u64,
    flags: u32,
    drawable: Id,
    target: f64,
    latch: f64,
    snap: u64,
    pin: u64,
    handed: *mut i32,
) -> i32 {
    unsafe {
        assert_eq!(source, { TEXTURE });
        let crop = std::slice::from_raw_parts(crop, 4);
        println!(
            "show {serial} {period} {frame} {ticket} {crop:?} {event} {flags} {} {target} {latch} {snap} {pin}",
            drawable.is_null()
        );
        if !handed.is_null() {
            *handed = i32::from(ticket.is_multiple_of(3));
        }
        if CLASSIC && ticket == g_pq_in {
            g_present_stop = 1;
        }
        i32::from(!ticket.is_multiple_of(11))
    }
}
unsafe fn enqueue(n: u64) {
    unsafe {
        for _ in 0..n {
            assert!(g_pq_in - g_pq_read < 8);
            let i = g_pq_in;
            let generated = !i.is_multiple_of(3);
            g_pq[(i & 7) as usize] = Item {
                texture: [0; 15],
                serial: (if i.is_multiple_of(13) { 1 << 62 } else { 0 }) + i + 1,
                src: CFRetain(TEXTURE).cast_mut(),
                period: 1.0 / [30.0, 60.0, 30.0, 20.0, 40.0, 120.0, 24.0][i as usize % 7],
                frame: i,
                crop: [i as i32, 1, 24, 48],
                queued: CACurrentMediaTime() - (i % 5) as f64 / 100.0,
                event: if i.is_multiple_of(13) { i } else { 0 },
                snap: i * 3,
                submit: i * 5,
                generated: if generated { i + 900_000 } else { 0 },
                other: if generated {
                    CFRetain(TEXTURE).cast_mut()
                } else {
                    null_mut()
                },
                flags: (i % 8) as u32,
            };
            let gpu = &mut feo_gpu_frames[(i % 1024) as usize];
            gpu[0] = i + 1;
            gpu[3] = now_ns() + i % 2 * 2_000_000;
            gpu[69] = (i % 2) << 32;
            g_pq_in += 1;
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn test_wait(_: Id, _: Id, _: Id) -> i32 {
    unsafe {
        if STEP.is_multiple_of(3) {
            60
        } else {
            enqueue(1);
            0
        }
    }
}

unsafe fn modes() {
    unsafe {
        let link = new(c"SilentDisplayLink");
        g_link_started = 1;
        for i in 0..4096 {
            STEP = i;
            HZ = [0, 24, 30, 48, 60, 75, 90, 120, 144, 165, 240][i as usize % 11];
            FPS = [30, 60, 40, 120][i as usize % 4];
            g_present_latency = (i % 7) as i32 - 3;
            g_present_link_env = ((i >> 7) & 1) as i32;
            g_link_drain_on = ((i >> 5) & 1) as i32;
            g_dm_present_link = [0, 1, 1, 2, 3, -1, 1, 2, 1][i as usize % 9];
            g_rescue_mode = if i % 5 == 0 { 1 } else { 0 };
            g_rescue_back_at = now_ns() + i % 2;
            g_stall_t0 = now_ns() - 17;
            g_link_probe_pending = i32::from(i % 3 == 0);
            mtl_set_fstep_fine((i % 3) as i32);
            mtl_set_vrr_fps((i % 97) as i32 - 60);
            mtl_set_present_cap_fps((i % 83) as i32 - 7);
            objc_storeStrong(&raw mut g_link, link);
            let r = link_range((i % 3 + 1) as i32);
            link_sync();
            let latency = link_latency();
            let writes = send!(link, c"latencyWrites"; usize);
            let requested = send!(link, c"preferredFrameRateRange"; Range);
            println!(
                "mode {i} {r:?} {requested:?} {latency} {writes} {:?} {:?}",
                [
                    g_dm_present_link,
                    g_link_applied,
                    g_link_mode,
                    g_vrr_no_link,
                    g_rescue_mode,
                    g_covered,
                    g_present_cap_fps,
                    g_vrr_active_fps,
                    MATCH,
                    i32::from(g_link.is_null())
                ],
                (
                    g_link_tick_ns,
                    g_link_probe_at,
                    g_stall_t0,
                    g_link_vperiod,
                    g_link_vhalf
                )
            );
        }
        objc_storeStrong(&raw mut g_link, null_mut());
        CFRelease(link);
    }
}

unsafe fn callbacks() {
    unsafe {
        let delegate = new(c"NvMetalDisplayLinkDelegate");
        let update = new(c"FakeLinkUpdate");
        send!(update, c"setDrawable:", Id => TEXTURE; ());
        g_link_owns_layer = 1;
        g_dm_present_link = 1;
        g_link_latch_on = 1;
        g_link_drain_on = 1;
        g_link_blocked_ns = 9_000_000;
        g_covered = 0;
        g_vrr_no_link = 0;
        for i in 1..=4096 {
            STEP = i;
            g_rescue_mode = i32::from(i % 89 == 0);
            HZ = [60, 120, 60, 144, 24, 48, 165][(i / 137) as usize % 7];
            g_link_mode = [1, 1, 2, 3][(i / 191) as usize % 4];
            link_range(g_link_mode);
            g_link_waiter = if i % 4 == 2 { 0 } else { g_link_tick_n + 1 };
            g_link_waiter_end = i32::from(i % 7 == 0);
            g_link_latch_late_gpu += u64::from(i % 37 == 0);
            if i % 101 == 0 {
                mtl_present_discard(1);
                mtl_present_discard(0);
            }
            mtl_set_present_suspended(i32::from(i % 53 == 0));
            let backlog = g_pq_in - g_pq_read;
            let n = if i % 47 == 0 {
                6
            } else {
                u64::from(i % 13 < 7)
            };
            enqueue(n.min(8 - backlog));
            let cb = CACurrentMediaTime();
            send!(update, c"setTargetTimestamp:", f64 => cb + 0.016; ());
            send!(update, c"setTargetPresentationTimestamp:", f64 => cb + 0.05; ());
            send!(delegate, c"metalDisplayLink:needsUpdate:", Id => null_mut(), Id => update; ());
            println!(
                "tick {i} {:?} {:?} {:?} {}",
                [
                    g_pq_in,
                    g_pq_read,
                    g_pq_done,
                    g_link_tick_n,
                    g_link_hold_tick,
                    g_link_held,
                    g_link_dropped,
                    g_link_empty,
                    g_link_latched,
                    g_link_latch_exits,
                    g_link_latch_out
                ],
                [g_fg_shown, g_fg_late, g_fg_paused_late, g_fg_paused_behind],
                (
                    g_fg_owed,
                    g_fg_steady,
                    g_link_latch_misses,
                    g_link_drain_req,
                    g_link_hold_until
                ),
                CFGetRetainCount(TEXTURE)
            );
        }
        mtl_drop_queued_presents();
        CFRelease(update);
        CFRelease(delegate);
    }
}

unsafe fn classic() {
    unsafe {
        CLASSIC = true;
        g_link_owns_layer = 0;
        mtl_set_present_suspended(0);
        for i in 0..256 {
            STEP = i;
            HZ = [24, 30, 60, 90][i as usize % 4];
            g_present_stop = 0;
            enqueue(1 + i % 8);
            present_start();
            assert_eq!(pthread_join(g_present_th, null_mut()), 0);
            g_present_started = 0;
            assert!(g_pq_read == g_pq_in && g_pq_done == g_pq_in);
            println!(
                "classic {i} {:?}",
                (g_pq_done, g_link_dropped, CFGetRetainCount(TEXTURE))
            );
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    unsafe {
        let pool = objc_autoreleasePoolPush();
        TEXTURE = new(c"NSObject");
        let baseline = CFGetRetainCount(TEXTURE);
        modes();
        lifecycle();
        callbacks();
        classic();
        objc_autoreleasePoolPop(pool);
        assert_eq!(CFGetRetainCount(TEXTURE), baseline);
        CFRelease(TEXTURE);
    }
    0
}
// A live CFRunLoop, the engine's silent link and no actual drawable. Make
// sure invalidation, probation and the ownership handoff finish on each mode.
unsafe fn await_link(start: bool) {
    unsafe {
        let mu = (&raw mut g_pq_mu).cast();
        let cv = (&raw mut g_pq_cv).cast();
        assert_eq!(pthread_mutex_lock(mu), 0);
        while if start {
            g_link.is_null()
        } else {
            g_link_started != 0
        } {
            assert_eq!(pthread_cond_timedwait_relative_np(cv, mu, &[3, 0]), 0);
        }
        assert_eq!(pthread_mutex_unlock(mu), 0);
    }
}
unsafe fn lifecycle() {
    unsafe {
        LAYER = true;
        g_link_started = 0;
        g_link_owns_layer = 0;
        g_link_applied = 0;
        g_present_link_env = 1;
        g_rescue_mode = 0;
        for i in 0..256 {
            STEP = 17 * i + 1;
            HZ = [60, 120, 144, 165][i as usize % 4];
            g_present_latency = (i % 5) as i32 - 1;
            g_dm_present_link = (i % 2) as i32 + 1;
            g_link_probe_pending = i32::from(i % 3 != 0);
            g_link_probe_at = 0;
            g_test_link_hold = i32::from(i % 7 != 0);
            link_sync();
            await_link(true);
            let held = CFRetain(g_link).cast_mut();
            assert!(g_link_owns_layer != 0 && g_link_probe_pending == 0);
            let range = send!(held, c"preferredFrameRateRange"; Range);
            let latency = send!(held, c"preferredFrameLatency"; f32);
            let paused = send!(held, c"paused"; bool);
            println!("start {i} {range:?} {latency} {paused} {}", {
                g_link_probe_at
            });
            if i % 3 != 0 {
                link_sync();
            }
            g_dm_present_link = 0;
            link_sync();
            await_link(false);
            assert!(g_link.is_null() && g_link_owns_layer == 0 && g_link_probe_at == 0);
            assert!(send!(held, c"invalidated"; bool));
            CFRelease(held);
        }
        assert_eq!(pthread_join(g_link_th, null_mut()), 0);
        g_link_th_valid = 0;
        LAYER = false;
    }
}
