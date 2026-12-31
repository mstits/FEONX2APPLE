// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! audren:u for SDKs that send renderer updates through HIPC. Requests and
//! rendering serialize on one renderer's state. The output device owns each
//! submitted stereo buffer until it releases it or closes.
use crate::{
    mixer::{Voice, feo_mixer_output, feo_mixer_render},
    service::{Answer, Buffer, Request, Service, dm_log, hle_new_event},
};
use std::{
    cell::UnsafeCell,
    collections::TryReserveError,
    ffi::{c_char, c_void},
    ptr::null_mut,
    slice,
    sync::{
        Condvar, Mutex,
        atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering::SeqCst},
    },
    time::Duration,
};

const FAIL: u32 = 0x2a2;
const INVALID_ARGUMENT: u32 = 0x2c99;
const HEADER: usize = 0x40;
const FRAME_MAX: usize = 1024;
const WIDTH: usize = 24;
const BUFFERS: usize = 4;
const BEHAVIOUR: usize = 0xb0;
const PERFORMANCE: usize = 0x10;
type Handle = *mut c_void;
type Action = unsafe extern "C" fn(Handle);
type Mix = [u8; 0x930];
type Resource = [u8; 0x70];
type Effect = [u8; 0xc0];
type Sink = [u8; 0x140];

unsafe extern "C" {
    static mut g_is_arm32: i32;
    static mut g_guest32_base: *mut u8;
    fn sf_session_lifecycle(
        name: *const c_char,
        answer: Option<Answer>,
        ctx: Handle,
        close: Option<Action>,
        stop: Option<Action>,
        teardown: Option<Action>,
    ) -> u32;
    fn hle_dup_readable_handle(read: u32) -> u32;
    fn hle_signal_event_handle(write: u32) -> i32;
    fn svc_thread(number: i32, registers: *mut u64) -> i32;
    fn dm_audren_work_size(parameter: *const u8, revision: u32) -> usize;
    fn dm_guest_thread_spawn(
        entry: Option<Action>,
        ctx: Handle,
        priority: i32,
        stack: usize,
    ) -> Handle;
    fn dm_guest_thread_join(thread: Handle);
    fn dm_pcmout_open(channels: i32) -> Handle;
    fn dm_pcmout_start(output: Handle);
    fn dm_pcmout_append(output: Handle, buffer: Handle) -> i32;
    fn dm_pcmout_released(output: Handle) -> Handle;
    fn dm_pcmout_wait(output: Handle, ms: i32);
    fn dm_pcmout_wake(output: Handle);
    fn dm_pcmout_close(output: Handle);
    fn free(p: Handle);
}

static LOGGED: AtomicBool = AtomicBool::new(false);
static LONG_REPLY: AtomicBool = AtomicBool::new(false);

macro_rules! log {
    ($format:expr $(, $arg:expr)* $(,)?) => {{
        unsafe { dm_log($format.as_ptr() $(, $arg)*) }
    }};
}

fn word(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(data[at..at + 4].try_into().unwrap())
}

fn put(data: &mut [u8], at: usize, value: usize) {
    data[at..at + 4].copy_from_slice(&(value as u32).to_le_bytes());
}

fn records<const N: usize>(data: &[u8]) -> Option<&[[u8; N]]> {
    let (items, rest) = data.as_chunks();
    rest.is_empty().then_some(items)
}

// REV2 lays the resources before voices, despite the opposite order in
// the header. REV5 adds RenderInfo to the reply. REV7 can send only the
// changed mixes, each addressed by ID instead of array position.
struct Update<'a> {
    revision: u32,
    pools: &'a [[u8; 0x20]],
    resources: &'a [Resource],
    voices: &'a [[u8; 0x170]],
    effects: &'a [Effect],
    mixes: &'a [Mix],
    sinks: &'a [Sink],
    splitters: usize,
    dirty: bool,
    render_info: usize,
}

