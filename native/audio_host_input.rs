// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// Guest AudioIn buffers and InputStream access the same mono capture service.
// The host may advertise RawAudioIn while the actual microphone is disabled.
const AIN_QMAX: usize = 32;
const AIN_STREAM_FRAMES: i32 = 8192;
const ISTREAM_NAME: usize = 64;
const AIN_DEVICE: &CStr = c"AudioVirtualInput";
const VDEV_IN: &CStr = c"RawAudioIn";

unsafe extern "C" {
    fn hle_destroy_system_event(ev: Ptr);
    fn dm_audio_input_available() -> i32;
    fn dm_audio_input_device_name(name: *mut c_char);
    fn dm_audio_input_open(format: i32, channels: i32, rate: i32, frames: i32) -> Ptr;
    fn dm_audio_input_open_muted(format: i32, channels: i32, rate: i32, frames: i32) -> Ptr;
    fn dm_audio_input_close(stream: Ptr);
    fn dm_audio_input_start(stream: Ptr) -> i32;
    fn dm_audio_input_stop(stream: Ptr);
    fn dm_audio_input_purge(stream: Ptr);
    fn dm_audio_input_state(stream: ConstPtr) -> i32;
    fn dm_audio_input_capacity(stream: ConstPtr) -> i32;
    fn dm_audio_input_filled(stream: ConstPtr) -> i32;
    fn dm_audio_input_free(stream: ConstPtr) -> i32;
    fn dm_audio_input_read(stream: Ptr, out: Ptr, frames: i32) -> i32;
    fn dm_audio_input_gain(stream: ConstPtr) -> f32;
    fn dm_audio_input_set_gain(stream: Ptr, gain: f32);
    fn dm_audio_input_set_notify(stream: Ptr, wake: Option<unsafe extern "C" fn(Ptr)>, ctx: Ptr);
    fn dm_audio_input_teardown();
}

// A single FIFO holds both queues. Completed descriptors occupy the prefix
// until the guest takes them back. Flush never needs to allocate or drop one.
struct CaptureBuffer {
    descriptor: *mut AoutBuf,
    data: *mut u8,
    target: usize,
}
struct CaptureQueue {
    buffers: std::collections::VecDeque<CaptureBuffer>,
    released: usize,
    filled: usize,
    started: bool,
}
impl CaptureQueue {
    fn contains(&self, descriptor: *const AoutBuf) -> bool {
        self.buffers
            .iter()
            .any(|b| ptr::eq(b.descriptor, descriptor))
    }
    unsafe fn append(&mut self, b: *mut AoutBuf, frame_bytes: usize) -> bool {
        if b.is_null() || self.buffers.len() >= AIN_QMAX || self.contains(b) {
            return false;
        }
        unsafe {
            if (*b).ptr.is_null() || (*b).offset >= (*b).cap {
                return false;
            }
            let avail = (*b).cap - (*b).offset;
            let request = if (1..=avail).contains(&(*b).size) {
                (*b).size
            } else {
                avail
            };
            let target = request as usize / frame_bytes * frame_bytes;
            let data = aout_buf_data(b);
            if target == 0 || data.is_null() {
                return false;
            }
            self.buffers.push_back(CaptureBuffer {
                descriptor: b,
                data: data.wrapping_add((*b).offset as usize),
                target,
            });
        }
        true
    }
    fn release(&mut self) {
        let buffer = &self.buffers[self.released];
        // SAFETY: The guest lends a descriptor and its backing allocation
        // from successful append until Released or Close returns.
        unsafe { (*buffer.descriptor).size = self.filled as u64 };
        self.released += 1;
        self.filled = 0;
    }
    fn drain(&mut self, mic: &Microphone) {
        if !self.started {
            return;
        }
        let frame_bytes = mic.format.channels as usize * size_of::<i16>();
        let mut mono = [0i16; 512];
        while let Some(b) = self.buffers.get(self.released) {
            let available = unsafe { dm_audio_input_filled(mic.stream) };
            if available <= 0 {
                break;
            }
            let remaining = (b.target - self.filled) / frame_bytes;
            let want = remaining.min(available as usize).min(mono.len());
            let got =
                unsafe { dm_audio_input_read(mic.stream, mono.as_mut_ptr().cast(), want as i32) };
            if got <= 0 {
                break;
            }
            unsafe { write_capture(b.data.add(self.filled), &mono[..got as usize], mic.format) };
            self.filled += got as usize * frame_bytes;
            if self.filled == b.target {
                self.release();
            }
        }
    }
}

