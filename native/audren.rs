// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! In-process audio renderer. SDKs without a CPU renderer go through audren:u.
//! SDK command generation uses the guest's update mutex. The host serializes
//! updates and event clearing against the entire execute-and-signal operation.
use crate::{
    audio::feo_audio_sink,
    force::{Entry, service},
};
use std::{
    cell::{Cell, UnsafeCell},
    ffi::{CStr, c_char, c_void},
    ptr::{self, null_mut},
    slice,
    sync::{
        Condvar, Mutex, MutexGuard, TryLockError,
        atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};

type Ptr = *mut c_void;
type Text = *const c_char;
type Param = *const u8;
type Action = unsafe extern "C" fn(Ptr);
type Exec = unsafe extern "C" fn(Ptr, Ptr);
type Size = unsafe extern "C" fn(Param) -> usize;
const FAIL: u32 = 0x2a2;
const BUSY: u32 = 0x499;
const PAGE: usize = 4096;
const MAX: usize = 4;
const BLOCKS: usize = 4;
const FRAME: usize = 1024;
const CHANNELS: usize = 8;
const MIN_NS: u64 = 4_500_000;

const SIZE: &CStr = c"_ZN2nn5audio30GetAudioRendererWorkBufferSizeERKNS0_22AudioRendererParameterE";
const OPEN:&CStr=c"_ZN2nn5audio17OpenAudioRendererEPNS0_19AudioRendererHandleEPNS_2os11SystemEventERKNS0_22AudioRendererParameterEPvm";
const OPEN0:&CStr=c"_ZN2nn5audio17OpenAudioRendererEPNS0_19AudioRendererHandleERKNS0_22AudioRendererParameterEPvm";
const CLOSE: &CStr = c"_ZN2nn5audio18CloseAudioRendererENS0_19AudioRendererHandleE";
const ALLOCATE: &CStr = c"_ZN2nn5audio6server16UpsamplerManager8AllocateEv";
const IMPL_EXEC:&CStr=c"_ZN2nn5audio6server24AudioRendererManagerImpl17AudioRendererImpl29ExecuteAudioRendererRenderingEv";
const SYS_EXEC: &CStr = c"_ZN2nn5audio6server17AudioRenderSystem29ExecuteAudioRendererRenderingEv";
const UPDATE: &CStr = c"_ZN2nn5audio6server17AudioRenderSystem6UpdateEPvmS3_mPKvm";
const EXEC: &CStr = c"_ZN2nn5audio29ExecuteAudioRendererRenderingENS0_19AudioRendererHandleE";
const DESTROY: &CStr = c"_ZN2nn2os18DestroySystemEventEPNS0_15SystemEventTypeE";
const LOCK: &CStr = c"_ZN2nn2os9LockMutexEPNS0_9MutexTypeE";
const SDK_LOCK: &CStr = c"_ZN2nn2os12SdkMutexType4LockEv";

#[repr(C)]
struct Timebase {
    numer: u32,
    denom: u32,
}

unsafe extern "C" {
    fn dm_log(fmt: Text, ...);
    fn guest_sym(name: Text) -> Ptr;
    fn module_of(pc: *const c_void) -> Ptr;
    fn dm_bigstack_caller(pc: Ptr) -> Ptr;
    fn dm_thread_native_wait(enter: i32);
    fn dm_guest_thread_spawn(entry: Option<Action>, arg: Ptr, priority: i32, stack: usize) -> Ptr;
    fn dm_guest_thread_join(thread: Ptr);
    fn now_ns() -> u64;
    fn objmap_put(key: *const c_void, value: Ptr);
    fn objmap_del(key: *const c_void) -> Ptr;
    fn posix_memalign(out: *mut Ptr, align: usize, size: usize) -> i32;
    fn free(p: Ptr);
    fn getenv(name: Text) -> *mut c_char;
    fn atoi(value: Text) -> i32;
    fn snprintf(out: *mut c_char, len: usize, fmt: Text, ...) -> i32;
    fn hle_bind_system_event(ev: Ptr, autoclear: i32);
    fn hle_dup_readable_handle(read: u32) -> u32;
    fn hle_clear_system_event(ev: Ptr);
    fn hle_system_event_binding(ev: Ptr) -> u64;
    fn hle_signal_system_event_binding(binding: u64) -> i32;
    fn dm_audio_input_watch();
    fn dm_audio_route() -> i32;
    fn dm_pcmout_open_sink() -> Ptr;
    fn dm_pcmout_start(out: Ptr);
    fn dm_pcmout_append(out: Ptr, buf: Ptr) -> i32;
    fn dm_pcmout_released(out: Ptr) -> Ptr;
    fn dm_pcmout_wait(out: Ptr, ms: i32);
    fn dm_pcmout_wake(out: Ptr);
    fn dm_pcmout_close(out: Ptr);
    fn mach_timebase_info(timebase: *mut Timebase) -> i32;
    fn pthread_self() -> Ptr;
    fn pthread_mach_thread_np(thread: Ptr) -> u32;
    fn thread_policy_set(thread: u32, flavor: i32, data: *mut u32, count: u32) -> i32;
}
macro_rules! log {
    ($fmt:expr $(,$arg:expr)* $(,)?) => {
        dm_log($fmt.as_ptr() $(,$arg)*)
    };
}
fn required(name: &CStr) -> Ptr {
    unsafe {
        let p = guest_sym(name.as_ptr());
        if p.is_null() {
            log!(c"[dm] FATAL audren: missing SDK symbol %s", name.as_ptr());
            std::process::abort();
        }
        p
    }
}
// Resolve against the current SDK. Function pointers may not survive teardown.
macro_rules! sdk {
    ($name:expr,$ty:ty) => {
        std::mem::transmute::<Ptr, $ty>(required($name))
    };
}
static IN_PROCESS: AtomicI32 = AtomicI32::new(-1);
fn in_process() -> bool {
    let cached = IN_PROCESS.load(SeqCst);
    if cached >= 0 {
        return cached != 0;
    }
    unsafe {
        let found = !guest_sym(EXEC.as_ptr()).is_null();
        if IN_PROCESS.swap(found.into(), SeqCst) < 0 && !found {
            log!(c"[dm] audren: the SDK has no renderer of its own: its client talks to audren:u, served by the host");
        }
        found
    }
}

// The service uses a compact command representation independent of the
// client's CPU renderer. Only read the first 44 bytes, also present on REV1.
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_audren_work_size(p: Param, revision: u32) -> usize {
    if p.is_null() || revision & 0xffffff != 0x564552 || !(0x31..=0x3f).contains(&(revision >> 24))
    {
        return 0;
    }
    let r = (revision >> 24) - 0x30;
    let mut n = [0usize; 11];
    for (i, v) in n.iter_mut().enumerate() {
        // Voice-drop is one byte. The adjacent padding may be uninitialized.
        if i == 8 {
            continue;
        }
        *v = unsafe { p.cast::<u32>().add(i).read_unaligned() } as usize;
        if *v > 0x100000 {
            return 0;
        }
    }
    let [
        _,
        samples,
        mix,
        sub,
        voices,
        sinks,
        effects,
        perf,
        _,
        splitters,
        dest,
    ] = n;
    let mixes = sub + 1;
    let a16 = |x: usize| x.next_multiple_of(16);
    let a64 = |x: usize| x.next_multiple_of(64);
    let mut size = a64(((sinks + sub) * 0x3c0 + samples * 4) * (mix + 6));
    size += a64(mix * 4) + sub * 0x400 + mixes * 0x940 + a16(mixes * 8);
    size += voices * 0x1d0 + a16(voices * if r >= 15 { 0x238 } else { 0x220 }) + a16(voices * 8);
    if r >= 2 {
        let graph = mixes * mixes * 4 + mixes * 12 + 2 * a64(mixes) / 8 + a64(mixes * mixes) / 8;
        size += a16(graph)
            + splitters * 0x20
            + a16(dest
                * match r {
                    15 => 0x130,
                    12..=14 => 8,
                    _ => 0xe0,
                });
        if r < 5 {
            size += a16(dest * 4)
        }
    }
    size += (effects + voices * 4) * 0x20 + 0x50;
    if r >= 12 && splitters > 0 && dest > 0 {
        size += a64(dest * if r >= 14 { 0xe0 } else { 0x80 })
    }
    if r >= 9 {
        size += effects * 0x80
    }
    size = a64(size)
        + (sinks + sub) * 0x280
        + effects * if r >= 9 { 0x530 } else { 0x4b0 }
        + sinks * 0x170
        + voices * 0x100
        + 0x40;
    if perf != 0 {
        let (item, base) = if r >= 5 { (0x18, 0x990) } else { (0x10, 0x658) };
        let frame = (sub + voices + sinks + effects + 1) * item + base;
        size += a64(frame * (perf + 1)) + 0xc0;
    }
    let commands = if r < 5 {
        0x18000
    } else {
        effects * 0x540
            + sub * 0x3f24
            + sinks * 0x130
            + dest * 0x360
            + voices * (splitters * 0x50 + if r >= 8 { 0x284 } else { 0x250 })
            + (voices + sub + effects + sinks + 0x65) * 0x28
            + 0x2c4
    };
    (size + commands + 0x7e).next_multiple_of(PAGE)
}

// Preserve unknown fields and padding byte-for-byte for the SDK. Revision
// moves from +0x38 to +0x34. Only replace device and execution mode.
#[repr(C, align(8))]
struct Parameters([std::mem::MaybeUninit<u8>; 64]);
impl Parameters {
    unsafe fn cpu(p: Param) -> Self {
        let mut copy = Self([std::mem::MaybeUninit::uninit(); 64]);
        unsafe {
            ptr::copy_nonoverlapping(p.cast(), copy.0.as_mut_ptr(), 64);
            copy.0.as_mut_ptr().cast::<u32>().add(11).write(1);
            copy.0.as_mut_ptr().cast::<u32>().add(12).write(1);
        }
        copy
    }
    fn ptr(&self) -> Param {
        self.0.as_ptr().cast()
    }
    unsafe fn budget(&self, backend: usize) -> usize {
        unsafe {
            let mut rev = field(self.ptr(), 0x34);
            if rev & 0xffffff != 0x564552 {
                rev = field(self.ptr(), 0x38)
            }
            match dm_audren_work_size(self.ptr(), rev) {
                0 => backend,
                n => n,
            }
        }
    }
}
unsafe fn field(p: Param, at: usize) -> u32 {
    unsafe { p.add(at).cast::<u32>().read_unaligned() }
}
unsafe extern "C" fn work_size(p: Param) -> usize {
    static LOGGED: AtomicBool = AtomicBool::new(false);
    unsafe {
        let original = sdk!(SIZE, Size);
        if !in_process() || field(p, 0x2c) == 1 && field(p, 0x30) == 1 {
            return original(p);
        }
        let copy = Parameters::cpu(p);
        let n = original(copy.ptr());
        let guest = if field(p, 0x2c) == 0 {
            copy.budget(n)
        } else {
            n
        };
        if !LOGGED.swap(true, SeqCst) {
            log!(
                c"[dm] audren: work buffer guest %#zx, local CPU/manual renderer %#zx",
                guest,
                n
            )
        }
        guest
    }
}

// The SDK keeps the event pointer for a CPU renderer. Give a translated DSP
// renderer stable storage and attach only a duplicate read handle to its client.
#[repr(C, align(16))]
struct Event([u8; 128]);
static mut EVENTS: [Event; MAX] = [const { Event([0; 128]) }; MAX];
static EVENT_OWNERS: Mutex<[usize; MAX]> = Mutex::new([0; MAX]);
fn event(i: usize) -> Ptr {
    (&raw mut EVENTS).cast::<Event>().wrapping_add(i).cast()
}
fn reserve_event() -> Ptr {
    let mut owners = EVENT_OWNERS.lock().unwrap();
    let Some(i) = owners.iter().position(|&h| h == 0) else {
        return null_mut();
    };
    owners[i] = 1;
    let ev = event(i);
    unsafe { ev.write_bytes(0, 128) };
    ev
}
fn set_owner(ev: Ptr, owner: Ptr) {
    if let Some(i) = (0..MAX).find(|&i| event(i) == ev) {
        EVENT_OWNERS.lock().unwrap()[i] = owner as usize;
    }
}
fn owned_event(obj: Ptr) -> Ptr {
    EVENT_OWNERS
        .lock()
        .unwrap()
        .iter()
        .position(|&h| h == obj as usize)
        .map_or(null_mut(), event)
}

#[derive(Clone, Copy, Default)]
struct Owner {
    obj: usize,
    state: usize,
    sys: usize,
    manual: bool,
}
static OWNERS: Mutex<[Owner; MAX]> = Mutex::new(
    [Owner {
        obj: 0,
        state: 0,
        sys: 0,
        manual: false,
    }; MAX],
);
thread_local! {
    static OPENING:Cell<bool>=const{Cell::new(false)};
    static WORKER:Cell<Option<usize>>=const{Cell::new(None)};
}

// The first update may precede the worker's first call. An unidentified
// system can only be bound unambiguously when exactly one candidate remains.
fn owner(sys: Ptr, execute: bool) -> (Option<usize>, bool) {
    let mut owners = OWNERS.lock().unwrap();
    if execute && let Some(i) = WORKER.get() {
        if owners[i].sys == 0 {
            owners[i].sys = sys as usize
        }
        return (Some(i), false);
    }
    let mut unknown = None;
    let mut count = 0;
    for (i, o) in owners.iter().enumerate().filter(|(_, o)| o.obj != 0) {
        if o.sys == sys as usize {
            return (Some(i), o.manual);
        }
        if o.sys == 0 && (!execute || o.manual) {
            count += 1;
            unknown = Some(i)
        }
    }
    if count == 1
        && let Some(i) = unknown
    {
        owners[i].sys = sys as usize;
        return (Some(i), owners[i].manual);
    }
    (None, execute && count > 1)
}

#[repr(C)]
struct Buffer {
    next: Ptr,
    data: *mut i16,
    capacity: u64,
    size: u64,
    offset: u64,
}
const _: () = assert!(size_of::<Buffer>() == 40);
struct Block {
    header: Buffer,
    pcm: [i16; FRAME * CHANNELS],
}
struct Frame {
    pcm: [i16; FRAME * CHANNELS],
    samples: usize,
    history: [i32; (FRAME + 15) * CHANNELS],
    phase: u32,
    count: u64,
    loud: u64,
    logged: bool,
}
impl Frame {
    const EMPTY: Self = Self {
        pcm: [0; FRAME * CHANNELS],
        samples: 0,
        history: [0; (FRAME + 15) * CHANNELS],
        phase: 0,
        count: 0,
        loud: 0,
        logged: false,
    };
}
#[derive(Default)]
struct Session {
    output: usize,
    active: bool,
    updates: u64,
    last: u64,
    event: usize,
    kernel: bool,
}
struct Renderer {
    open: AtomicBool,
    thread: AtomicUsize,
    renders: AtomicU64,
    state: Mutex<Session>,
    changed: Condvar,
    frame: Mutex<Frame>,
    blocks: [UnsafeCell<Block>; BLOCKS],
}
// SAFETY: one worker exclusively initializes and submits a renderer's stable
// buffers. It only reuses a submitted buffer on release from the device.
// Close joins that worker and drains the device before slot reuse.
unsafe impl Sync for Renderer {}
static RENDERERS: [Renderer; MAX] = [const {
    Renderer {
        open: AtomicBool::new(false),
        thread: AtomicUsize::new(0),
        renders: AtomicU64::new(0),
        state: Mutex::new(Session {
            output: 0,
            active: false,
            updates: 0,
            last: 0,
            event: 0,
            kernel: false,
        }),
        changed: Condvar::new(),
        frame: Mutex::new(Frame::EMPTY),
        blocks: [const {
            UnsafeCell::new(Block {
                header: Buffer {
                    next: null_mut(),
                    data: null_mut(),
                    capacity: 0,
                    size: 0,
                    offset: 0,
                },
                pcm: [0; FRAME * CHANNELS],
            })
        }; BLOCKS],
    }
}; MAX];
static PAUSED: AtomicBool = AtomicBool::new(false);
static EXECUTING: Mutex<usize> = Mutex::new(0);
static PAUSE_CHANGED: Condvar = Condvar::new();

#[unsafe(no_mangle)]
extern "C" fn dm_audren_pause(on: i32) {
    let count = EXECUTING.lock().unwrap();
    PAUSED.store(on != 0, SeqCst);
    if on == 0 {
        PAUSE_CHANGED.notify_all()
    } else {
        let _wait = PAUSE_CHANGED
            .wait_timeout_while(count, Duration::from_millis(500), |count| *count != 0)
            .unwrap();
    }
}
impl Renderer {
    fn lock(&self) -> MutexGuard<'_, Session> {
        // Like dm_host_lock, release the guest core during contention. The
        // other side may be running guest code that needs a priority handoff.
        match self.state.try_lock() {
            Ok(g) => g,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => {
                unsafe { dm_thread_native_wait(1) };
                let guard = self.state.lock().unwrap();
                unsafe { dm_thread_native_wait(0) };
                guard
            }
        }
    }
    fn wait_if_paused(&self) {
        if !PAUSED.load(SeqCst) {
            return;
        }
        // Darwin arm64 TLV resolver for the scheduler's nested host-work
        // counter, as in os_host. Never retain this pointer across threads.
        let counter: *mut AtomicI32;
        unsafe {
            core::arch::asm!(
                "adrp x0, _dm_host_work@TLVPPAGE",
                "ldr x0, [x0, _dm_host_work@TLVPPAGEOFF]",
                "ldr x9, [x0]", "blr x9",
                lateout("x0") counter,lateout("x9") _,lateout("x16") _,lateout("x17") _,lateout("x30") _,
            );
            (*counter).fetch_add(1, SeqCst);
        }
        let count = EXECUTING.lock().unwrap();
        drop(
            PAUSE_CHANGED
                .wait_while(count, |_| PAUSED.load(SeqCst) && self.open.load(SeqCst))
                .unwrap(),
        );
        unsafe {
            (*counter).fetch_sub(1, SeqCst);
        }
    }
    fn stop(&self, wait: bool) {
        let state = if wait {
            self.state.lock().unwrap()
        } else {
            self.lock()
        };
        self.open.store(false, SeqCst);
        self.changed.notify_all();
        if state.output != 0 {
            unsafe { dm_pcmout_wake(state.output as Ptr) }
        }
        {
            let _count = EXECUTING.lock().unwrap();
            PAUSE_CHANGED.notify_all();
        }
        if wait {
            let _wait = self
                .changed
                .wait_timeout_while(state, Duration::from_millis(250), |s| s.active)
                .unwrap();
        }
    }
    unsafe fn run(&self, index: usize, output: Ptr, execute: Exec) {
        let mut free: [*mut Buffer; BLOCKS] = std::array::from_fn(|i| {
            let block = unsafe { &mut *self.blocks[i].get() };
            block.header = Buffer {
                next: null_mut(),
                data: block.pcm.as_mut_ptr(),
                capacity: size_of_val(&block.pcm) as u64,
                size: 0,
                offset: 0,
            };
            &raw mut block.header
        });
        let mut available = BLOCKS;
        let mut prefill = BLOCKS;
        let mut next = 0;
        let owner = OWNERS.lock().unwrap()[index];
        unsafe {
            log!(c"[dm] audren: render thread %d started (%d buffers in flight, paced by the output)",index as i32,BLOCKS as i32);
            let rt = realtime(true);
            while self.open.load(SeqCst) {
                self.wait_if_paused();
                if !self.open.load(SeqCst) {
                    break;
                }
                if available == 0 {
                    let released = dm_pcmout_released(output).cast::<Buffer>();
                    if released.is_null() {
                        self.wait_if_paused();
                        if self.open.load(SeqCst) {
                            dm_pcmout_wait(output, 10)
                        }
                        continue;
                    }
                    free[0] = released;
                    available = 1;
                }
                let mut state = self.lock();
                // Multiple device releases can arrive together. Leave enough
                // space for an update between consecutive renderer signals.
                while prefill == 0 && self.open.load(SeqCst) && !PAUSED.load(SeqCst) {
                    let now = now_ns();
                    if now >= next {
                        break;
                    }
                    state = self
                        .changed
                        .wait_timeout(state, Duration::from_nanos(next - now))
                        .unwrap()
                        .0;
                }
                if !self.open.load(SeqCst) {
                    break;
                }
                {
                    let mut count = EXECUTING.lock().unwrap();
                    if PAUSED.load(SeqCst) {
                        continue;
                    }
                    *count += 1;
                }
                next = now_ns().saturating_add(MIN_NS);
                self.frame.lock().unwrap().samples = 0;
                execute(owner.obj as Ptr, owner.state as Ptr);
                drop(state);
                {
                    let mut count = EXECUTING.lock().unwrap();
                    *count -= 1;
                    if *count == 0 && PAUSED.load(SeqCst) {
                        PAUSE_CHANGED.notify_all()
                    }
                }
                let buffer = free[available - 1];
                {
                    let f = self.frame.lock().unwrap();
                    let words = if f.samples == 0 { 240 } else { f.samples } * CHANNELS;
                    (*buffer).size = (words * 2) as u64;
                    if f.samples == 0 {
                        (*buffer).data.write_bytes(0, words)
                    } else {
                        (*buffer)
                            .data
                            .copy_from_nonoverlapping(f.pcm.as_ptr(), words)
                    }
                }
                if self.open.load(SeqCst) && dm_pcmout_append(output, buffer.cast()) != 0 {
                    available -= 1;
                    prefill = prefill.saturating_sub(1);
                }
            }
            if rt {
                realtime(false);
            }
        }
    }
}

