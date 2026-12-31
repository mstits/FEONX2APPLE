// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// SDK OutputStream. Each write queues one interleaved PCM16 block on a
// private AudioOut. The guest's capacity is in frames across all channels.

const VDEV_NAME: usize = 0x100;
const VDEV_OUT: &CStr = c"AudioVirtualOutput";
const OS_MIN_NS: i64 = 10_000_000;

#[repr(C)]
struct VdevProps {
    name: [c_char; VDEV_NAME],
    min_ns: i64,
    word_108: u32,
    pad: u32,
}

// Returned indirectly through x8. Some callers reserve exactly 24 bytes.
#[derive(Default)]
#[repr(C)]
struct OsStats {
    a: i64,
    b: i64,
    c: i64,
}

const _: () = {
    assert!(size_of::<OsStats>() == 24);
    assert!(size_of::<VdevProps>() == 0x110);
    assert!(mem::offset_of!(VdevProps, min_ns) == 0x100);
    assert!(mem::offset_of!(VdevProps, word_108) == 0x108);
    assert!(size_of::<OsFormat>() == 12);
};

unsafe extern "C" fn h_os_DefaultDev(name: *mut c_char) {
    if !name.is_null() {
        unsafe {
            name.write_bytes(0, VDEV_NAME);
            ptr::copy_nonoverlapping(VDEV_OUT.as_ptr(), name, VDEV_OUT.to_bytes().len());
        }
    }
}

unsafe extern "C" fn h_os_List(names: *mut c_char, n: i32) -> i32 {
    if names.is_null() || n <= 0 {
        return 0;
    }
    unsafe {
        h_os_DefaultDev(names);
        for i in 1..n.min(8) as usize {
            names.add(i * VDEV_NAME).write(0);
        }
    }
    1
}

unsafe fn os_device_matches(name: Text) -> bool {
    !name.is_null()
        && VDEV_OUT
            .to_bytes_with_nul()
            .iter()
            .enumerate()
            .all(|(i, &byte)| unsafe { name.cast::<u8>().add(i).read() == byte })
}

unsafe extern "C" fn h_os_FmtSupported(name: Text, fmt: *const i32) -> u32 {
    if fmt.is_null() || !unsafe { os_device_matches(name) } {
        return RES_FAIL;
    }
    let f = unsafe { fmt.cast::<OsFormat>().read_unaligned() };
    if matches!(f.format, OS_FLOAT | OS_PCM16)
        && matches!(f.channels, 1 | 2 | 6)
        && os_rate_ok(f.rate)
    {
        RES_OK
    } else {
        RES_FAIL
    }
}

unsafe extern "C" fn h_os_Props(p: *mut VdevProps, name: Text) -> u32 {
    if p.is_null() || name.is_null() {
        return RES_FAIL;
    }
    unsafe {
        if !os_device_matches(name) {
            log!(
                c"[RED] virtual output device %.64s: the host has only %s, no properties",
                name,
                VDEV_OUT.as_ptr()
            );
            return RES_FAIL;
        }
        // The SDK copies the full fixed-size name, including bytes after NUL.
        p.cast::<u8>().write_bytes(0, size_of::<VdevProps>());
        ptr::copy_nonoverlapping(name, p.cast::<c_char>(), VDEV_NAME);
        (&raw mut (*p).min_ns).write_unaligned(OS_MIN_NS);
    }
    RES_OK
}

struct OutputQueue {
    queued: i32,
    blocks: usize,
}

struct OutputStream {
    // au_info writes the first four words. Never borrow them as ordinary
    // Rust data while AudioOut has the key.
    key: std::cell::UnsafeCell<[u32; 16]>,
    guest: usize,
    fmt: OsFormat,
    capacity: i32,
    state: AtomicI32,
    queue: std::sync::Mutex<OutputQueue>,
}

// SAFETY: Only AudioOut accesses key storage. Its initialization precedes
// publication and it writes the final state after detaching the output.
// Mutable stream properties are atomic or protected by the queue mutex.
unsafe impl Sync for OutputStream {}

type StreamRef = std::sync::Arc<OutputStream>;