// InputStream can request normalized float samples. Stereo always duplicates
// the capture channel. Guest buffers may start at an odd data offset.
unsafe fn write_capture(dst: *mut u8, mono: &[i16], fmt: OsFormat) {
    unsafe {
        match (fmt.format, fmt.channels) {
            (OS_PCM16, 1) => {
                ptr::copy_nonoverlapping(mono.as_ptr().cast(), dst, mem::size_of_val(mono))
            }
            (OS_PCM16, _) => {
                for (i, &v) in mono.iter().enumerate() {
                    dst.cast::<[i16; 2]>().add(i).write_unaligned([v; 2]);
                }
            }
            (_, 1) => {
                for (i, &v) in mono.iter().enumerate() {
                    dst.cast::<f32>()
                        .add(i)
                        .write_unaligned(f32::from(v) / 32768.);
                }
            }
            _ => {
                for (i, &v) in mono.iter().enumerate() {
                    dst.cast::<[f32; 2]>()
                        .add(i)
                        .write_unaligned([f32::from(v) / 32768.; 2]);
                }
            }
        }
    }
}

enum InputMode {
    AudioIn {
        id: i32,
        queue: std::sync::Mutex<CaptureQueue>,
    },
    Stream {
        threshold: i32,
        name: std::sync::Mutex<[c_char; ISTREAM_NAME]>,
    },
}
struct Microphone {
    guest: Ptr,
    stream: Ptr,
    format: OsFormat,
    mode: InputMode,
    event: Ptr,
    sem: Ptr,
    run: AtomicBool,
    pending: AtomicBool,
}
// SAFETY: Guest keys are only compared, and the system event and capture
// service support concurrent calls. Only the locked queue may touch lent
// buffers. Close excludes guest calls and joins the worker before disposal.
unsafe impl Send for Microphone {}
unsafe impl Sync for Microphone {}

struct Ain {
    ready: bool,
    mic: std::sync::Arc<Microphone>,
    worker: Option<std::thread::JoinHandle<()>>,
}
// Exclude teardown from the entire backend open or close operation. A
// client being bound is owned by the registry, but unavailable to callers
// until the SDK has finished creating its event.
#[unsafe(link_section = "__DATA,__dm_keep")]
static INPUT_CLIENTS: std::sync::RwLock<Vec<Ain>> = std::sync::RwLock::new(Vec::new());

impl Microphone {
    // The HAL callback may not take locks, allocate, log or inspect the
    // capture queue. One pending bit covers exactly one semaphore credit.
    fn wake(&self) {
        if !self.pending.swap(true, AcqRel) {
            unsafe { dispatch_semaphore_signal(self.sem) };
        }
    }
    fn signal(&self, completed: bool) {
        if completed && !self.event.is_null() {
            unsafe { hle_signal_system_event(self.event) };
        }
    }
    fn worker(&self) {
        unsafe { dm_host_helper_qos(0x21) };
        loop {
            unsafe { dispatch_semaphore_wait(self.sem, u64::MAX) };
            self.pending.swap(false, AcqRel);
            if !self.run.load(Acquire) {
                return;
            }
            let ready = match &self.mode {
                InputMode::AudioIn { queue, .. } => {
                    let mut q = queue.lock().unwrap();
                    let n = q.released;
                    q.drain(self);
                    q.released != n
                }
                InputMode::Stream { threshold, .. } => unsafe {
                    dm_audio_input_filled(self.stream) >= *threshold
                },
            };
            self.signal(ready);
        }
    }
}