impl<'a> Update<'a> {
    fn parse(data: &'a [u8]) -> Option<Self> {
        let revision = word(data, 0);
        let number = if revision & 0xff_ffff == 0x56_4552 {
            (revision >> 24).wrapping_sub(u32::from(b'0'))
        } else {
            0
        };
        let mut sections = data.get(HEADER..word(data, 0x3c) as usize)?;
        let mut take = |at| {
            let (section, rest) = sections.split_at_checked(word(data, at) as usize)?;
            sections = rest;
            Some(section)
        };
        take(4)?;
        let pools = records(take(8)?)?;
        let resources = records(take(0x10)?)?;
        let voices = records(take(0xc)?)?;
        let effects = records(take(0x14)?)?;
        let splitters = take(0x24)?.len();
        let mix = take(0x18)?;
        let dirty = number >= 7 && mix.len() >= 0x20 && word(mix, 0) == 0xcafe_babe;
        let mixes = records(if dirty { &mix[0x20..] } else { mix })?;
        if dirty && mixes.len() != word(mix, 4) as usize {
            return None;
        }
        let sinks = records(take(0x1c)?)?;
        take(0x20)?;
        sections.is_empty().then_some(Self {
            revision,
            pools,
            resources,
            voices,
            effects,
            mixes,
            sinks,
            splitters,
            dirty,
            render_info: if number >= 5 { 16 } else { 0 },
        })
    }

    fn reply_size(&self) -> usize {
        HEADER
            + 16 * (self.pools.len() + self.voices.len() + self.effects.len())
            + 32 * self.sinks.len()
            + PERFORMANCE
            + BEHAVIOUR
            + self.render_info
    }

    fn reply(&self, out: &mut [u8], state: &State, frames: u64) {
        out.fill(0);
        let size = out.len();
        for (field, value) in [
            (0, self.revision as usize),
            (4, BEHAVIOUR),
            (8, self.pools.len() * 16),
            (0xc, self.voices.len() * 16),
            (0x14, self.effects.len() * 16),
            (0x1c, self.sinks.len() * 32),
            (0x20, PERFORMANCE),
            (0x28, self.render_info),
            (0x3c, size),
        ] {
            put(out, field, value);
        }
        let (mut replies, _) = out[HEADER..].as_chunks_mut::<16>();
        for pool in self.pools {
            replies[0][0] = match word(pool, 0x10) {
                4 => 5, // attach
                2 => 3, // detach
                _ => 0,
            };
            replies = &mut replies[1..];
        }
        for voice in &state.voices {
            voice.report(&mut replies[0]);
            replies = &mut replies[1..];
        }
        for effect in self.effects {
            replies[0][0] = if effect[0] == 0 {
                0
            } else if effect[2] != 0 {
                3
            } else {
                4
            };
            replies = &mut replies[1..];
        }
        if self.render_info != 0 {
            out[size - 16..size - 8].copy_from_slice(&frames.to_le_bytes());
        }
    }
}

#[derive(Default)]
struct State {
    voices: Vec<Voice>,
    resources: Vec<Resource>,
    effects: Vec<Effect>,
    mixes: Vec<Mix>,
    sinks: Vec<Sink>,
    planes: Vec<f32>,
    warnings: u32,
    started: bool,
    time_limit: u32,
    active: bool,
    output: Handle,
}

fn reserve<T>(items: &mut Vec<T>, len: usize) -> Result<(), TryReserveError> {
    items.try_reserve_exact(len.saturating_sub(items.len()))
}

impl State {
    fn apply(&mut self, update: &Update<'_>, samples: usize) -> Result<(), TryReserveError> {
        let incoming = if update.dirty {
            update
                .mixes
                .iter()
                .map(|m| word(m, 0x10) as usize)
                .filter(|&id| id < 256)
                .max()
                .map_or(0, |id| id + 1)
        } else {
            update.mixes.len()
        };
        let count = self.mixes.len().max(incoming);
        let planes = count * WIDTH * samples;
        // Do all fallible growth before publishing any part of the update.
        reserve(&mut self.resources, update.resources.len())?;
        reserve(&mut self.effects, update.effects.len())?;
        reserve(&mut self.sinks, update.sinks.len())?;
        reserve(&mut self.mixes, count)?;
        reserve(&mut self.planes, planes)?;
        reserve(&mut self.voices, update.voices.len())?;
        self.resources.clear();
        self.resources.extend_from_slice(update.resources);
        self.effects.clear();
        self.effects.extend_from_slice(update.effects);
        self.sinks.clear();
        self.sinks.extend_from_slice(update.sinks);
        self.planes.resize(planes, 0.);
        self.mixes.resize(count, [0; 0x930]);
        if update.dirty {
            for mix in update.mixes {
                if let Some(slot) = self.mixes.get_mut(word(mix, 0x10) as usize) {
                    *slot = *mix;
                }
            }
        } else {
            self.mixes[..incoming].copy_from_slice(update.mixes);
        }
        self.voices.resize_with(update.voices.len(), Voice::idle);
        for (voice, parameter) in self.voices.iter_mut().zip(update.voices) {
            voice.update(parameter);
        }
        Ok(())
    }