struct OutputStreams {
    active: [Option<StreamRef>; AOMAX],
    recent: [usize; 64],
    next: usize,
}

#[unsafe(link_section = "__DATA,__dm_keep")]
static mut OS_LOCK: RawMutex = RawMutex::new();
static mut OUTPUT_STREAMS: OutputStreams = OutputStreams {
    active: [const { None }; AOMAX],
    recent: [0; 64],
    next: 0,
};

fn os_registry<T>(op: impl FnOnce(&mut OutputStreams) -> T) -> T {
    // SAFETY: All accesses to the registry hold OS_LOCK. Publish a strong
    // reference before unlocking so Close can race in-flight guest calls.
    unsafe {
        let _guard = lock(&raw mut OS_LOCK);
        let registry = &raw mut OUTPUT_STREAMS;
        op(&mut *registry)
    }
}

impl OutputStreams {
    fn index(&self, guest: ConstPtr) -> Option<usize> {
        let object = unsafe { objmap_get(guest) };
        if object.is_null() {
            return None;
        }
        self.active.iter().position(|slot| {
            slot.as_ref().is_some_and(|s| {
                s.guest == guest.addr() && ptr::eq(StreamRef::as_ptr(s).cast(), object)
            })
        })
    }

    fn remove(&mut self, index: usize) -> Option<StreamRef> {
        let stream = self.active[index].take()?;
        if stream.guest != 0 {
            unsafe { objmap_del(stream.guest as ConstPtr) };
        }
        Some(stream)
    }
}

fn ostream_acquire(guest: ConstPtr) -> Option<StreamRef> {
    os_registry(|streams| {
        if let Some(i) = streams.index(guest) {
            return streams.active[i].clone();
        }
        if guest.is_null() || !streams.recent.contains(&guest.addr()) {
            unsafe { die!(c"OutputStream %p was not opened by the host", guest) }
        }
        None
    })
}

// AudioOut teardown already owns any unreturned PCM blocks. Release the
// registry's references outside the lock, preserving outstanding callers.
fn stop_ostreams() {
    let stopped: [Option<StreamRef>; AOMAX] =
        os_registry(|streams| std::array::from_fn(|i| streams.remove(i)));
    drop(stopped);
}

#[repr(C)]
struct OutputBlock {
    buf: AoutBuf,
    frames: i32,
    pcm: [i16; 0],
}

impl OutputStream {
    fn key(&self) -> Ptr {
        self.key.get().cast()
    }

    fn with_output<T>(&self, op: impl FnOnce(*mut Aout) -> T) -> Option<T> {
        unsafe {
            let _guard = lock(&raw mut AOS_LOCK);
            let a = ao_find_locked(self.key());
            (!a.is_null()).then(|| op(a))
        }
    }

    fn available(&self, q: &OutputQueue) -> i32 {
        if q.blocks >= QMAX - 1 {
            0
        } else {
            (self.capacity - q.queued).max(0)
        }
    }

    fn reclaim(&self) -> std::sync::MutexGuard<'_, OutputQueue> {
        let mut q = self.queue.lock().unwrap();
        loop {
            let Some(buf) = self.with_output(|a| unsafe { au_pop_released(a, null_mut()) }) else {
                q.blocks = 0;
                q.queued = 0;
                break;
            };
            if buf.is_null() {
                break;
            }
            // SAFETY: This output only receives malloc-backed OutputBlocks.
            // The descriptor is the first field, and popping transfers sole
            // ownership back from the consumer.
            unsafe {
                q.queued -= (*buf.cast::<OutputBlock>()).frames;
                q.blocks -= 1;
                free(buf.cast());
            }
        }
        q
    }
}

