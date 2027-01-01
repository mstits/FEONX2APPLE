// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// Frame accounting for QueuePresentTexture. The frame counter advances in
// dump_frame, after collection. GPU readings belong to the frame eight
// presents earlier, while the CPU work interval begins at complete().
use core::{
    ffi::{CStr, c_char, c_void},
    mem,
    sync::atomic::{AtomicU64, Ordering::SeqCst},
};
use std::sync::{LazyLock, Mutex};

const FUNCTIONS: usize = 743;
const WINDOW: usize = 300;
const GPU_HISTORY: usize = 1024;
const GPU_DELAY: u64 = 8;
const NS_PER_MS: f64 = 1_000_000.0;
const MIB: f64 = 1_048_576.0;

// These counters also belong to the C queue, sync and acquire paths. The
// timing summary and thermal sampler still read the original host rings.
#[repr(C)]
struct Shared {
    nvn: *const AtomicU64,
    sync: *const AtomicU64,
    acquire: *const AtomicU64,
    queue: *const AtomicU64,
    wall: *const AtomicU64,
    cpu: *const AtomicU64,
    instructions: *const AtomicU64,
    samples: *mut [f64; WINDOW],
    counts: *mut u32,
    gpu: *mut f64,
    gpu_count: *mut u64,
}

#[repr(C)]
struct Timebase {
    numer: u32,
    denom: u32,
}

unsafe extern "C" {
    static feo_nvn_ps_storage: Shared;
    static mut g_t0_ns: u64;
    static mut nvn_real: [*mut c_void; FUNCTIONS];
    static nvn_names: [*const c_char; FUNCTIONS];
    static nvn_prof_ticks: [AtomicU64; FUNCTIONS];

    fn now_ns() -> u64;
    fn dm_nvn_frame_count() -> u64;
    fn dm_log(format: *const c_char, ...);
    fn dm_longframe_note(message: *const c_char);
    fn snprintf(out: *mut c_char, len: usize, format: *const c_char, ...) -> i32;
    fn getenv(name: *const c_char) -> *mut c_char;
    fn mach_timebase_info(info: *mut Timebase) -> i32;
    fn pthread_equal(first: *mut c_void, second: *mut c_void) -> i32;

    fn feo_nvn_present_row(frame: u64, name: *const c_char, value: f64);
    fn feo_nvn_present_interval(window: *const c_void) -> i32;
    fn feo_nvn_present_record() -> i32;
    fn feo_nvn_ps_thread_ns(thread: *mut usize) -> u64;
    fn feo_nvn_ps_usage(seconds: *mut u64, microseconds: *mut u64);

    fn mtl_stats(passes: *mut u64, draws: *mut u64);
    fn mtl_bw(load: *mut u64, store: *mut u64, full_rw: *mut u64);
    fn mtl_udc_saved_bytes() -> u64;
    fn mtl_args_stats(encoded: *mut u64, reused: *mut u64, patched: *mut u64);
    fn mtl_use_stats(calls: *mut u64, skipped: *mut u64);
    fn nvn_dirty_stats(faults: *mut u64, preps: *mut u64);
    fn nvn_dirty_mp_stats(calls: *mut u64, pages: *mut u64, ns: *mut u64);
    fn mtl_pkg_stats(uploads: *mut u64, reuploads: *mut u64);
    fn mtl_upload_ns_take() -> u64;
    fn mtl_upload_gpu_ns_take() -> u64;
    fn mtl_upload_bytes() -> u64;
    fn mtl_drawable_ns_take() -> u64;
    fn mtl_create_stats(libraries: *mut u64, pipelines: *mut u64);
    fn mtl_create_ns(libraries: *mut u64, pipelines: *mut u64);
    fn mtl_hybrid_stats(draws: *mut u64, made: *mut u64, none: *mut u64);
    fn mtl_gpu_ms(frame: u64) -> f64;
    fn mtl_ab_gpu(frame: u64, gpu: f64, elapsed: f64);
    fn mtl_gpu_span(frame: u64, begin: *mut u64, end: *mut u64) -> i32;
    fn mtl_gpu_queue_ms(frame: u64) -> f64;
}