unsafe fn realtime(enable: bool) -> bool {
    unsafe {
        let thread = pthread_mach_thread_np(pthread_self());
        if !enable {
            let status = thread_policy_set(thread, 1, null_mut(), 0);
            if status != 0 {
                log!(
                    c"[dm] [RED] audren: cannot restore render thread default policy (%d)",
                    status
                )
            }
            return status == 0;
        }
        let var = getenv(c"DM_AUDREN_RT".as_ptr());
        if !var.is_null() && atoi(var) == 0 {
            log!(c"[dm] audren: render thread keeps its default policy (DM_AUDREN_RT=0)");
            return false;
        }
        let mut tb = Timebase { numer: 0, denom: 0 };
        let mut status = mach_timebase_info(&mut tb);
        if status == 0 {
            let ticks = |ns: u64| (ns * u64::from(tb.denom) / u64::from(tb.numer)) as u32;
            let mut policy = [ticks(5_000_000), ticks(1_000_000), ticks(5_000_000), 1];
            status = thread_policy_set(thread, 2, policy.as_mut_ptr(), 4);
        }
        log!(c"[dm] %saudren: render thread time-constraint policy (requested period 5 ms, computation 1 ms) %s (%d)",
            if status==0{c""}else{c"[RED] "}.as_ptr(),if status==0{c"set"}else{c"failed to set; keeping default policy"}.as_ptr(),status);
        status == 0
    }
}