unsafe extern "C" fn input_on_data(ctx: Ptr) {
    // The registry owns this Arc until set_notify(None) drains callbacks.
    unsafe { (*ctx.cast::<Microphone>()).wake() };
}
type InputClients = std::sync::RwLockWriteGuard<'static, Vec<Ain>>;
fn reserve_input(g: Ptr) -> Option<InputClients> {
    let clients = INPUT_CLIENTS.write().unwrap();
    if AUDIO_STOPPING.load(Acquire) || !unsafe { objmap_get(g) }.is_null() {
        return None;
    }
    Some(clients)
}
impl Ain {
    unsafe fn install(
        mut clients: InputClients,
        g: Ptr,
        stream: Ptr,
        event: Ptr,
        format: OsFormat,
        mode: InputMode,
    ) -> bool {
        let legacy = matches!(mode, InputMode::AudioIn { .. });
        let needs_worker = !event.is_null() || legacy;
        let sem = if needs_worker {
            let sem = unsafe { dispatch_semaphore_create(0) };
            if sem.is_null() {
                unsafe { dm_audio_input_close(stream) };
                return false;
            }
            sem
        } else {
            null_mut()
        };
        let mic = std::sync::Arc::new(Microphone {
            guest: g,
            stream,
            format,
            mode,
            event,
            sem,
            run: AtomicBool::new(true),
            pending: AtomicBool::new(false),
        });
        let mut worker = None;
        if needs_worker {
            let client = mic.clone();
            let Ok(handle) = std::thread::Builder::new().spawn(move || client.worker()) else {
                unsafe {
                    dispatch_release(sem);
                    dm_audio_input_close(stream);
                }
                return false;
            };
            worker = Some(handle);
        }
        let context = std::sync::Arc::as_ptr(&mic).cast_mut().cast();
        if needs_worker {
            unsafe { dm_audio_input_set_notify(stream, Some(input_on_data), context) };
        }
        unsafe { objmap_put(g, context) };
        clients.push(Self {
            ready: event.is_null(),
            mic,
            worker,
        });
        if !event.is_null() {
            // Binding runs guest code and can park for teardown. Never keep
            // a registry guard or an untracked worker across that boundary.
            drop(clients);
            unsafe { hle_bind_system_event(event, 1) };
            clients = INPUT_CLIENTS.write().unwrap();
            let Some(a) = clients.iter_mut().find(|a| {
                a.mic.guest == g && ptr::eq(std::sync::Arc::as_ptr(&a.mic), context.cast())
            }) else {
                return false;
            };
            a.ready = true;
        }
        if legacy {
            unsafe { ain_info(g, format.channels, STATE_STOPPED) };
        }
        drop(clients);
        true
    }
    fn close(self) {
        let m = &self.mic;
        if let InputMode::AudioIn { queue, .. } = &m.mode {
            queue.lock().unwrap().started = false;
        }
        unsafe { dm_audio_input_stop(m.stream) };
        if let Some(worker) = self.worker {
            unsafe { dm_audio_input_set_notify(m.stream, None, null_mut()) };
            m.run.store(false, Release);
            m.wake();
            let _ = worker.join();
            unsafe { dispatch_release(m.sem) };
        }
        unsafe { dm_audio_input_close(m.stream) };
    }
}

fn close_input(g: Ptr, legacy: bool) {
    let mut clients = INPUT_CLIENTS.write().unwrap();
    let Some(i) = clients.iter().position(|a| {
        a.ready && a.mic.guest == g && matches!(a.mic.mode, InputMode::AudioIn { .. }) == legacy
    }) else {
        return;
    };
    unsafe { objmap_del(g) };
    let client = clients.swap_remove(i);
    let event = client.mic.event;
    let channels = client.mic.format.channels;
    client.close();
    if legacy {
        unsafe { ain_info(g, channels, STATE_STOPPED) };
    }
    drop(clients);
    // DestroySystemEvent executes SDK code. Teardown runs after parking
    // guest threads and discards their bindings separately.
    if !legacy && !event.is_null() {
        unsafe { hle_destroy_system_event(event) };
    }
}