    fn render(&mut self, rate: i32, frame: &mut [[i16; 2]]) {
        if !self.started {
            frame.fill([0; 2]);
            return;
        }
        // SAFETY: only this worker owns the frame. The state lock pins all
        // records and the 24 planes per mix for the duration of the render.
        unsafe {
            feo_mixer_render(
                (&raw mut self.warnings).cast(),
                self.voices.as_mut_ptr(),
                self.voices.len() as i32,
                self.resources.as_ptr(),
                self.resources.len() as i32,
                rate,
                self.mixes.as_ptr(),
                self.mixes.len() as i32,
                self.effects.as_ptr(),
                self.effects.len() as i32,
                self.sinks.as_ptr(),
                self.sinks.len() as i32,
                self.planes.as_mut_ptr(),
                frame.len() as i32,
                frame.as_mut_ptr(),
                resolve,
                warn,
            );
        }
    }
}

unsafe extern "C" fn resolve(address: u64) -> *mut u8 {
    if address == 0 {
        return null_mut();
    }
    if address <= u32::MAX as u64 && unsafe { g_is_arm32 != 0 } {
        let base = unsafe { g_guest32_base };
        if base.is_null() {
            return null_mut();
        }
        return base.wrapping_add(address as usize);
    }
    address as *mut u8
}

unsafe extern "C" fn warn(owner: Handle, bit: u32, what: *const c_char, value: i32) {
    // The mixer receives only the warning mask, disjoint from its other views.
    let mask = unsafe { &mut *owner.cast::<u32>() };
    if *mask & (1 << bit) == 0 {
        *mask |= 1 << bit;
        log!(c"[dm] [RED] audren:u: %s (%d)", what, value);
    }
}

// hle.h aout_buf, followed by privately owned storage for a stereo block.
#[repr(C)]
struct AudioBuffer {
    next: Handle,
    ptr: *mut [i16; 2],
    capacity: u64,
    size: u64,
    offset: u64,
}
const _: () = assert!(size_of::<AudioBuffer>() == 40);

struct Slot {
    header: AudioBuffer,
    pcm: [[i16; 2]; FRAME_MAX * 3],
}

struct Renderer {
    rate: i32,
    samples: usize,
    mix_buffers: u32,
    event_read: u32,
    event_write: u32,
    open: AtomicBool,
    frames: AtomicU64,
    thread: AtomicPtr<c_void>,
    state: Mutex<State>,
    stopped: Condvar,
    // Keep buffer storage with the session so teardown can reclaim it even
    // if the SDK parked the worker inside a device call.
    buffers: Box<[UnsafeCell<Slot>; BUFFERS]>,
}