unsafe extern "C" fn worker(arg: Ptr) {
    let i = arg as usize - 1;
    let renderer = &RENDERERS[i];
    WORKER.set(Some(i));
    unsafe {
        let execute = sdk!(EXEC, Exec);
        let output = dm_pcmout_open_sink();
        renderer.state.lock().unwrap().output = output as usize;
        if renderer.open.load(SeqCst) {
            dm_pcmout_start(output)
        }
        renderer.run(i, output, execute);
        let owned = std::mem::take(&mut renderer.state.lock().unwrap().output);
        if owned != 0 {
            dm_pcmout_close(owned as Ptr)
        }
    }
    renderer.state.lock().unwrap().active = false;
    renderer.changed.notify_all();
    WORKER.set(None);
}

// Capture LR before Rust's prologue. The big stack shim recovers the guest PC.
#[unsafe(naked)]
unsafe extern "C" fn open(handle: *mut Ptr, ev: Ptr, p: Param, work: Ptr, size: usize) -> u32 {
    core::arch::naked_asm!("mov x5,x30","b {call}",call=sym open_from);
}
#[unsafe(naked)]
unsafe extern "C" fn open0(handle: *mut Ptr, p: Param, work: Ptr, size: usize) -> u32 {
    core::arch::naked_asm!("mov x5,x30","mov x4,x3","mov x3,x2","mov x2,x1","mov x1,xzr","b {call}",call=sym open_from);
}
unsafe extern "C" fn open_from(
    handle: *mut Ptr,
    ev: Ptr,
    p: Param,
    mut work: Ptr,
    mut size: usize,
    pc: Ptr,
) -> u32 {
    unsafe {
        let with_event = sdk!(
            OPEN,
            unsafe extern "C" fn(*mut Ptr, Ptr, Param, Ptr, usize) -> u32
        );
        let without = sdk!(
            OPEN0,
            unsafe extern "C" fn(*mut Ptr, Param, Ptr, usize) -> u32
        );
        let call = |ev: Ptr, p, work, size| {
            if ev.is_null() {
                without(handle, p, work, size)
            } else {
                with_event(handle, ev, p, work, size)
            }
        };
        // Some SDKs implement the event overload by calling the second one.
        if OPENING.get() || !in_process() {
            return call(ev, p, work, size);
        }
        let device = field(p, 0x2c);
        let mode = field(p, 0x30);
        let manual = device == 1 && mode == 1;
        let param = (!manual).then(|| Parameters::cpu(p));
        let arg = param.as_ref().map_or(p, Parameters::ptr);
        let label = if ev.is_null() { c" (no event)" } else { c"" }.as_ptr();
        let v = |off| field(p, off);
        if manual {
            log!(c"[dm] audren: OpenAudioRenderer%s rate %d samples per frame %d mix buffers %d submixes %d voices %d sinks %d effects %d splitters %d (explicit CPU / manual: driven by the game) work buffer %p+%#zx",label,v(0),v(4),v(8),v(12),v(16),v(20),v(24),v(36),work,size);
        } else {
            log!(c"[dm] audren: OpenAudioRenderer%s rate %d samples per frame %d mix buffers %d submixes %d voices %d sinks %d effects %d splitters %d (original device %d mode %d → CPU / manual) work buffer %p+%#zx",label,v(0),v(4),v(8),v(12),v(16),v(20),v(24),v(36),device,mode,work,size);
        }
        let mut owned = null_mut();
        if device == 0
            && !work.is_null()
            && work.addr().is_multiple_of(PAGE)
            && size >= PAGE
            && size.is_multiple_of(PAGE)
        {
            let need = sdk!(SIZE, Size)(arg);
            let budget = param.as_ref().unwrap().budget(need);
            if size < budget {
                log!(c"[dm] [RED] audren: work buffer %#zx is smaller than the service requirement %#zx",size,budget);
                return FAIL;
            }
            if need > size {
                if posix_memalign(&mut owned, PAGE, need) != 0 {
                    log!(
                        c"[dm] [RED] audren: cannot allocate local renderer work buffer %#zx",
                        need
                    );
                    return FAIL;
                }
                owned.write_bytes(0, need);
                work = owned;
                size = need;
                log!(
                    c"[dm] audren: host backs local renderer work buffer %p+%#zx",
                    work,
                    size
                );
            }
        }
        let kernel = !ev.is_null() && device == 0;
        let private = if kernel { reserve_event() } else { null_mut() };
        if kernel && private.is_null() {
            log!(c"[dm] [RED] audren: all renderer events in use: the SDK keeps the game's event, which must then outlive the renderer")
        }
        let bound = if private.is_null() { ev } else { private };
        OPENING.set(true);
        let result = call(bound, arg, work, size);
        OPENING.set(false);
        if result != 0 {
            free(owned);
            set_owner(private, null_mut());
            log!(
                c"[dm] [RED] audren: SDK OpenAudioRenderer failed %#x",
                result
            );
            return result;
        }
        let obj = *handle;
        if !owned.is_null() {
            objmap_put(obj, owned)
        }
        if kernel {
            sdk!(DESTROY, Action)(bound);
            hle_bind_system_event(bound, 1);
            if !private.is_null() {
                let attach=sdk!(c"_ZN2nn2os33AttachReadableHandleToSystemEventEPNS0_15SystemEventTypeEjbNS0_14EventClearModeE",unsafe extern "C" fn(Ptr,u32,i32,i32));
                let read = sdk!(
                    c"_ZN2nn2os30GetReadableHandleOfSystemEventEPKNS0_15SystemEventTypeE",
                    unsafe extern "C" fn(Ptr) -> u32
                );
                attach(ev, hle_dup_readable_handle(read(private)), 1, 1);
                set_owner(private, obj);
            }
        }
        let slot = {
            let mut owners = OWNERS.lock().unwrap();
            owners.iter().position(|o| o.obj == 0).inspect(|&i| {
                let a = &RENDERERS[i];
                let event = if manual { 0 } else { bound as usize };
                owners[i] = Owner {
                    obj: obj as usize,
                    state: *handle.add(1) as usize,
                    sys: 0,
                    manual,
                };
                *a.state.lock().unwrap() = Session {
                    event,
                    kernel,
                    active: !manual,
                    ..Session::default()
                };
                *a.frame.lock().unwrap() = Frame::EMPTY;
                a.renders.store(0, SeqCst);
                a.open.store(true, SeqCst);
            })
        };
        let pc = dm_bigstack_caller(pc);
        let module = module_of(pc);
        // dm.h module_t begins with name[16], dir, base.
        let (name, offset) = if module.is_null() {
            (c"host".as_ptr(), 0)
        } else {
            (
                module.cast::<c_char>().cast_const(),
                pc.addr()
                    .wrapping_sub(module.byte_add(24).cast::<usize>().read()),
            )
        };
        log!(
            c"[dm] audren: renderer %d opened from %s+%#llx%s",
            slot.map_or(-1, |i| i as i32),
            name,
            offset,
            if manual {
                c" (explicit CPU / manual: driven by the game)"
            } else {
                c""
            }
            .as_ptr()
        );
        let Some(i) = slot else {
            log!(
                c"[dm] [RED] audren: more than %d renderers: this one is not %s",
                MAX as i32,
                if manual { c"tracked" } else { c"rendered" }.as_ptr()
            );
            return 0;
        };
        if !manual {
            let a = &RENDERERS[i];
            let thread = dm_guest_thread_spawn(Some(worker), (i + 1) as Ptr, 9, 0x10000);
            a.thread.store(thread as usize, SeqCst);
            if thread.is_null() {
                a.state.lock().unwrap().active = false;
                a.changed.notify_all()
            }
        }
        0
    }
}
unsafe extern "C" fn close(obj: Ptr, state: Ptr) {
    unsafe {
        let orig = sdk!(CLOSE, Exec);
        if !in_process() {
            return orig(obj, state);
        }
        let slot = OWNERS
            .lock()
            .unwrap()
            .iter()
            .position(|o| o.obj == obj as usize);
        if let Some(i) = slot {
            let a = &RENDERERS[i];
            a.stop(false);
            let thread = a.thread.swap(0, SeqCst);
            if thread != 0 {
                dm_guest_thread_join(thread as Ptr)
            }
        }
        let owned = objmap_del(obj);
        let ev = owned_event(obj);
        orig(obj, state);
        free(owned);
        if let Some(i) = slot {
            OWNERS.lock().unwrap()[i] = Owner::default()
        }
        if !ev.is_null() {
            sdk!(DESTROY, Action)(ev);
            set_owner(ev, null_mut())
        }
    }
}
unsafe extern "C" fn allocate(mgr: Ptr) -> Ptr {
    if mgr.is_null() {
        null_mut()
    } else {
        unsafe { sdk!(ALLOCATE, unsafe extern "C" fn(Ptr) -> Ptr)(mgr) }
    }
}