unsafe fn detach_inputs() -> Vec<Ain> {
    let mut clients = INPUT_CLIENTS.write().unwrap();
    for a in clients.iter() {
        unsafe { objmap_del(a.mic.guest) };
    }
    mem::take(&mut *clients)
}
unsafe fn stop_inputs(inputs: Vec<Ain>) {
    for a in inputs {
        a.close();
    }
    unsafe { dm_audio_input_teardown() };
}

fn with_audio_in<T>(
    g: ConstPtr,
    default: T,
    f: impl FnOnce(&Microphone, i32, &std::sync::Mutex<CaptureQueue>) -> T,
) -> T {
    let clients = INPUT_CLIENTS.read().unwrap();
    if let Some(a) = clients.iter().find(|a| a.ready && ptr::eq(a.mic.guest, g))
        && let InputMode::AudioIn { id, queue } = &a.mic.mode
    {
        return f(&a.mic, *id, queue);
    }
    default
}
fn poll_audio_in<T>(g: ConstPtr, default: T, f: impl FnOnce(&mut CaptureQueue) -> T) -> T {
    with_audio_in(g, default, |m, _, queue| {
        let mut q = queue.lock().unwrap();
        let n = q.released;
        q.drain(m);
        let completed = n != q.released;
        let result = f(&mut q);
        drop(q);
        m.signal(completed);
        result
    })
}

unsafe fn input_name_matches(name: Text, expected: &CStr) -> bool {
    !name.is_null()
        && expected
            .to_bytes_with_nul()
            .iter()
            .enumerate()
            .all(|(i, &b)| unsafe { name.add(i).read() as u8 == b })
}