impl Renderer {
    fn update(&self, input: Buffer, output: Buffer) -> u32 {
        if input.p.is_null() || !(HEADER as u64..=isize::MAX as u64).contains(&input.size) {
            log!(
                c"[dm] [RED] audren:u: RequestUpdate without an update (%zu bytes)",
                input.size
            );
            return FAIL;
        }
        // The service dispatcher supplies the indicated A/B mappings. Only
        // the first B descriptor is the answer. Performance frames stay intact.
        let data = unsafe { slice::from_raw_parts(input.p, input.size as usize) };
        let Some(update) = Update::parse(data) else {
            log!(c"[dm] [RED] audren:u: update header does not add up (total %#x of %#zx; memory pools %#x voices %#x resources %#x effects %#x mixes %#x sinks %#x)",
                word(data, 0x3c), input.size, word(data, 8), word(data, 12), word(data, 16),
                word(data, 20), word(data, 24), word(data, 28));
            return FAIL;
        };
        let need = update.reply_size();
        if output.p.is_null() || output.size < need as u64 {
            log!(
                c"[dm] [RED] audren:u: the answer needs %#zx bytes, the client's buffer has %#zx",
                need,
                output.size
            );
            return FAIL;
        }
        if output.size != need as u64 && !LONG_REPLY.swap(true, SeqCst) {
            log!(c"[dm] [RED] audren:u: the answer is %#zx bytes, the client's buffer %#zx (SDK 1.3.1 aborts unless they are equal)", need, output.size);
        }
        // When mappings alias, build a separate reply until all input reads
        // finish. Ordinary updates write directly to the client buffer.
        let start = output.p.addr();
        let overlaps = start < input.p.addr().saturating_add(data.len())
            && input.p.addr() < start.saturating_add(need);
        let mut temporary = Vec::new();
        let mut state = self.state.lock().unwrap();
        if (overlaps && reserve(&mut temporary, need).is_err())
            || state.apply(&update, self.samples).is_err()
        {
            log!(c"[dm] [RED] audren:u: out of memory for the renderer's state");
            return FAIL;
        }
        if !LOGGED.swap(true, SeqCst) {
            log!(c"[dm] audren:u: first update: %d memory pools, %d voices, %d channel resources, %d effects, %d mixes, %d sinks, splitters %#x bytes, answer %#zx",
                update.pools.len() as i32, state.voices.len() as i32, state.resources.len() as i32,
                state.effects.len() as i32, state.mixes.len() as i32, state.sinks.len() as i32,
                update.splitters as u32, need);
        }
        let frames = self.frames.load(SeqCst);
        if overlaps {
            temporary.resize(need, 0);
            update.reply(&mut temporary, &state, frames);
            unsafe { output.p.copy_from_nonoverlapping(temporary.as_ptr(), need) };
        } else {
            let reply = unsafe { slice::from_raw_parts_mut(output.p, need) };
            update.reply(reply, &state, frames);
        }
        0
    }

    fn shutdown(&self) {
        self.open.store(false, SeqCst);
        let state = self.state.lock().unwrap();
        if !state.output.is_null() {
            unsafe { dm_pcmout_wake(state.output) };
        }
    }

    fn stream(&self, output: Handle) {
        let mut free: [*mut AudioBuffer; BUFFERS] = std::array::from_fn(|index| {
            // SAFETY: the sole worker initializes the stable slots once,
            // before publishing their headers to the device.
            let slot = unsafe { &mut *self.buffers[index].get() };
            slot.header.ptr = slot.pcm.as_mut_ptr();
            slot.header.capacity = size_of_val(&slot.pcm) as u64;
            &raw mut slot.header
        });
        let mut available = BUFFERS;
        let mut block = [[0i16; 2]; FRAME_MAX];
        let frame = &mut block[..self.samples];
        let output_bytes = (self.samples * 48_000 / self.rate as usize * 4) as u64;
        let mut phase = 0.;
        let mut history = [0.; 2];
        let mut loud = 0u64;
        log!(c"[dm] audren:u: render thread started (%d Hz, %d samples per frame, paced by the output)", self.rate, self.samples as i32);
        while self.open.load(SeqCst) {
            let buffer = if available > 0 {
                available -= 1;
                free[available]
            } else {
                let released = unsafe { dm_pcmout_released(output) }.cast::<AudioBuffer>();
                if released.is_null() {
                    if self.open.load(SeqCst) {
                        unsafe { dm_pcmout_wait(output, 10) };
                    }
                    continue;
                }
                released
            };
            let started = {
                let mut state = self.state.lock().unwrap();
                state.render(self.rate, frame);
                state.started
            };
            // SAFETY: a free or released header and its PCM belong to the
            // worker until append succeeds. Open validated sample count/rate.
            unsafe {
                feo_mixer_output(
                    frame.as_ptr(),
                    self.samples as i32,
                    self.rate,
                    &mut phase,
                    &mut history,
                    (*buffer).ptr,
                );
                (*buffer).size = output_bytes;
            }
            let count = self.frames.fetch_add(1, SeqCst).wrapping_add(1);
            loud += u64::from(frame.iter().any(|&pair| pair != [0; 2]));
            if matches!(count, 200 | 2000) || count.is_multiple_of(12_000) {
                log!(
                    c"[dm] audren:u: %llu frames rendered, %llu of them not silent",
                    count,
                    loud
                );
            }
            if unsafe { dm_pcmout_append(output, buffer.cast()) } == 0 {
                free[available] = buffer;
                available += 1;
            }
            if started {
                unsafe { hle_signal_event_handle(self.event_write) };
            }
        }
    }
}