#[inline]
fn row(frame: u64, label: &CStr, value: f64) {
    unsafe { feo_nvn_present_row(frame, label.as_ptr(), value) };
}

#[inline]
fn delta(current: u64, previous: &mut u64) -> u64 {
    current.wrapping_sub(mem::replace(previous, current))
}

#[inline]
fn millis(ns: u64) -> f64 {
    ns as f64 / NS_PER_MS
}

#[inline]
fn since_start() -> f64 {
    unsafe { now_ns().wrapping_sub(g_t0_ns) as f64 / 1e9 }
}

#[inline]
fn take(counter: *const AtomicU64) -> u64 {
    unsafe { (*counter).swap(0, SeqCst) }
}

impl Shared {
    fn push(&self, kind: usize, value: f64) {
        unsafe {
            let count = self.counts.add(kind);
            let slot = (*count as usize) % WINDOW;
            *count = (*count).wrapping_add(1);
            (*self.samples.add(kind))[slot] = value;
        }
    }

    fn heat_sample(&self, gpu_ms: f64) {
        unsafe {
            let count = *self.gpu_count;
            *self.gpu_count = count.wrapping_add(1);
            *self.gpu.add(count as usize % GPU_HISTORY) = gpu_ms;
        }
    }

    // No frame or work interval exists until the second presentation.
    fn reset(&self) {
        for counter in [
            self.nvn,
            self.sync,
            self.acquire,
            self.queue,
            self.wall,
            self.cpu,
            self.instructions,
        ] {
            unsafe { (*counter).store(0, SeqCst) };
        }
        unsafe {
            mtl_upload_ns_take();
            mtl_upload_gpu_ns_take();
            mtl_drawable_ns_take();
        }
    }
}

// Keep the profiling accumulator in static storage, off the presenting
// thread's stack. Profiling is opt-in and the normal path does no scan.
struct Profile {
    submit: usize,
    timebase: Timebase,
    ticks: [u64; FUNCTIONS],
}

static PROFILE: Mutex<Profile> = Mutex::new(Profile {
    submit: usize::MAX,
    timebase: Timebase { numer: 0, denom: 0 },
    ticks: [0; FUNCTIONS],
});

impl Profile {
    fn ms(&self, ticks: u64) -> f64 {
        let ns =
            ticks.wrapping_mul(u64::from(self.timebase.numer)) / u64::from(self.timebase.denom);
        millis(ns)
    }

    fn summary(&mut self) {
        let mut line = [0; 1024];
        let mut offset = 0;
        for _ in 0..5 {
            // Resolve equal totals in the same order as the NVN slot table.
            let mut best = 0;
            for i in 1..FUNCTIONS {
                if self.ticks[i] > self.ticks[best] {
                    best = i;
                }
            }
            if self.ticks[best] == 0 {
                break;
            }
            let room = line.len() - offset;
            let written = unsafe {
                snprintf(
                    line.as_mut_ptr().add(offset),
                    room,
                    c" %s %.2f ms;".as_ptr(),
                    nvn_names[best].add(3),
                    self.ms(self.ticks[best]),
                )
            };
            if written < 0 || written as usize >= room {
                break;
            }
            offset += written as usize;
            self.ticks[best] = 0;
        }
        unsafe {
            dm_log(
                c"[dm] [nvn] translation layer top 5 by time (sum over the last 300 frames):%s"
                    .as_ptr(),
                line.as_ptr(),
            );
        }
        self.ticks.fill(0);
    }

    fn collect(&mut self, shared: &Shared) {
        if self.timebase.denom == 0 {
            unsafe { mach_timebase_info(&mut self.timebase) };
        }
        if self.submit == usize::MAX {
            self.submit = unsafe { &nvn_names }
                .iter()
                .position(|&p| unsafe { CStr::from_ptr(p) } == c"nvnQueueSubmitCommands")
                .unwrap_or(FUNCTIONS);
        }
        let (mut recording, mut submitting) = (0u64, 0);
        for (i, counter) in unsafe { &nvn_prof_ticks }.iter().enumerate() {
            let ticks = counter.swap(0, SeqCst);
            self.ticks[i] = self.ticks[i].wrapping_add(ticks);
            if i == self.submit {
                submitting = ticks;
            } else {
                recording = recording.wrapping_add(ticks);
            }
        }
        let frame = unsafe { dm_nvn_frame_count() };
        if frame.wrapping_add(1).is_multiple_of(WINDOW as u64) {
            self.summary();
        }
        let (rec, sub) = (self.ms(recording), self.ms(submitting));
        row(frame, c"@rec_ms", rec);
        row(frame, c"@submit_ms", sub);
        shared.push(4, rec);
        shared.push(5, sub);
    }
}