unsafe fn os_open(g: Ptr, ev: Ptr, fmt: *const i32, frames: i32, lr: Ptr) -> u32 {
    if fmt.is_null() {
        return RES_FAIL;
    }
    let mut f = unsafe { fmt.cast::<OsFormat>().read_unaligned() };
    if f.rate == 0 {
        f.rate = RATE;
    }
    unsafe {
        if !matches!(f.format, OS_FLOAT | OS_PCM16) {
            log!(
                c"[RED] OutputStream sample format %d: not supported, the open fails",
                f.format
            );
            return RES_FAIL;
        }
        if !os_rate_ok(f.rate) {
            log!(
                c"[RED] OutputStream sample rate %d: not supported, the open fails",
                f.rate
            );
            return RES_FAIL;
        }
    }
    if f.channels <= 0 || frames <= 0 {
        return RES_FAIL;
    }
    let stream = StreamRef::new(OutputStream {
        key: std::cell::UnsafeCell::new([0; 16]),
        guest: g.addr(),
        fmt: f,
        capacity: frames,
        state: AtomicI32::new(OS_STOPPED),
        queue: std::sync::Mutex::new(OutputQueue {
            queued: 0,
            blocks: 0,
        }),
    });
    let param = [f.rate as u32, f.channels as u16 as u32];
    let result = unsafe {
        au_open_impl(
            stream.key(),
            ev,
            c"OutputStream".as_ptr(),
            param.as_ptr().cast(),
            lr,
            AU_OUTPUT_STREAM,
            false,
            true,
        )
    };
    if result != RES_OK {
        return result;
    }
    os_registry(|streams| {
        // One AudioOut slot is required per stream and has already been reserved.
        let slot = streams.active.iter_mut().find(|s| s.is_none()).unwrap();
        streams.recent[streams.next] = g.addr();
        streams.next = (streams.next + 1) % streams.recent.len();
        unsafe { objmap_put(g, StreamRef::as_ptr(&stream).cast_mut().cast()) };
        *slot = Some(stream);
    });
    RES_OK
}

unsafe extern "C" fn h_os_Format(g: ConstPtr) -> *const OsFormat {
    static FALLBACK: OsFormat = OsFormat {
        format: OS_PCM16,
        channels: 2,
        rate: RATE,
    };
    // The SDK returns a borrowed format valid for the open stream's lifetime.
    match ostream_acquire(g) {
        Some(stream) => &raw const stream.fmt,
        None => &FALLBACK,
    }
}

unsafe extern "C" fn h_os_Open(
    g: Ptr,
    ev: Ptr,
    lr: Ptr,
    _size: usize,
    _dev: Text,
    fmt: *const i32,
    frames: i32,
    _threshold: i32,
    _flags: u32,
) -> u32 {
    unsafe { os_open(g, ev, fmt, frames, dm_bigstack_caller(lr)) }
}

unsafe extern "C" fn h_os_OpenNoFlags(
    g: Ptr,
    ev: Ptr,
    lr: Ptr,
    _size: usize,
    _dev: Text,
    fmt: *const i32,
    frames: i32,
    _threshold: i32,
) -> u32 {
    unsafe { os_open(g, ev, fmt, frames, dm_bigstack_caller(lr)) }
}

unsafe extern "C" fn h_os_OpenNoEv(
    g: Ptr,
    lr: Ptr,
    _size: usize,
    _dev: Text,
    fmt: *const i32,
    frames: i32,
    _flags: u32,
) -> u32 {
    unsafe { os_open(g, null_mut(), fmt, frames, dm_bigstack_caller(lr)) }
}

unsafe extern "C" fn h_os_OpenPoll(
    g: Ptr,
    lr: Ptr,
    _size: usize,
    _dev: Text,
    fmt: *const i32,
    frames: i32,
) -> u32 {
    unsafe { os_open(g, null_mut(), fmt, frames, dm_bigstack_caller(lr)) }
}

unsafe fn os_start_one(g: Ptr, lr: Ptr) -> u32 {
    let Some(stream) = ostream_acquire(g) else {
        return RES_OK;
    };
    let was = stream.state.swap(OS_STARTED, AcqRel);
    let result = unsafe { au_start_at(stream.key(), lr) };
    // An empty stream may be waiting for the event before its first write.
    if result == RES_OK
        && was != OS_STARTED
        && let Some(ev) = stream.with_output(|a| unsafe { (*a).event })
        && !ev.is_null()
        && stream.available(&stream.reclaim()) > 0
    {
        unsafe { hle_signal_bound_system_event(ev) };
    }
    result
}

unsafe extern "C" fn h_os_Start(g: Ptr, lr: Ptr) -> u32 {
    unsafe { os_start_one(g, dm_bigstack_caller(lr)) }
}