// A command header can be unaligned. Match one complete walk before picking
// a layout, then reject malformed tails even when an earlier sink is valid.
#[derive(Clone, Copy, PartialEq)]
enum Layout {
    Old,
    Standard,
    Compact,
}
fn word(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}
fn half(b: &[u8], off: usize) -> i16 {
    i16::from_le_bytes([b[off], b[off + 1]])
}
fn address(b: &[u8], off: usize) -> usize {
    usize::from_le_bytes(b[off..off + 8].try_into().unwrap())
}
struct Command<'a> {
    data: &'a [u8],
    id: i32,
    on: bool,
}
impl Layout {
    fn next<'a>(self, rest: &mut &'a [u8]) -> Option<Command<'a>> {
        let q = *rest;
        let min = match self {
            Self::Old => 17,
            Self::Standard => 8,
            Self::Compact => 16,
        };
        if q.len() < min || self != Self::Compact && word(q, 0) != 0xcafe_babe {
            return None;
        }
        let (size, id, on) = match self {
            Self::Old => (half(q, 4), i32::from(half(q, 6)), q[16] != 0),
            Self::Standard => (half(q, 6), i32::from(q[5]), q[4] != 0),
            Self::Compact => (half(q, 2), i32::from(q[1]), q[0] & 1 != 0),
        };
        if size < min as i16 {
            return None;
        }
        let (data, tail) = q.split_at_checked(size as usize)?;
        *rest = tail;
        Some(Command { data, id, on })
    }
    fn walks(self, mut q: &[u8], n: u32) -> bool {
        (0..n).all(|_| self.next(&mut q).is_some())
    }
}
#[derive(Default)]
struct Decoder {
    layout: Option<Layout>,
    id: i32,
    legacy_size: usize,
    scanned: bool,
    malformed: bool,
    skipped: bool,
    bad_rate: bool,
}
impl Decoder {
    fn detect(&mut self, body: &[u8], n: u32) -> Option<Layout> {
        if let Some(layout) = self.layout {
            return Some(layout);
        }
        if n == 0 {
            return None;
        }
        let mut valid = [Layout::Standard, Layout::Old, Layout::Compact]
            .into_iter()
            .filter(|l| l.walks(body, n));
        let first = valid.next();
        if first.is_none() || valid.next().is_some() {
            if !self.skipped {
                self.skipped = true;
                unsafe {
                    log!(c"[dm] audren: command list %u commands long walks in %s header layout (generated before the first update?): silent frame, the layout is taken from a later list",n,if first.is_some(){c"more than one"}else{c"no"}.as_ptr())
                }
            }
            return None;
        }
        match first? {
            Layout::Old => {
                self.id = 0x10;
                unsafe {
                    log!(c"[dm] audren: command headers in the SDK 6 layout (+4 size, +6 command ID, +0x10 enabled), DeviceSink is ID 0x10")
                }
            }
            Layout::Compact => unsafe {
                log!(c"[dm] audren: command headers in the SDK 21 layout (no magic: +0 enabled, +1 command ID, +2 size), DeviceSink 0x140 bytes")
            },
            Layout::Standard => {}
        }
        self.layout = first;
        first
    }