#[derive(Default, Clone, Copy)]
struct Frame {
    number: u64,
    elapsed: f64,
    nvn: f64,
    seconds: f64,
    creation_ms: f64,
    upload_mb: f64,
    upload_ms: f64,
    pipelines: u32,
    libraries: u32,
    uploads: u32,
    reuploads: u32,
    hybrid: u32,
}

impl Frame {
    fn report(&self, gpu: f64) {
        let mut line = [0; 512];
        let fmt = c"frame %llu (%.2f s) whole frame %.1f ms, submit+present %.1f ms, GPU %.1f ms; \
                    new pipelines %u + shader libraries %u, %.1f ms in all; \
                    texture uploads %u first + %u re-uploads, %.1f MB / %.1f ms; draws with a hybrid pipeline %u";
        unsafe {
            snprintf(
                line.as_mut_ptr(),
                line.len(),
                fmt.as_ptr(),
                self.number,
                self.seconds,
                self.elapsed,
                self.nvn,
                gpu,
                self.pipelines,
                self.libraries,
                self.creation_ms,
                self.uploads,
                self.reuploads,
                self.upload_mb,
                self.upload_ms,
                self.hybrid,
            );
            dm_longframe_note(line.as_ptr());
        }
    }
}

#[derive(Default)]
struct History {
    previous: u64,
    passes: u64,
    draws: u64,
    thread: usize,
    thread_cpu: u64,
    process_cpu: u64,
    loaded: u64,
    stored: u64,
    full_passes: u64,
    unwritten: u64,
    encoded: u64,
    reused: u64,
    patched: u64,
    calls: u64,
    skipped: u64,
    faults: u64,
    reuploads: u64,
    protect_calls: u64,
    protect_pages: u64,
    protect_ns: u64,
    libraries: u64,
    pipelines: u64,
    library_ns: u64,
    pipeline_ns: u64,
    uploads: u64,
    replayed: u64,
    uploaded_bytes: u64,
    hybrid: u64,
    frames: [Frame; 16],
    mean_frame: f64,
    mean_gpu: f64,
    log_long: Option<bool>,
}

static PREVIOUS_OUT: AtomicU64 = AtomicU64::new(0);
static HISTORY: LazyLock<Mutex<History>> = LazyLock::new(|| {
    Mutex::new(History {
        mean_frame: 16.7,
        mean_gpu: 8.0,
        ..History::default()
    })
});

impl History {
    fn cpu(&mut self, frame: u64, t0: u64) {
        let mut thread = 0;
        let cpu = unsafe { feo_nvn_ps_thread_ns(&mut thread) };
        let ms = if self.thread_cpu != 0
            && unsafe { pthread_equal(thread as *mut c_void, self.thread as *mut c_void) } != 0
        {
            millis(cpu.wrapping_sub(self.thread_cpu))
        } else {
            -1.0
        };
        row(frame, c"@cpu_ms", ms);
        self.thread = thread;
        self.thread_cpu = cpu;
        let (mut secs, mut micros) = (0, 0);
        unsafe { feo_nvn_ps_usage(&mut secs, &mut micros) };
        let total = secs
            .wrapping_mul(1_000_000_000)
            .wrapping_add(micros.wrapping_mul(1000));
        if self.process_cpu != 0 {
            row(
                frame,
                c"@proc_cpu_ms",
                millis(total.wrapping_sub(self.process_cpu)),
            );
        }
        self.process_cpu = total;
        row(
            frame,
            c"@call_ms",
            millis(t0.wrapping_sub(unsafe { g_t0_ns })),
        );
    }