unsafe fn ain_info(g: Ptr, channels: i32, state: i32) {
    unsafe {
        g.cast::<[i32; 4]>()
            .write_unaligned([RATE, channels, FMT_PCM16, state])
    };
}
unsafe fn ai_open_at(g: Ptr, ev: Ptr, name: Text, param: *const u8, lr: Ptr) -> u32 {
    static NEXT_ID: AtomicI32 = AtomicI32::new(0);
    static UNAVAILABLE: AtomicBool = AtomicBool::new(false);
    unsafe {
        if g.is_null()
            || !objmap_get(g).is_null()
            || (!name.is_null() && *name != 0 && !input_name_matches(name, AIN_DEVICE))
        {
            return RES_FAIL;
        }
        let (rate, ch) = if param.is_null() {
            (0, 0)
        } else {
            (
                param.cast::<i32>().read_unaligned(),
                param.add(4).cast::<u16>().read_unaligned() as i32,
            )
        };
        let ch = if ch == 0 { 2 } else { ch };
        let mut buf = [0; 64];
        if rate != 0 && rate != RATE {
            log!(c"[RED] AudioIn sample rate %d: audin takes 48 kHz only, the open fails with 0x699 (call site %s)", rate, site(lr, &mut buf));
            return 0x699;
        }
        if ch > 2 {
            log!(
                c"[RED] AudioIn channels %d: audin takes 1 or 2, the open fails (call site %s)",
                ch,
                site(lr, &mut buf)
            );
            return RES_FAIL;
        }
        let Some(clients) = reserve_input(g) else {
            return RES_FAIL;
        };
        let stream = dm_audio_input_open(FMT_PCM16, 1, RATE, AIN_STREAM_FRAMES);
        let label = if name.is_null() {
            c"(default)".as_ptr()
        } else {
            name
        };
        if stream.is_null() {
            if !UNAVAILABLE.swap(true, Relaxed) {
                log!(c"audio input %s: unavailable (enable Microphone / DM_MIC=1), the open fails (call site %s)",label,site(lr,&mut buf));
            }
            return RES_FAIL;
        }
        let format = OsFormat {
            format: FMT_PCM16,
            channels: ch,
            rate: RATE,
        };
        let id = NEXT_ID.fetch_add(1, Relaxed);
        let mode = InputMode::AudioIn {
            id,
            queue: std::sync::Mutex::new(CaptureQueue {
                buffers: std::collections::VecDeque::with_capacity(AIN_QMAX),
                released: 0,
                filled: 0,
                started: false,
            }),
        };
        if !Ain::install(clients, g, stream, ev, format, mode) {
            return RES_FAIL;
        }
        let poll = if ev.is_null() {
            c", no release event (the game polls)"
        } else {
            c""
        };
        log!(
            c"audio in #%d OpenAudioIn %s channels %d 48000 Hz PCM16%s (call site %s)",
            id,
            label,
            ch,
            poll.as_ptr(),
            site(lr, &mut buf)
        );
        RES_OK
    }
}
unsafe extern "C" fn h_ai_InitParam(p: *mut u8) {
    unsafe { ptr::write_bytes(p, 0, 8) };
}
unsafe extern "C" fn h_ai_List(info: Ptr, n: i32) -> i32 {
    unsafe {
        if info.is_null() || n <= 0 || dm_audio_input_available() == 0 {
            return 0;
        }
        dm_audio_input_device_name(info.cast());
        log!(c"audio input: ListAudioIns returns 1 virtual device");
    }
    1
}
unsafe extern "C" fn h_ai_Open(g: Ptr, ev: Ptr, name: Text, param: *const u8, lr: Ptr) -> u32 {
    unsafe { ai_open_at(g, ev, name, param, dm_bigstack_caller(lr)) }
}
unsafe extern "C" fn h_ai_OpenNoEv(g: Ptr, name: Text, param: *const u8, lr: Ptr) -> u32 {
    unsafe { ai_open_at(g, null_mut(), name, param, dm_bigstack_caller(lr)) }
}
unsafe extern "C" fn h_ai_OpenDef(g: Ptr, ev: Ptr, param: *const u8, lr: Ptr) -> u32 {
    unsafe { ai_open_at(g, ev, null(), param, dm_bigstack_caller(lr)) }
}
unsafe extern "C" fn h_ai_OpenDefNoEv(g: Ptr, param: *const u8, lr: Ptr) -> u32 {
    unsafe { ai_open_at(g, null_mut(), null(), param, dm_bigstack_caller(lr)) }
}
unsafe extern "C" fn h_ai_Start(g: Ptr) -> u32 {
    with_audio_in(g, RES_FAIL, |m, id, queue| unsafe {
        let mut q = queue.lock().unwrap();
        if dm_audio_input_start(m.stream) != 0 {
            log!(c"audio in #%d StartAudioIn failed; capture unavailable", id);
            return RES_FAIL;
        }
        q.started = true;
        ain_info(g, m.format.channels, STATE_STARTED);
        drop(q);
        m.wake();
        log!(c"audio in #%d StartAudioIn started", id);
        RES_OK
    })
}
fn flush_audio_in(g: Ptr, stop: bool) -> bool {
    with_audio_in(g, false, |m, _, queue| {
        let mut q = queue.lock().unwrap();
        let pending = q.released < q.buffers.len();
        q.drain(m);
        if stop {
            q.started = false;
        }
        while q.released < q.buffers.len() {
            q.release();
        }
        if stop {
            unsafe {
                dm_audio_input_stop(m.stream);
                ain_info(g, m.format.channels, STATE_STOPPED);
            }
        }
        drop(q);
        m.signal(pending);
        pending
    })
}
unsafe extern "C" fn h_ai_Stop(g: Ptr) {
    flush_audio_in(g, true);
}
unsafe extern "C" fn h_ai_Flush(g: Ptr) -> bool {
    flush_audio_in(g, false)
}
unsafe extern "C" fn h_ai_Close(g: Ptr) {
    close_input(g, true);
}
unsafe extern "C" fn h_ai_Append(g: Ptr, b: *mut AoutBuf) -> u32 {
    with_audio_in(g, 0, |m, _, queue| {
        let mut q = queue.lock().unwrap();
        if !unsafe { q.append(b, m.format.channels as usize * size_of::<i16>()) } {
            return 0;
        }
        let started = q.started;
        drop(q);
        if started && unsafe { dm_audio_input_filled(m.stream) } > 0 {
            m.wake();
        }
        1
    })
}
unsafe extern "C" fn h_ai_Released(g: Ptr) -> *mut AoutBuf {
    poll_audio_in(g, null_mut(), |q| {
        if q.released == 0 {
            return null_mut();
        }
        q.released -= 1;
        q.buffers.pop_front().unwrap().descriptor
    })
}
unsafe extern "C" fn h_ai_Rate(_: ConstPtr) -> i32 {
    RATE
}
unsafe extern "C" fn h_ai_Ch(g: ConstPtr) -> i32 {
    with_audio_in(g, 2, |m, _, _| m.format.channels)
}
unsafe extern "C" fn h_ai_Fmt(_: ConstPtr) -> i32 {
    FMT_PCM16
}
unsafe extern "C" fn h_ai_State(g: ConstPtr) -> i32 {
    with_audio_in(g, STATE_STOPPED, |m, _, queue| {
        if queue.lock().unwrap().started && unsafe { dm_audio_input_state(m.stream) } == OS_STARTED
        {
            STATE_STARTED
        } else {
            STATE_STOPPED
        }
    })
}
unsafe extern "C" fn h_ai_Name(_: ConstPtr) -> Text {
    AIN_DEVICE.as_ptr()
}
unsafe extern "C" fn h_ai_BufCount(g: ConstPtr) -> u32 {
    poll_audio_in(g, 0, |q| (q.buffers.len() - q.released) as u32)
}
unsafe extern "C" fn h_ai_Contains(g: ConstPtr, b: *const AoutBuf) -> bool {
    !b.is_null() && poll_audio_in(g, false, |q| q.contains(b))
}