// The session owns the context until join or post-park teardown. A normal
// close can race the start of the guest worker, including device creation.
unsafe extern "C" fn worker(ctx: Handle) {
    let renderer = unsafe { &*ctx.cast::<Renderer>() };
    if renderer.open.load(SeqCst) {
        let output = unsafe { dm_pcmout_open(2) };
        renderer.state.lock().unwrap().output = output;
        if renderer.open.load(SeqCst) {
            unsafe { dm_pcmout_start(output) };
        }
        renderer.stream(output);
        renderer.state.lock().unwrap().output = null_mut();
        unsafe { dm_pcmout_close(output) };
    }
    let mut state = renderer.state.lock().unwrap();
    state.active = false;
    renderer.stopped.notify_all();
}

unsafe extern "C" fn stop(ctx: Handle) {
    let renderer = unsafe { &*ctx.cast::<Renderer>() };
    renderer.shutdown();
    let state = renderer.state.lock().unwrap();
    let _wait = renderer
        .stopped
        .wait_timeout_while(state, Duration::from_millis(250), |s| s.active)
        .unwrap();
}

fn valid_event_handle(handle: u32) -> bool {
    !matches!(handle, 0 | u32::MAX)
}

// Close only the service's two ends. Cmd 7 gives the client an independent
// duplicate. After parking the host has already swept the handle table, so
// teardown must never close these numbers again.
fn release_event(read: u32, write: u32) {
    let close_handle = |handle| {
        if valid_event_handle(handle) {
            // CloseHandle takes x0. The SVC dispatcher also reads x30 for tracing.
            let mut registers = [0u64; 32];
            registers[0] = u64::from(handle);
            unsafe { svc_thread(0x16, registers.as_mut_ptr()) };
        }
    };
    close_handle(write);
    if read != write {
        close_handle(read);
    }
}

unsafe extern "C" fn close(ctx: Handle) {
    let renderer = unsafe { &*ctx.cast::<Renderer>() };
    renderer.shutdown();
    let thread = renderer.thread.load(SeqCst);
    if !thread.is_null() {
        unsafe { dm_guest_thread_join(thread) };
    }
    log!(
        c"[dm] audren:u: renderer closed after %llu frames",
        renderer.frames.load(SeqCst)
    );
    let (read, write) = (renderer.event_read, renderer.event_write);
    unsafe { drop(Box::from_raw(ctx.cast::<Renderer>())) };
    release_event(read, write);
}

unsafe extern "C" fn teardown(ctx: Handle) {
    // Guest threads have been parked. Joining or invoking the device here
    // would re-enter a torn-down session. Both shells are malloc-backed.
    let mut renderer = unsafe { Box::from_raw(ctx.cast::<Renderer>()) };
    unsafe {
        free(renderer.state.get_mut().unwrap().output);
        free(*renderer.thread.get_mut());
    }
    LOGGED.store(false, SeqCst);
}

fn reply_word(request: &mut Request, value: u32) -> u32 {
    request.out[..4].copy_from_slice(&value.to_le_bytes());
    request.out_len = 4;
    0
}

unsafe extern "C" fn renderer_answer(raw: *mut Request) -> u32 {
    let Some(q) = (unsafe { raw.as_mut() }) else {
        return FAIL;
    };
    let Some(renderer) = (unsafe { q.ctx.cast::<Renderer>().as_ref() }) else {
        return FAIL;
    };
    match q.cmd {
        0 => return reply_word(q, renderer.rate as u32),
        1 => return reply_word(q, renderer.samples as u32),
        2 => return reply_word(q, renderer.mix_buffers),
        3 => return reply_word(q, u32::from(!renderer.state.lock().unwrap().started)),
        4 => {
            let empty = Buffer {
                p: null_mut(),
                size: 0,
            };
            return renderer.update(
                if q.na == 0 { empty } else { q.a[0] },
                if q.nb == 0 { empty } else { q.b[0] },
            );
        }
        5 | 6 => renderer.state.lock().unwrap().started = q.cmd == 5,
        7 => {
            q.out_copy = unsafe { hle_dup_readable_handle(renderer.event_read) };
            if q.out_copy == 0 {
                return FAIL;
            }
        }
        8 => {
            if q.in_len >= 4 && !q.input.is_null() {
                renderer.state.lock().unwrap().time_limit =
                    unsafe { q.input.cast::<u32>().read_unaligned() };
            }
        }
        9 => return reply_word(q, renderer.state.lock().unwrap().time_limit),
        cmd => log!(
            c"[dm] [RED] audren:u: renderer command %u answered with success and no output",
            cmd
        ),
    }
    0
}