    fn scan(&mut self, layout: Layout, mut body: &[u8], n: u32) {
        let mut hist = [0u32; 64];
        let size = if layout == Layout::Compact {
            0x140
        } else {
            0x148
        };
        let (mut id, mut count, mut old_id, mut old_count, mut old_size) = (0, 0, 0, 0, 0);
        for _ in 0..n {
            let Some(cmd) = layout.next(&mut body) else {
                return;
            };
            hist[cmd.id as usize & 63] += 1;
            let len = cmd.data.len();
            if len == size && (1..=6).contains(&word(cmd.data, size - 24)) {
                id = cmd.id;
                count += 1
            }
            if layout == Layout::Old
                && matches!(len, 0x130 | 0x138)
                && (1..=6).contains(&word(cmd.data, 0x120))
            {
                old_id = cmd.id;
                old_count += 1;
                old_size = len;
            }
        }
        self.scanned = true;
        unsafe {
            let mut text = [0; 512];
            let mut used = 0;
            for (i, v) in hist.iter().enumerate().filter(|&(_, v)| *v != 0) {
                let left = text.len() - used;
                let len = snprintf(
                    text.as_mut_ptr().add(used),
                    left,
                    c" %d×%d".as_ptr(),
                    i as i32,
                    *v,
                ) as usize;
                if len >= left {
                    text[used] = 0;
                    break;
                }
                used += len;
            }
            log!(
                c"[dm] audren: first-frame commands %u, by command ID: %s",
                n,
                text.as_ptr()
            );
            if hist[self.id as usize & 63] != 0 {
                return;
            }
            if count == 1 {
                log!(c"[dm] audren: no command with ID %#x in the command list; the only 0x148-byte command is ID %#x, taking it as DeviceSink",self.id,id);
                self.id = id;
            } else if count == 0 && old_count == 1 {
                log!(c"[dm] audren: no command with ID %#x in the command list; the only %#x-byte command is ID %#x, taking it as the SDK %d DeviceSink",self.id,old_size as i32,old_id,if old_size==0x138{5}else{4});
                self.id = old_id;
                self.legacy_size = old_size;
            } else {
                log!(c"[dm] [RED] audren: no DeviceSink (ID %#x) in the command list, %d commands of %#x bytes: the game will have no sound",self.id,count,size as i32);
            }
        }
    }

    unsafe fn capture(&mut self, index: usize, list: &[u8], f: &mut Frame) -> Option<usize> {
        let body = list.get(32..)?;
        let n = word(list, 4);
        let layout = self.detect(body, n)?;
        let mut rest = body;
        for i in 0..n {
            if layout.next(&mut rest).is_none() {
                if !self.malformed {
                    self.malformed = true;
                    unsafe {
                        log!(c"[dm] [RED] audren: command %u in the command list is malformed (offset %#zx, list %#zx bytes)",i,list.len()-rest.len(),list.len())
                    }
                }
                return None;
            }
        }
        if !self.scanned && n > 4 {
            self.scan(layout, body, n)
        }
        let mut rest = body;
        let q = (0..n).find_map(|_| {
            let cmd = layout.next(&mut rest)?;
            (cmd.id == self.id && cmd.on).then_some(cmd.data)
        })?;
        let mix = address(list, 8) as *const i32;
        let planes = word(list, 16);
        let samples = word(list, 20);
        let rate = word(list, 24);
        let at = if self.legacy_size != 0 {
            0x120
        } else if layout == Layout::Compact {
            0x128
        } else {
            0x130
        };
        let narrow = self.legacy_size == 0x130;
        if mix.is_null() || q.len() < at + 4 + if narrow { 6 } else { 12 } {
            return None;
        }
        let inputs = word(q, at);
        let k = inputs.min(6);
        let channel = |i: usize| {
            if narrow {
                i32::from(q[at + 4 + i] as i8)
            } else {
                i32::from(half(q, at + 4 + 2 * i))
            }
        };
        if !f.logged {
            f.logged = true;
            unsafe {
                log!(c"[dm] audren: DeviceSink inputs %u (%d %d …) rate %u samples per frame %u mix buffer %p upsample buffer %p%s",inputs,if k>0{channel(0)}else{-1},if k>1{channel(1)}else{-1},rate,samples,mix,address(q,at-8)as Ptr,if rate==32000{c" (32 kHz: resampled to 48 kHz on the host)"}else{c""}.as_ptr())
            }
        }
        if k == 0
            || samples as usize
                > if rate == 48000 {
                    FRAME
                } else {
                    FRAME * 2 / 3 - 1
                }
        {
            return None;
        }
        if !matches!(rate, 48000 | 32000) {
            if !self.bad_rate {
                self.bad_rate = true;
                unsafe {
                    log!(c"[dm] [RED] audren: renderer sample rate %u (the SDK takes 32000 or 48000): no sound",rate)
                }
            }
            return None;
        }
        let mut channels = [ptr::null(); 6];
        for (i, plane) in channels.iter_mut().take(k as usize).enumerate() {
            let id = u32::try_from(channel(i)).ok()?;
            if planes != 0 && id >= planes {
                return None;
            }
            *plane = mix.wrapping_add(id as usize * samples as usize);
        }
        let mut loud = 0;
        // SAFETY: the SDK owns the listed input planes until Process returns
        // to the caller. The frame lock gives the kernel exclusive history.
        let got = unsafe {
            feo_audio_sink(
                channels.as_ptr(),
                k,
                samples,
                rate,
                f.history.as_mut_ptr(),
                &mut f.phase,
                f.pcm.as_mut_ptr(),
                &mut loud,
            )
        };
        f.count += 1;
        f.loud += u64::from(loud != 0);
        if f.count == 200 || f.count.is_multiple_of(12000) {
            unsafe {
                log!(
                    c"[dm] audren: renderer %d rendered %llu frames, %llu of them not silent",
                    index as i32,
                    f.count,
                    f.loud
                )
            }
        }
        Some(got as usize)
    }
}