// InputStream has no implicit SDK object before Open. Queries on an unopened
// stream must report closed with neutral gain and empty statistics.
fn with_input_stream<T>(g: ConstPtr, default: T, f: impl FnOnce(&Microphone) -> T) -> T {
    let clients = INPUT_CLIENTS.read().unwrap();
    if let Some(a) = clients.iter().find(|a| a.ready && ptr::eq(a.mic.guest, g))
        && matches!(a.mic.mode, InputMode::Stream { .. })
    {
        return f(&a.mic);
    }
    default
}
fn input_format_ok(f: OsFormat) -> bool {
    matches!(f.format, OS_PCM16 | OS_FLOAT) && matches!(f.channels, 1 | 2) && f.rate == RATE
}
unsafe extern "C" fn h_is_DefaultDev(name: *mut c_char) {
    if !name.is_null() {
        unsafe {
            ptr::write_bytes(name, 0, VDEV_NAME);
            ptr::copy_nonoverlapping(VDEV_IN.as_ptr(), name, VDEV_IN.to_bytes().len());
        }
    }
}
unsafe extern "C" fn h_is_RawDevice(name: *mut c_char) {
    unsafe { h_is_DefaultDev(name) };
}
unsafe extern "C" fn h_is_List(names: Ptr, n: i32) -> i32 {
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if names.is_null() || n <= 0 {
        return 0;
    }
    unsafe {
        h_is_DefaultDev(names.cast());
        if !LOGGED.swap(true, Relaxed) {
            let muted = if dm_audio_input_available() == 0 {
                c", muted"
            } else {
                c""
            };
            log!(
                c"audio input: ListVirtualInputDevices returns 1 device (%s%s)",
                VDEV_IN.as_ptr(),
                muted.as_ptr()
            );
        }
    }
    1
}
unsafe extern "C" fn h_is_Props(p: *mut VdevProps, name: Text) -> u32 {
    if p.is_null() || !unsafe { input_name_matches(name, VDEV_IN) } {
        return RES_FAIL;
    }
    unsafe {
        p.cast::<u8>().write_bytes(0, size_of::<VdevProps>());
        ptr::copy_nonoverlapping(VDEV_IN.as_ptr(), p.cast(), VDEV_IN.to_bytes().len());
        (&raw mut (*p).min_ns).write_unaligned(OS_MIN_NS);
    }
    RES_OK
}
unsafe extern "C" fn h_is_FmtSupported(name: Text, fmt: ConstPtr) -> bool {
    !fmt.is_null()
        && unsafe {
            input_name_matches(name, VDEV_IN)
                && input_format_ok(fmt.cast::<OsFormat>().read_unaligned())
        }
}
unsafe fn is_open(g: Ptr, ev: Ptr, dev: Text, fmt: ConstPtr, frames: i32, threshold: i32) -> u32 {
    unsafe {
        if g.is_null()
            || fmt.is_null()
            || !objmap_get(g).is_null()
            || !input_name_matches(dev, VDEV_IN)
        {
            return RES_FAIL;
        }
        let format = fmt.cast::<OsFormat>().read_unaligned();
        let valid = input_format_ok(format) && frames > 0;
        let muted = valid && dm_audio_input_available() == 0;
        let Some(clients) = reserve_input(g) else {
            return RES_FAIL;
        };
        let stream = if !valid {
            null_mut()
        } else if muted {
            dm_audio_input_open_muted(OS_PCM16, 1, RATE, frames)
        } else {
            dm_audio_input_open(OS_PCM16, 1, RATE, frames)
        };
        if stream.is_null() {
            log!(
                c"audio input: OpenInputStream failed (format=%d channels=%d rate=%d capacity=%d)",
                format.format,
                format.channels,
                format.rate,
                frames
            );
            return RES_FAIL;
        }
        let mode = InputMode::Stream {
            threshold: threshold.max(1),
            name: std::sync::Mutex::new([0; ISTREAM_NAME]),
        };
        if !Ain::install(clients, g, stream, ev, format, mode) {
            return RES_FAIL;
        }
        let event = if ev.is_null() { c"" } else { c", event" };
        let silence = if muted { c", muted" } else { c"" };
        log!(c"audio input: OpenInputStream accepted (format=%d channels=%d rate=%d capacity=%d%s%s)", format.format,format.channels,format.rate,frames,event.as_ptr(),silence.as_ptr());
        RES_OK
    }
}
unsafe extern "C" fn h_is_Open(
    g: Ptr,
    _buf: Ptr,
    _size: usize,
    dev: Text,
    fmt: ConstPtr,
    frames: i32,
) -> u32 {
    unsafe { is_open(g, null_mut(), dev, fmt, frames, 0) }
}
unsafe extern "C" fn h_is_OpenEv(
    g: Ptr,
    ev: Ptr,
    _buf: Ptr,
    _size: usize,
    dev: Text,
    fmt: ConstPtr,
    frames: i32,
    threshold: i32,
) -> u32 {
    if ev.is_null() || !(0..=frames).contains(&threshold) {
        return RES_FAIL;
    }
    unsafe { is_open(g, ev, dev, fmt, frames, threshold) }
}
unsafe extern "C" fn h_is_Close(g: Ptr) {
    close_input(g, false);
}
unsafe extern "C" fn h_is_Start(g: Ptr) -> u32 {
    let result = with_input_stream(g, -1, |m| unsafe { dm_audio_input_start(m.stream) });
    let status = if result == 0 {
        c"started"
    } else {
        c"failed; capture unavailable"
    };
    unsafe { log!(c"audio input: StartInputStream %s", status.as_ptr()) };
    if result == 0 { RES_OK } else { RES_FAIL }
}
unsafe extern "C" fn h_is_Stop(g: Ptr) {
    with_input_stream(g, (), |m| unsafe { dm_audio_input_stop(m.stream) });
}
unsafe extern "C" fn h_is_Read(g: Ptr, buf: Ptr, frames: i32) -> i32 {
    if buf.is_null() || frames <= 0 {
        return 0;
    }
    with_input_stream(g, 0, |m| unsafe {
        let fmt = m.format;
        if fmt.format == OS_PCM16 && fmt.channels == 1 {
            return dm_audio_input_read(m.stream, buf, frames);
        }
        let n = frames.min(dm_audio_input_capacity(m.stream)) as usize;
        let frame_bytes = fmt.channels as usize
            * if fmt.format == OS_FLOAT {
                size_of::<f32>()
            } else {
                size_of::<i16>()
            };
        let dst = buf.cast::<u8>();
        ptr::write_bytes(dst, 0, n * frame_bytes);
        if dm_audio_input_state(m.stream) != OS_STARTED {
            return 0;
        }
        let mut mono = [0i16; 512];
        let mut total = 0;
        while total < n {
            let want = (n - total).min(mono.len()) as i32;
            let got = dm_audio_input_read(m.stream, mono.as_mut_ptr().cast(), want);
            if got <= 0 {
                break;
            }
            write_capture(dst.add(total * frame_bytes), &mono[..got as usize], fmt);
            total += got as usize;
            if got < want {
                break;
            }
        }
        total as i32
    })
}
unsafe extern "C" fn h_is_Filled(g: ConstPtr) -> i32 {
    with_input_stream(g, 0, |m| unsafe { dm_audio_input_filled(m.stream) })
}
unsafe extern "C" fn h_is_Format(g: ConstPtr) -> OsFormat {
    with_input_stream(
        g,
        OsFormat {
            format: OS_PCM16,
            channels: 1,
            rate: RATE,
        },
        |m| m.format,
    )
}
unsafe extern "C" fn h_is_State(g: ConstPtr) -> i32 {
    with_input_stream(g, OS_NONE, |m| unsafe { dm_audio_input_state(m.stream) })
}
unsafe extern "C" fn h_is_Purge(g: Ptr) {
    with_input_stream(g, (), |m| unsafe { dm_audio_input_purge(m.stream) });
}
unsafe extern "C" fn h_is_Stats(_g: Ptr, _reset: bool) -> OsStats {
    OsStats::default()
}
unsafe extern "C" fn h_is_Free(g: ConstPtr) -> i32 {
    with_input_stream(g, 0, |m| unsafe { dm_audio_input_free(m.stream) })
}
unsafe extern "C" fn h_is_Capacity(g: ConstPtr) -> i32 {
    with_input_stream(g, 0, |m| unsafe { dm_audio_input_capacity(m.stream) })
}
unsafe extern "C" fn h_is_GetGain(g: ConstPtr) -> f32 {
    with_input_stream(g, 1., |m| unsafe { dm_audio_input_gain(m.stream) })
}
unsafe extern "C" fn h_is_SetGain(g: Ptr, gain: f32, _ramp_ns: i64) {
    with_input_stream(g, (), |m| unsafe {
        dm_audio_input_set_gain(m.stream, gain)
    });
}
unsafe extern "C" fn h_is_SetName(g: Ptr, name: Text) {
    if name.is_null() {
        return;
    }
    with_input_stream(g, (), |m| {
        if let InputMode::Stream { name: slot, .. } = &m.mode {
            let mut stored = slot.lock().unwrap();
            for i in 0..ISTREAM_NAME - 1 {
                stored[i] = unsafe { name.add(i).read() };
                if stored[i] == 0 {
                    return;
                }
            }
            stored[ISTREAM_NAME - 1] = 0;
        }
    });
}
unsafe extern "C" fn h_is_GetName(out: *mut c_char, g: ConstPtr) {
    if out.is_null() {
        return;
    }
    unsafe { out.write(0) };
    with_input_stream(g, (), |m| {
        if let InputMode::Stream { name, .. } = &m.mode {
            let stored = name.lock().unwrap();
            unsafe { ptr::copy_nonoverlapping(stored.as_ptr(), out, ISTREAM_NAME) };
        }
    });
}