unsafe extern "C" fn manager(raw: *mut Request) -> u32 {
    let Some(q) = (unsafe { raw.as_mut() }) else {
        return FAIL;
    };
    match q.cmd {
        2 => {
            q.out_move = unsafe {
                sf_session_lifecycle(c"audren:d".as_ptr(), None, null_mut(), None, None, None)
            };
            log!(c"[dm] audren:u: audio device service (zeroed answers)");
            return 0;
        }
        0 | 1 => {}
        cmd => {
            log!(
                c"[dm] [RED] audren:u: manager command %u answered with success and no output",
                cmd
            );
            return 0;
        }
    }
    let bytes = if q.cmd == 1 { 0x34 } else { 0x48 };
    if q.input.is_null() || q.in_len < bytes {
        return FAIL;
    }
    let p = unsafe { slice::from_raw_parts(q.input, bytes) };
    let revision = word(p, 0x30);
    let text = p[0x30..].as_ptr().cast::<c_char>();
    let rate = word(p, 0) as i32;
    if q.cmd == 1 {
        let mut size = unsafe { dm_audren_work_size(p.as_ptr(), revision) };
        if size == 0 {
            log!(c"[dm] [RED] audren:u: GetWorkBufferSize for revision %#x, which the service budget does not know: 1 MB", revision);
            size = 0x100000;
        }
        q.out[..8].copy_from_slice(&size.to_le_bytes());
        q.out_len = 8;
        log!(
            c"[dm] audren:u: work buffer %#zx for %d Hz, %d voices, revision %.4s",
            size,
            rate,
            word(p, 0x10) as i32,
            text
        );
        return 0;
    }
    let samples = word(p, 4) as i32;
    if !matches!(rate, 32000 | 48000)
        || !(1..=FRAME_MAX as i32).contains(&samples)
        || samples * 48000 % rate != 0
    {
        log!(c"[dm] [RED] audren:u: OpenAudioRenderer at %d Hz with %d samples per frame, which the host does not render", rate, samples);
        return INVALID_ARGUMENT;
    }
    let mut event_write = 0;
    let event_read = unsafe { hle_new_event(&mut event_write) };
    if !valid_event_handle(event_read)
        || !valid_event_handle(event_write)
        || event_read == event_write
    {
        release_event(event_read, event_write);
        return FAIL;
    }
    let mix_buffers = word(p, 8);
    log!(c"[dm] audren:u: OpenAudioRenderer %d Hz, %d samples per frame, %d mix buffers, %d sub mixes, %d voices, %d sinks, %d effects, %d splitters, revision %.4s, work buffer %#llx",
        rate, samples, mix_buffers as i32, word(p, 12) as i32, word(p, 16) as i32, word(p, 20) as i32,
        word(p, 24) as i32, word(p, 36) as i32, text, u64::from_le_bytes(p[0x38..0x40].try_into().unwrap()));
    let renderer = Box::into_raw(Box::new(Renderer {
        rate,
        samples: samples as usize,
        mix_buffers,
        event_read,
        event_write,
        open: AtomicBool::new(true),
        frames: AtomicU64::new(0),
        thread: AtomicPtr::new(null_mut()),
        state: Mutex::new(State {
            time_limit: 100,
            active: true,
            ..State::default()
        }),
        stopped: Condvar::new(),
        // Slot contains only raw pointers, integers and PCM samples.
        buffers: unsafe { Box::new_zeroed().assume_init() },
    }));
    // Publish the handle to the session after the thread has been created.
    unsafe {
        let thread = dm_guest_thread_spawn(Some(worker), renderer.cast(), 9, 0x10000);
        (*renderer).thread.store(thread, SeqCst);
        if thread.is_null() {
            (*renderer).state.lock().unwrap().active = false;
        }
        q.out_move = sf_session_lifecycle(
            c"audren:r".as_ptr(),
            Some(renderer_answer),
            renderer.cast(),
            Some(close),
            Some(stop),
            Some(teardown),
        );
    }
    0
}

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swsf")]
pub static feo_audren_service: Service = Service::new(c"audren:u", manager);