// Find the mutex actually used by Update (newer SDKs delegate to UpdateImpl).
// The first call can go via an arm64 PLT stub that loads its destination
// from the GOT with adrp x16 / ldr x17. Only accept a known lock function.
unsafe fn target(pc: *const u32) -> Ptr {
    unsafe {
        let a = pc.read();
        let l = pc.add(1).read();
        if a & 0x9f00_001f != 0x9000_0010 || l & 0xffc0_03ff != 0xf940_0211 {
            return pc.cast_mut().cast();
        }
        let bits = (((a >> 5) & 0x7ffff) << 2) | ((a >> 29) & 3);
        let delta = ((bits << 11) as i32 >> 11) as isize * 4096;
        let page = (pc.addr() & !4095).wrapping_add_signed(delta);
        (page as *const Ptr)
            .add(((l >> 10) & 0xfff) as usize)
            .read()
    }
}
unsafe fn lock_offset(name: &CStr) -> Option<(usize, bool)> {
    unsafe {
        let code = guest_sym(name.as_ptr()).cast::<u32>();
        if code.is_null() {
            return None;
        }
        let os = guest_sym(LOCK.as_ptr());
        let sdk = guest_sym(SDK_LOCK.as_ptr());
        let mut this = 1u32;
        let mut add = [None; 32];
        let mut x0 = None;
        for i in 0..24 {
            let pc = code.add(i);
            let w = pc.read();
            let rd = (w & 31) as usize;
            let rn = (w >> 5) & 31;
            let rm = ((w >> 16) & 31) as usize;
            if w & 0xffe0_ffe0 == 0xaa00_03e0 {
                if this >> rm & 1 != 0 {
                    this |= 1 << rd
                }
                if rd == 0 {
                    x0 = add[rm]
                } else {
                    add[rd] = add[rm]
                }
            } else if w & 0xffc0_0000 == 0x9100_0000 && rn != 31 && this >> rn & 1 != 0 {
                add[rd] = Some(((w >> 10) & 0xfff) as usize);
                if rd == 0 {
                    x0 = add[0]
                }
            } else if w & 0xfc00_0000 == 0x9400_0000 {
                let offset = x0?;
                let p = target(pc.wrapping_offset(((w << 6) as i32 >> 6) as isize));
                return (!p.is_null() && (p == os || p == sdk)).then_some((offset, p == os));
            }
        }
        None
    }
}
#[repr(C)]
struct Span {
    data: Param,
    len: usize,
}
type Query = unsafe extern "C" fn(Ptr) -> i32;
enum Generator {
    Modern(unsafe extern "C" fn(Ptr, Ptr, usize) -> Span),
    Classic {
        mode: Query,
        device: Query,
        buffer: unsafe extern "C" fn(Ptr) -> Ptr,
        size: unsafe extern "C" fn(Ptr) -> usize,
        generate: unsafe extern "C" fn(Ptr, Ptr, usize) -> usize,
    },
}
struct Processor {
    generator: Generator,
    offset: usize,
    lock: Action,
    unlock: Action,
    limit: unsafe extern "C" fn(Ptr, u32),
    setup: unsafe extern "C" fn(Ptr, Param, usize),
    process: Action,
    decoder: Decoder,
    total: u64,
    peak: u64,
    count: u32,
}
static PROCESSOR: Mutex<Option<Processor>> = Mutex::new(None);
#[repr(C, align(16))]
struct Scratch([u64; 16]);
impl Processor {
    unsafe fn load() -> Self {
        unsafe {
            let span = guest_sym(
                c"_ZN2nn5audio6server17AudioRenderSystem15GenerateCommandENS_4SpanISt4byteEE"
                    .as_ptr(),
            );
            let modern = !span.is_null();
            let generator = if modern {
                Generator::Modern(std::mem::transmute::<
                    Ptr,
                    unsafe extern "C" fn(Ptr, Ptr, usize) -> Span,
                >(span))
            } else {
                Generator::Classic{
                    mode:sdk!(c"_ZNK2nn5audio6server17AudioRenderSystem16GetExecutionModeEv",Query),
                    device:sdk!(c"_ZNK2nn5audio6server17AudioRenderSystem18GetRenderingDeviceEv",Query),
                    buffer:sdk!(c"_ZNK2nn5audio6server17AudioRenderSystem26GetCommandBufferWorkBufferEv",unsafe extern "C" fn(Ptr)->Ptr),
                    size:sdk!(c"_ZNK2nn5audio6server17AudioRenderSystem30GetCommandBufferWorkBufferSizeEv",unsafe extern "C" fn(Ptr)->usize),
                    generate:sdk!(c"_ZN2nn5audio6server17AudioRenderSystem15GenerateCommandEPvm",unsafe extern "C" fn(Ptr,Ptr,usize)->usize),
                }
            };
            let (offset,os)=lock_offset(UPDATE).or_else(||lock_offset(c"_ZN2nn5audio6server17AudioRenderSystem10UpdateImplEPvmS3_mPKvm")).unwrap_or_else(||{
                let offset=if modern{0x2d0usize}else{0x1f0};
                log!(c"[dm] [RED] audren: no update lock read off AudioRenderSystem::Update or UpdateImpl: keeping +%#zx, where command generation may race the game's RequestUpdate",offset);
                (offset,false)
            });
            let (lock, unlock) = if os {
                (LOCK, c"_ZN2nn2os11UnlockMutexEPNS0_9MutexTypeE")
            } else {
                (SDK_LOCK, c"_ZN2nn2os12SdkMutexType6UnlockEv")
            };
            log!(
                c"[dm] audren: AudioRenderSystem in the SDK %s layout (update lock %s at +%#zx)",
                if modern { c"20" } else { c"16" }.as_ptr(),
                if os {
                    c"nn::os::MutexType"
                } else {
                    c"SdkMutexType"
                }
                .as_ptr(),
                offset
            );
            Self {
                generator,
                offset,
                lock: sdk!(lock, Action),
                unlock: sdk!(unlock, Action),
                limit: sdk!(
                    c"_ZN2nn5audio3dsp20CommandListProcessor17SetProcessTimeMaxEj",
                    unsafe extern "C" fn(Ptr, u32)
                ),
                setup: sdk!(
                    c"_ZN2nn5audio3dsp20CommandListProcessor5SetupEPKvm",
                    unsafe extern "C" fn(Ptr, Param, usize)
                ),
                process: sdk!(c"_ZN2nn5audio3dsp20CommandListProcessor7ProcessEv", Action),
                decoder: Decoder {
                    id: if modern { 0x14 } else { 0x13 },
                    ..Decoder::default()
                },
                total: 0,
                peak: 0,
                count: 0,
            }
        }
    }
    unsafe fn render(&mut self, index: usize, sys: Ptr) -> u32 {
        unsafe {
            let (mode, device) = match self.generator {
                Generator::Modern(_) => (
                    field(sys.cast(), 0x4c) as i32,
                    field(sys.cast(), 0x48) as i32,
                ),
                Generator::Classic { mode, device, .. } => (mode(sys), device(sys)),
            };
            if mode != 1 || device != 1 {
                return 0x40299;
            }
            let start = now_ns();
            let mutex = sys.byte_add(self.offset);
            (self.lock)(mutex);
            let span = match self.generator {
                Generator::Modern(generate) => generate(
                    sys,
                    sys.byte_add(0xf8).cast::<Ptr>().read_unaligned(),
                    sys.byte_add(0x100).cast::<usize>().read_unaligned(),
                ),
                Generator::Classic {
                    buffer,
                    size,
                    generate,
                    ..
                } => {
                    let data = buffer(sys);
                    Span {
                        data: data.cast(),
                        len: generate(sys, data, size(sys)),
                    }
                }
            };
            (self.unlock)(mutex);
            let a = &RENDERERS[index];
            a.renders.fetch_add(1, SeqCst);
            let mut scratch = Scratch([0; 16]);
            let proc = (&raw mut scratch).cast();
            (self.limit)(proc, u32::MAX);
            (self.setup)(proc, span.data, span.len);
            (self.process)(proc);
            let list = if span.data.is_null() || span.len > isize::MAX as usize {
                &[]
            } else {
                slice::from_raw_parts(span.data, span.len)
            };
            let mut frame = a.frame.lock().unwrap();
            frame.samples = self.decoder.capture(index, list, &mut frame).unwrap_or(0);
            let elapsed = now_ns().saturating_sub(start);
            self.total = self.total.saturating_add(elapsed);
            self.peak = self.peak.max(elapsed);
            self.count += 1;
            if self.count == 2000 {
                log!(c"[dm] audren: render time mean %.2f ms / max %.2f ms (5 ms budget per frame, last 2000 frames)",(self.total/2000)as f64/1e6,self.peak as f64/1e6);
                self.count = 0;
                self.total = 0;
                self.peak = 0;
            }
            0
        }
    }
}
static IMPL_OFFSET: AtomicUsize = AtomicUsize::new(0);
unsafe fn system_offset() -> usize {
    let cached = IMPL_OFFSET.load(SeqCst);
    if cached != 0 {
        return cached - 1;
    }
    let mut off = 0x60usize;
    unsafe {
        let f = guest_sym(IMPL_EXEC.as_ptr()).cast::<u32>();
        if !f.is_null() {
            for i in 0..16 {
                let w = f.add(i).read();
                if w & 0xffc0_03e0 == 0x9100_0000 {
                    off = ((w >> 10) & 0xfff) as usize;
                    break;
                }
                if w & 0x7c00_0000 == 0x1400_0000 {
                    break;
                }
            }
        }
        if IMPL_OFFSET.swap(off + 1, SeqCst) == 0 {
            log!(
                c"[dm] audren: AudioRenderSystem at +%#zx in AudioRendererImpl",
                off
            )
        }
    }
    off
}
unsafe fn execute(sys: Ptr, original: &CStr, arg: Ptr) -> u32 {
    unsafe {
        let (index, manual) = owner(sys, true);
        if manual {
            return sdk!(original, unsafe extern "C" fn(Ptr) -> u32)(arg);
        }
        let Some(i) = index else {
            log!(c"[dm] [RED] audren: a render of a renderer the host did not open");
            return FAIL;
        };
        PROCESSOR
            .lock()
            .unwrap()
            .get_or_insert_with(|| Processor::load())
            .render(i, sys)
    }
}
unsafe extern "C" fn impl_exec(obj: Ptr) -> u32 {
    unsafe { execute(obj.byte_add(system_offset()), IMPL_EXEC, obj) }
}
unsafe extern "C" fn sys_exec(sys: Ptr) -> u32 {
    unsafe { execute(sys, SYS_EXEC, sys) }
}
type Update = unsafe extern "C" fn(Ptr, Ptr, usize, Ptr, usize, *const c_void, usize) -> u32;
unsafe extern "C" fn update(
    sys: Ptr,
    out: Ptr,
    on: usize,
    perf: Ptr,
    pn: usize,
    input: *const c_void,
    n: usize,
) -> u32 {
    unsafe {
        let original = sdk!(UPDATE, Update);
        let call = || original(sys, out, on, perf, pn, input, n);
        let (Some(i), false) = owner(sys, false) else {
            return call();
        };
        let a = &RENDERERS[i];
        let mut state = a.lock();
        state.updates += 1;
        let renders = a.renders.load(SeqCst);
        if state.updates < 200 && !getenv(c"DM_AUDREN_TRACE".as_ptr()).is_null() {
            log!(
                c"[dm] audren update #%llu t=%.3f ms, %llu frames rendered since the last update",
                state.updates,
                now_ns() as f64 / 1e6,
                renders.wrapping_sub(state.last)
            );
        }
        let result = call();
        if result == 0 && state.event != 0 {
            let ev = state.event as Ptr;
            if state.kernel {
                hle_clear_system_event(ev)
            } else {
                let clear =
                    guest_sym(c"_ZN2nn2os16ClearSystemEventEPNS0_15SystemEventTypeE".as_ptr());
                if !clear.is_null() {
                    std::mem::transmute::<Ptr, Action>(clear)(ev)
                }
            }
        }
        state.last = renders;
        result
    }
}