    fn resources(&mut self, f: u64) {
        let (mut a, mut b, mut c) = (0, 0, 0);
        unsafe { mtl_bw(&mut a, &mut b, &mut c) };
        row(f, c"@rt_load_mb", delta(a, &mut self.loaded) as f64 / MIB);
        row(f, c"@rt_store_mb", delta(b, &mut self.stored) as f64 / MIB);
        row(f, c"@pass_full_rw", delta(c, &mut self.full_passes) as f64);
        let saved = unsafe { mtl_udc_saved_bytes() };
        row(
            f,
            c"@unwritten_dc_mb",
            delta(saved, &mut self.unwritten) as f64 / MIB,
        );

        unsafe { mtl_args_stats(&mut a, &mut b, &mut c) };
        row(f, c"@args_enc", delta(a, &mut self.encoded) as f64);
        row(f, c"@args_reuse", delta(b, &mut self.reused) as f64);
        row(f, c"@args_patch", delta(c, &mut self.patched) as f64);
        unsafe { mtl_use_stats(&mut a, &mut b) };
        row(f, c"@use_call", delta(a, &mut self.calls) as f64);
        row(f, c"@use_skip", delta(b, &mut self.skipped) as f64);

        unsafe { nvn_dirty_stats(&mut a, &mut b) };
        unsafe { mtl_pkg_stats(&mut b, &mut c) };
        row(f, c"@faults", delta(a, &mut self.faults) as f64);
        row(f, c"@reuploads", delta(c, &mut self.reuploads) as f64);
        unsafe { nvn_dirty_mp_stats(&mut a, &mut b, &mut c) };
        row(
            f,
            c"@mprotect_calls",
            delta(a, &mut self.protect_calls) as f64,
        );
        row(
            f,
            c"@mprotect_pages",
            delta(b, &mut self.protect_pages) as f64,
        );
        row(f, c"@mprotect_ms", millis(delta(c, &mut self.protect_ns)));
    }

    fn creations(&mut self, f: u64, elapsed: f64, nvn: f64) {
        let upload_ms = millis(unsafe { mtl_upload_ns_take() });
        row(f, c"@upload_ms", upload_ms);
        row(
            f,
            c"@upload_gpu_ms",
            millis(unsafe { mtl_upload_gpu_ns_take() }),
        );
        let (mut lib, mut pso) = (0, 0);
        unsafe { mtl_create_stats(&mut lib, &mut pso) };
        let libraries = delta(lib, &mut self.libraries);
        let pipelines = delta(pso, &mut self.pipelines);
        row(f, c"@lib_new", libraries as f64);
        row(f, c"@pso_new", pipelines as f64);

        // Upload counters can advance between the resource rows and the
        // long-frame snapshot. Keep an independent baseline for each.
        let (mut lib_ns, mut pso_ns, mut up, mut reup) = (0, 0, 0, 0);
        unsafe { mtl_create_ns(&mut lib_ns, &mut pso_ns) };
        unsafe { mtl_pkg_stats(&mut up, &mut reup) };
        let bytes = unsafe { mtl_upload_bytes() };
        let (mut hybrid, mut made, mut none) = (0, 0, 0);
        unsafe { mtl_hybrid_stats(&mut hybrid, &mut made, &mut none) };
        let creation_ns =
            delta(lib_ns, &mut self.library_ns).wrapping_add(delta(pso_ns, &mut self.pipeline_ns));
        self.frames[f as usize % 16] = Frame {
            number: f,
            elapsed,
            nvn,
            seconds: since_start(),
            creation_ms: millis(creation_ns),
            upload_mb: delta(bytes, &mut self.uploaded_bytes) as f64 / MIB,
            upload_ms,
            pipelines: pipelines as u32,
            libraries: libraries as u32,
            uploads: delta(up, &mut self.uploads) as u32,
            reuploads: delta(reup, &mut self.replayed) as u32,
            hybrid: delta(hybrid, &mut self.hybrid) as u32,
        };
    }