unsafe extern "C" fn h_os_StartN(gs: *const Ptr, n: i32, lr: Ptr) -> u32 {
    let lr = unsafe { dm_bigstack_caller(lr) };
    for i in 0..n {
        let result = unsafe { os_start_one(gs.add(i as usize).read_unaligned(), lr) };
        if result != RES_OK {
            return result;
        }
    }
    RES_OK
}

unsafe extern "C" fn h_os_Stop(g: Ptr, lr: Ptr) {
    if let Some(stream) = ostream_acquire(g) {
        unsafe { au_stop_at(stream.key(), dm_bigstack_caller(lr)) };
        stream.state.store(OS_STOPPED, Release);
    }
}

unsafe extern "C" fn h_os_Purge(g: Ptr) {
    if let Some(stream) = ostream_acquire(g) {
        // Make room for the pending descriptors on the release queue first.
        drop(stream.reclaim());
        stream.with_output(|a| unsafe { au_flush_locked(a) });
        drop(stream.reclaim());
    }
}

unsafe extern "C" fn h_os_Close(g: Ptr, lr: Ptr) {
    let lr = unsafe { dm_bigstack_caller(lr) };
    let stream = os_registry(|streams| streams.remove(streams.index(g)?));
    if let Some(stream) = stream {
        unsafe { au_stop_at(stream.key(), null_mut()) };
        drop(stream.reclaim());
        unsafe { au_close(stream.key(), lr) };
    }
}

unsafe extern "C" fn h_os_State(g: ConstPtr) -> i32 {
    os_registry(|streams| {
        streams
            .index(g)
            .and_then(|i| streams.active[i].as_ref())
            .map_or(OS_NONE, |s| s.state.load(Acquire))
    })
}

unsafe extern "C" fn h_os_Free(g: ConstPtr) -> i32 {
    let Some(stream) = ostream_acquire(g) else {
        return 0;
    };
    stream.available(&stream.reclaim())
}

unsafe extern "C" fn h_os_Write(g: Ptr, data: ConstPtr, frames: i32) -> i32 {
    let Some(stream) = ostream_acquire(g) else {
        return 0;
    };
    if frames <= 0 || data.is_null() {
        return 0;
    }
    let mut queue = stream.reclaim();
    if frames > stream.available(&queue) {
        return 0;
    }
    // Both factors are positive i32, so even the PCM16 byte count fits
    // isize on arm64. Reserve the header and interleaved samples together
    // so AudioOut can free any blocks left in its queues during teardown.
    let samples = frames as usize * stream.fmt.channels as usize;
    let bytes = samples * size_of::<i16>();
    unsafe {
        let block = malloc(size_of::<OutputBlock>() + bytes).cast::<OutputBlock>();
        if block.is_null() {
            die!(c"OutputStream block malloc");
        }
        let pcm = (&raw mut (*block).pcm).cast::<i16>();
        if stream.fmt.format == OS_FLOAT {
            feo_audio_pcm(data.cast(), pcm, samples);
        } else {
            ptr::copy_nonoverlapping(data.cast::<u8>(), pcm.cast(), bytes);
        }
        (*block).frames = frames;
        (*block).buf = AoutBuf {
            next: null_mut(),
            ptr: pcm.cast(),
            cap: bytes as u64,
            size: bytes as u64,
            offset: 0,
        };
        if !stream
            .with_output(|a| au_append(a, block.cast()) != 0)
            .unwrap_or(false)
        {
            free(block.cast());
            return 0;
        }
    }
    queue.queued += frames;
    queue.blocks += 1;
    frames
}

unsafe extern "C" fn h_os_Gain(g: Ptr, gain: f32, _fade: i64) {
    if let Some(stream) = ostream_acquire(g) {
        unsafe { h_au_SetVol(stream.key(), gain) };
    }
}

unsafe extern "C" fn h_os_Filled(g: ConstPtr) -> i32 {
    let Some(stream) = ostream_acquire(g) else {
        return 0;
    };
    stream.reclaim().queued
}

unsafe extern "C" fn h_os_Stats(_g: Ptr, _reset: bool) -> OsStats {
    OsStats::default()
}