static VOLUME: AtomicU32 = AtomicU32::new(1f32.to_bits());
static AUTO: AtomicU32 = AtomicU32::new(0);
static NOTIFY: AtomicU32 = AtomicU32::new(0);
static OUTPUT: AtomicU64 = AtomicU64::new(0);
static SWITCH: AtomicU64 = AtomicU64::new(0);
static INPUT_BOUND: AtomicBool = AtomicBool::new(false);
static LEGACY: AtomicU64 = AtomicU64::new(0);
static INPUTS: Mutex<[(usize, u64); 8]> = Mutex::new([(0, 0); 8]);
unsafe extern "C" fn active(name: Ptr) {
    const NAME: &[u8] = b"AudioBuiltInSpeakerOutput";
    if !name.is_null() {
        unsafe {
            name.write_bytes(0, 256);
            name.cast::<u8>()
                .copy_from_nonoverlapping(NAME.as_ptr(), NAME.len())
        }
    }
}
unsafe extern "C" fn list(names: Ptr, count: i32) -> i32 {
    if names.is_null() || count <= 0 {
        return 0;
    }
    unsafe { active(names) }
    1
}
extern "C" fn channels() -> i32 {
    unsafe { dm_audio_route() }
}
extern "C" fn set_volume(_: *const c_void, v: f32) {
    VOLUME.store(v.to_bits(), SeqCst)
}
extern "C" fn volume(_: *const c_void) -> f32 {
    f32::from_bits(VOLUME.load(SeqCst))
}
extern "C" fn set_auto(v: u32) {
    AUTO.store(v & 1, SeqCst)
}
extern "C" fn auto() -> u32 {
    AUTO.load(SeqCst)
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_device_changed() {
    unsafe {
        hle_signal_system_event_binding(OUTPUT.load(SeqCst));
        hle_signal_system_event_binding(SWITCH.load(SeqCst));
    }
}
unsafe extern "C" fn notify(ev: Ptr) -> u32 {
    if NOTIFY.compare_exchange(0, 2, SeqCst, SeqCst).is_err() {
        return BUSY;
    }
    unsafe {
        dm_audio_route();
        hle_bind_system_event(ev, 0);
        OUTPUT.store(hle_system_event_binding(ev), SeqCst)
    }
    NOTIFY.store(1, SeqCst);
    0
}
unsafe extern "C" fn release(ev: Ptr) {
    if NOTIFY.compare_exchange(1, 2, SeqCst, SeqCst).is_err() {
        return;
    }
    OUTPUT.store(0, SeqCst);
    unsafe { sdk!(DESTROY, Action)(ev) }
    NOTIFY.store(0, SeqCst)
}
unsafe extern "C" fn switch(ev: Ptr) {
    unsafe {
        dm_audio_route();
        hle_bind_system_event(ev, 0);
        SWITCH.store(hle_system_event_binding(ev), SeqCst)
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_device_changed() {
    // Snapshot lifetime IDs so signaling cannot hold the registry lock.
    let legacy = LEGACY.load(SeqCst);
    let slots = *INPUTS.lock().unwrap();
    for id in std::iter::once(legacy)
        .chain(slots.map(|(_, id)| id))
        .filter(|&id| id != 0)
    {
        unsafe {
            hle_signal_system_event_binding(id);
        }
    }
}
unsafe extern "C" fn legacy_input(ev: Ptr) -> u32 {
    if INPUT_BOUND.swap(true, SeqCst) {
        return BUSY;
    }
    unsafe {
        dm_audio_input_watch();
        hle_bind_system_event(ev, 0);
        LEGACY.store(hle_system_event_binding(ev), SeqCst)
    }
    0
}
unsafe extern "C" fn input(ev: Ptr) -> u32 {
    if ev.is_null() {
        return FAIL;
    }
    let i = {
        let mut slots = INPUTS.lock().unwrap();
        if slots.iter().any(|&(key, _)| key == ev as usize) {
            return BUSY;
        }
        let Some(i) = slots.iter().position(|&(key, _)| key == 0) else {
            return FAIL;
        };
        slots[i] = (ev as usize, 0);
        i
    };
    let id = unsafe {
        dm_audio_input_watch();
        hle_bind_system_event(ev, 1);
        hle_system_event_binding(ev)
    };
    INPUTS.lock().unwrap()[i].1 = id;
    0
}
unsafe extern "C" fn release_input(ev: Ptr) {
    let i = {
        let mut slots = INPUTS.lock().unwrap();
        let Some(i) = slots
            .iter()
            .position(|&(key, id)| key == ev as usize && id != 0)
        else {
            return;
        };
        slots[i].1 = 0;
        i
    };
    unsafe { sdk!(DESTROY, Action)(ev) }
    INPUTS.lock().unwrap()[i] = (0, 0);
}
#[unsafe(no_mangle)]
extern "C" fn dm_audren_stop_all() {
    for (i, a) in RENDERERS.iter().enumerate() {
        a.open.store(false, SeqCst);
        if OWNERS.lock().unwrap()[i].obj != 0 {
            a.stop(true)
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_audren_teardown_post() {
    // Threads have been parked. Release the host's allocations directly,
    // without calling back into an SDK that may have been unmapped.
    for (i, a) in RENDERERS.iter().enumerate() {
        let o = std::mem::take(&mut OWNERS.lock().unwrap()[i]);
        if o.obj == 0 {
            continue;
        }
        a.open.store(false, SeqCst);
        let session = std::mem::take(&mut *a.state.lock().unwrap());
        unsafe {
            if session.output != 0 {
                dm_pcmout_close(session.output as Ptr)
            }
            free(objmap_del(o.obj as Ptr));
            free(a.thread.swap(0, SeqCst) as Ptr);
        }
    }
    *EVENT_OWNERS.lock().unwrap() = [0; MAX];
    *PROCESSOR.lock().unwrap() = None;
    *EXECUTING.lock().unwrap() = 0;
    PAUSED.store(false, SeqCst);
    IMPL_OFFSET.store(0, SeqCst);
    IN_PROCESS.store(-1, SeqCst);
    VOLUME.store(1f32.to_bits(), SeqCst);
    AUTO.store(0, SeqCst);
    NOTIFY.store(0, SeqCst);
    OUTPUT.store(0, SeqCst);
    SWITCH.store(0, SeqCst);
    INPUT_BOUND.store(false, SeqCst);
    LEGACY.store(0, SeqCst);
    *INPUTS.lock().unwrap() = [(0, 0); 8];
}

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
pub static feo_audren_services:[Entry;25]=[
service!(SIZE,c"renderer work buffer: DSP service budget, with extra local CPU backend storage supplied by the host",work_size(Param)->usize),
service!(OPEN,c"open the renderer (with event): CPU rendering + manual execution, the host starts a render thread",open(*mut Ptr,Ptr,Param,Ptr,usize)->u32),
service!(OPEN0,c"open the renderer (no event): CPU rendering + manual execution, the host starts a render thread",open0(*mut Ptr,Param,Ptr,usize)->u32),
service!(CLOSE,c"close the renderer: stop the host render thread first, then hand over to the SDK",close(Ptr,Ptr)),
service!(ALLOCATE,c"upsampler for a DeviceSink below 48 kHz: none with CPU rendering (no manager), the host resamples its output",allocate(Ptr)->Ptr),
service!(IMPL_EXEC,c"render one frame manually: SDK generates commands + CPU processing, the host takes the DeviceSink output",impl_exec(Ptr)->u32),
service!(SYS_EXEC,c"render one frame manually (SDK 20, reached through the PLT): same as above, through the host's locked rendering",sys_exec(Ptr)->u32),
service!(UPDATE,c"renderer update: run the SDK update and clear the renderer event atomically against rendering, as Horizon's service does",update(Ptr,Ptr,usize,Ptr,usize,*const c_void,usize)->u32),
service!(c"_ZN2nn5audio25ListAudioOutputDeviceNameEPNS0_15AudioDeviceNameEi",c"output device list: 1 built-in speaker",list(Ptr,i32)->i32),
service!(c"_ZN2nn5audio30GetActiveAudioOutputDeviceNameEPNS0_15AudioDeviceNameE",c"active output device: built-in speaker",active(Ptr)),
service!(c"_ZN2nn5audio19ListAudioDeviceNameEPNS0_15AudioDeviceNameEi",c"output device list (SDK 12 name): 1 built-in speaker",list(Ptr,i32)->i32),
service!(c"_ZN2nn5audio24GetActiveAudioDeviceNameEPNS0_15AudioDeviceNameE",c"active output device (SDK 12 name): built-in speaker",active(Ptr)),
service!(c"_ZN2nn5audio41GetActiveAudioDeviceChannelCountForOutputEv",c"output channel count: the route's (6 on a six-channel device, else 2)",channels()->i32),
service!(c"_ZN2nn5audio26SetAudioDeviceOutputVolumeEPKNS0_15AudioDeviceNameEf",c"device volume; kept for the getter, not applied by the host",set_volume(*const c_void,f32)),
service!(c"_ZN2nn5audio26GetAudioDeviceOutputVolumeEPKNS0_15AudioDeviceNameE",c"device volume: what the game last set (1.0 at start)",volume(*const c_void)->f32),
service!(c"_ZN2nn5audio40SetDeviceOutputVolumeAutoTuneModeEnabledEb",c"device volume auto-tune; kept for the getter, not applied by the host",set_auto(u32)),
service!(c"_ZN2nn5audio39IsDeviceOutputVolumeAutoTuneModeEnabledEv",c"device volume auto-tune: what the game last set (off at start)",auto()->u32),
service!(c"_ZN2nn5audio39AcquireAudioDeviceNotificationForOutputEPNS_2os11SystemEventE",c"output device change notification: signaled when the host route changes",notify(Ptr)->u32),
service!(c"_ZN2nn5audio36AcquireAudioOutputDeviceNotificationEPNS_2os11SystemEventE",c"output device change notification (SDK 21 name): follows the host route",notify(Ptr)->u32),
service!(c"_ZN2nn5audio36ReleaseAudioOutputDeviceNotificationEPNS_2os11SystemEventE",c"release the output device change notification (SDK 21 name): the event is destroyed",release(Ptr)),
service!(c"_ZN2nn5audio38AcquireAudioDeviceNotificationForInputEPNS_2os11SystemEventE",c"input device change notification: signaled when host input devices change (with DM_MIC=1)",legacy_input(Ptr)->u32),
service!(c"_ZN2nn5audio35AcquireAudioInputDeviceNotificationEPNS_2os11SystemEventE",c"input device change notification (SDK 20+ name): signaled when host input devices change (with DM_MIC=1)",input(Ptr)->u32),
service!(c"_ZN2nn5audio35ReleaseAudioInputDeviceNotificationEPNS_2os11SystemEventE",c"release the input device change notification (SDK 20+ name): the event is destroyed",release_input(Ptr)),
service!(c"_ZN2nn5audio36AcquireAudioDeviceSwitchNotificationEPNS_2os11SystemEventE",c"output device switch notification (SDK 7 name): follows the host route",switch(Ptr)),
service!(c"_ZN2nn5audio21GetActiveChannelCountEv",c"output channel count (SDK 7 name): the route's",channels()->i32),
];