    fn delayed(&mut self, shared: &Shared, f: u64) {
        let gpu = unsafe { mtl_gpu_ms(f) };
        let old = &self.frames[f as usize % 16];
        if gpu >= 0.0 {
            shared.push(3, gpu);
            row(f, c"@gpu_ms", gpu);
            shared.heat_sample(gpu);
            if old.number == f {
                unsafe { mtl_ab_gpu(f, gpu, old.elapsed) };
            }
        }

        let enabled = *self.log_long.get_or_insert_with(|| {
            let setting = unsafe { getenv(c"DM_LONGFRAME".as_ptr()) };
            setting.is_null() || unsafe { CStr::from_ptr(setting) } != c"0"
        });
        if old.number == f {
            // Compare against the prior moving means before including this
            // sample, clipping outliers to three times the mean.
            let late = old.elapsed > 20.0 && old.elapsed > 1.4 * self.mean_frame;
            let busy = gpu > 16.7 && gpu > 1.3 * self.mean_gpu;
            self.mean_frame += (old.elapsed.min(3.0 * self.mean_frame) - self.mean_frame) / 16.0;
            self.mean_gpu += (gpu.min(3.0 * self.mean_gpu) - self.mean_gpu) / 16.0;
            if enabled && f != 0 && (late || busy) {
                old.report(gpu);
            }
        }

        let (mut begin, mut end) = (0, 0);
        if unsafe { feo_nvn_present_record() != 0 && mtl_gpu_span(f, &mut begin, &mut end) != 0 } {
            let base = unsafe { g_t0_ns };
            row(f, c"@gpu_beg_ms", millis(begin.wrapping_sub(base)));
            row(f, c"@gpu_end_ms", millis(end.wrapping_sub(base)));
        }
        if unsafe { feo_nvn_present_record() } != 0 {
            let queued = unsafe { mtl_gpu_queue_ms(f) };
            if queued >= 0.0 {
                row(f, c"@gpu_q_ms", queued);
            }
        }
    }
}

pub(crate) unsafe fn collect(window: *mut c_void, t0: u64) -> u64 {
    let shared = unsafe { &feo_nvn_ps_storage };
    unsafe { (*shared.nvn).fetch_add(now_ns().wrapping_sub(t0), SeqCst) };
    let f = unsafe { dm_nvn_frame_count() };
    let (mut passes, mut draws) = (0, 0);
    unsafe { mtl_stats(&mut passes, &mut draws) };
    if unsafe { !nvn_real[0].is_null() || !nvn_real[1].is_null() } {
        PROFILE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .collect(shared);
    }

    let mut history = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    if history.previous == 0 {
        shared.reset();
    } else {
        let elapsed = millis(t0.wrapping_sub(history.previous));
        let work = millis(t0.wrapping_sub(PREVIOUS_OUT.load(SeqCst)));
        let nvn = millis(take(shared.nvn));
        shared.push(0, elapsed);
        shared.push(1, work);
        shared.push(2, nvn);
        row(f, c"@frame_ms", elapsed);
        row(f, c"@work_ms", work);
        row(f, c"@nvn_ms", nvn);
        row(f, c"@sync_ms", millis(take(shared.sync)));
        row(
            f,
            c"@itv",
            f64::from(unsafe { feo_nvn_present_interval(window) }),
        );
        row(f, c"@wait_ms", millis(take(shared.acquire)));
        row(f, c"@pq_wait_ms", millis(take(shared.queue)));
        if unsafe { feo_nvn_present_record() } != 0 {
            history.cpu(f, t0);
        }
        row(f, c"@passes", passes.wrapping_sub(history.passes) as f64);
        row(f, c"@draws", draws.wrapping_sub(history.draws) as f64);
        history.resources(f);
        history.creations(f, elapsed, nvn);
        row(f, c"@t_s", since_start());
        row(
            f,
            c"@drawable_ms",
            millis(unsafe { mtl_drawable_ns_take() }),
        );
        row(f, c"@sub_wall_ms", millis(take(shared.wall)));
        row(f, c"@sub_cpu_ms", millis(take(shared.cpu)));
        row(f, c"@sub_instr", take(shared.instructions) as f64);
    }
    if f >= GPU_DELAY {
        history.delayed(shared, f - GPU_DELAY);
    }
    history.previous = t0;
    history.passes = passes;
    history.draws = draws;
    f
}

pub(crate) fn complete(now: u64) {
    PREVIOUS_OUT.store(now, SeqCst);
}
