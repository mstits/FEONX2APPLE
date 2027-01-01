//! Deterministic mono capture. The guest and event thread may inspect the
//! frame count concurrently. The host serializes actual reads.
use super::*;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32};

const DEVICE: &CStr = c"AudioVirtualInput";
const STOPPED: i32 = 1;
const STARTED: i32 = 2;
type Notify = unsafe extern "C" fn(Ptr);

struct Mic {
    capacity: i32,
    muted: bool,
    pos: AtomicI32,
    state: AtomicI32,
    available: AtomicI32,
    gain: AtomicU32,
    notify: Mutex<Option<(Notify, usize)>>,
}

static MIC: AtomicPtr<Mic> = AtomicPtr::new(null_mut());
static GRANTED: AtomicBool = AtomicBool::new(false);
static FAIL_START: AtomicBool = AtomicBool::new(false);

#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_available() -> i32 {
    i32::from(GRANTED.load(SeqCst))
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_audio_input_device_name(name: *mut c_char) {
    unsafe {
        name.write_bytes(0, 256);
        ptr::copy_nonoverlapping(DEVICE.as_ptr(), name, DEVICE.to_bytes_with_nul().len());
    }
}
fn open(format: i32, ch: i32, rate: i32, cap: i32, muted: bool) -> *mut Mic {
    assert!(MIC.load(SeqCst).is_null());
    assert_eq!((format, ch, rate), (2, 1, 48000));
    assert!(cap > 0);
    let granted = GRANTED.load(SeqCst);
    if !granted && !muted {
        return null_mut();
    }
    assert!(!muted || !granted);
    let mic = Box::into_raw(Box::new(Mic {
        capacity: cap,
        muted,
        pos: AtomicI32::new(0),
        state: AtomicI32::new(STOPPED),
        available: AtomicI32::new(0),
        gain: AtomicU32::new(1f32.to_bits()),
        notify: Mutex::new(None),
    }));
    MIC.store(mic, SeqCst);
    mic
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_open(format: i32, ch: i32, rate: i32, cap: i32) -> *mut Mic {
    open(format, ch, rate, cap, false)
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_open_muted(format: i32, ch: i32, rate: i32, cap: i32) -> *mut Mic {
    open(format, ch, rate, cap, true)
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_set_notify(s: &Mic, notify: Option<Notify>, ctx: Ptr) {
    assert!(ptr::eq(s, MIC.load(SeqCst)));
    *s.notify.lock().unwrap() = notify.map(|f| (f, ctx.expose_provenance()));
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_start(s: &Mic) -> i32 {
    if FAIL_START.load(SeqCst) {
        return -1;
    }
    s.state.store(STARTED, SeqCst);
    0
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_stop(s: &Mic) {
    s.state.store(STOPPED, SeqCst);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_audio_input_close(s: *mut Mic) {
    assert!(!s.is_null());
    assert_eq!(s, MIC.swap(null_mut(), SeqCst));
    // SAFETY: The host has detached its callback and joined its worker.
    let mic = unsafe { Box::from_raw(s) };
    assert!(mic.notify.lock().unwrap().is_none());
    assert_eq!(mic.state.load(SeqCst), STOPPED);
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_purge(s: &Mic) {
    s.available.store(0, SeqCst);
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_state(s: &Mic) -> i32 {
    s.state.load(SeqCst)
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_capacity(s: &Mic) -> i32 {
    s.capacity
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_filled(s: &Mic) -> i32 {
    s.available.load(SeqCst)
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_free(s: &Mic) -> i32 {
    s.capacity - dm_audio_input_filled(s)
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_gain(s: &Mic) -> f32 {
    f32::from_bits(s.gain.load(SeqCst))
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_set_gain(s: &Mic, v: f32) {
    s.gain.store(v.to_bits(), SeqCst);
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_teardown() {
    assert!(MIC.load(SeqCst).is_null());
    TEARDOWNS.fetch_add(1, SeqCst);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_audio_input_read(s: &Mic, dst: Ptr, n: i32) -> i32 {
    assert!(n > 0);
    let n = n.min(s.capacity);
    let samples = dst.cast::<i16>();
    unsafe {
        samples.write_bytes(0, n as usize);
    }
    if dm_audio_input_state(s) != STARTED {
        return 0;
    }
    let n = n.min(dm_audio_input_filled(s));
    if !s.muted {
        let start = s.pos.fetch_add(n, SeqCst);
        for i in 0..n {
            unsafe {
                samples
                    .add(i as usize)
                    .write(((start + i) * 377 + 123) as i16);
            }
        }
    }
    s.available.fetch_sub(n, SeqCst);
    n
}

fn feed(n: i32) {
    // SAFETY: Only the guest test thread feeds or closes this stream.
    let mic = unsafe { MIC.load(SeqCst).as_ref().unwrap() };
    assert!(n <= dm_audio_input_free(mic));
    mic.available.fetch_add(n, SeqCst);
    let notify = *mic.notify.lock().unwrap();
    if let Some((callback, ctx)) = notify {
        unsafe {
            callback(ptr::with_exposed_provenance_mut(ctx));
        }
    }
}

pub(super) fn input_buffers(api: &Audio, i: i32) {
    let mut guest = [0u32; 16];
    let g = guest.as_mut_ptr().cast();
    let mut param = [1u32, 1, 77];
    let p = param.as_mut_ptr().cast();
    let mut name = [0; 256];
    GRANTED.store(false, SeqCst);
    // SAFETY: The guest header, event, descriptors and aligned slots all
    // outlive the queue. Inspect descriptor fields only after release.
    unsafe {
        api.h_ai_InitParam(p);
        assert_eq!(param, [0, 0, 77]);
        assert_eq!(api.h_ai_List(name.as_mut_ptr().cast(), 1), 0);
        assert_eq!(api.h_ai_OpenDefNoEv(g, p), FAIL);
        assert_eq!(guest[0], 0);
        GRANTED.store(true, SeqCst);
        assert_eq!(api.h_ai_List(name.as_mut_ptr().cast(), 1), 1);
        assert_eq!(CStr::from_ptr(name.as_ptr()), DEVICE);
        assert_eq!(api.h_ai_OpenNoEv(g, c"missing".as_ptr(), p), FAIL);
        param[0] = 44100;
        assert_eq!(api.h_ai_OpenDefNoEv(g, p), 0x699);
        param[0] = if i % 2 == 1 { 0 } else { 48000 };
        param[1] = 3;
        assert_eq!(api.h_ai_OpenDefNoEv(g, p), FAIL);
        param[1] = (i % 3) as u32;
        let channels = if param[1] == 0 { 2 } else { param[1] as i32 };
        let opened = match i % 4 {
            0 => api.h_ai_Open(g, event(), name.as_ptr(), p),
            1 => api.h_ai_OpenNoEv(g, name.as_ptr(), p),
            2 => api.h_ai_OpenDef(g, event(), p),
            _ => api.h_ai_OpenDefNoEv(g, p),
        };
        assert_eq!(opened, 0);
        assert_eq!(api.h_ai_OpenDefNoEv(g, p), FAIL);
        assert_eq!(
            (api.h_ai_Rate(g), api.h_ai_Ch(g), api.h_ai_Fmt(g)),
            (48000, channels, 2)
        );
        assert_eq!(CStr::from_ptr(api.h_ai_Name(g)), DEVICE);
        assert_eq!(api.h_ai_State(g), 1);
        let mut buffers = [Buffer::default(); 33];
        let b = buffers.as_mut_ptr();
        g_guest32_base.write_bytes(0xa5, WINDOW);
        g_is_arm32 = i32::from(i % 5 == 0);
        let mut bad = Buffer {
            data: g_guest32_base.add(SLOT).cast(),
            cap: 4,
            offset: 4,
            ..Buffer::default()
        };
        assert_eq!(api.h_ai_Append(g, &mut bad), 0);
        assert_eq!(api.h_ai_Append(g, null_mut()), 0);
        for j in 0..33 {
            let cap = 50 + (i as u64 * 67 + 43 * j as u64) % 2100;
            let size = if j % 3 == 0 {
                0
            } else if j % 2 == 1 {
                cap + 10
            } else {
                cap / 2
            };
            let item = b.add(j);
            item.write(Buffer {
                data: descriptor((j + 1) * SLOT),
                cap,
                size,
                offset: (j % 5 * 2) as u64,
                ..Buffer::default()
            });
            assert_eq!(api.h_ai_Append(g, item), u32::from(j < 32));
            assert_eq!(api.h_ai_Append(g, item), 0);
        }
        assert_eq!(api.h_ai_BufCount(g), 32);
        FAIL_START.store(true, SeqCst);
        assert_eq!(api.h_ai_Start(g), FAIL);
        FAIL_START.store(false, SeqCst);
        assert_eq!(api.h_ai_Start(g), 0);
        assert_eq!(api.h_ai_State(g), 0);
        let sent = 512 + i * 79 % 3900;
        feed(sent);
        let left = api.h_ai_BufCount(g);
        assert!(api.h_ai_Contains(g, b));
        if i % 2 == 1 {
            assert_eq!(api.h_ai_Flush(g), left != 0);
        }
        api.h_ai_Stop(g);
        assert!(!api.h_ai_Flush(g));
        assert_eq!(api.h_ai_BufCount(g), 0);
        let mut total = 0;
        for j in 0..32 {
            let item = b.add(j);
            assert_eq!(api.h_ai_Released(g), item);
            assert!(!api.h_ai_Contains(g, item));
            assert!((*item).size.is_multiple_of((channels * 2) as u64));
            assert!((*item).size + (*item).offset <= (*item).cap);
            total += (*item).size;
        }
        assert!(api.h_ai_Released(g).is_null());
        assert_eq!(total, (sent * channels * 2) as u64);
        api.h_ai_Close(g);
        assert!(MIC.load(SeqCst).is_null() && objmap_get(g).is_null());
        assert_eq!(api.h_ai_State(g), 1);
        assert_eq!(api.h_ai_Start(g), FAIL);
        let window = std::slice::from_raw_parts(g_guest32_base, WINDOW);
        println!(
            "input {i} {left} {total} {:x} {:x}",
            digest(&guest),
            checksum(window)
        );
        g_is_arm32 = 0;
    }
}

pub(super) fn input_stream(api: &Audio, i: i32) {
    let mut guest = [0u32; 16];
    let g = guest.as_mut_ptr().cast();
    let mut name = [0; 256];
    let mut raw = [0; 256];
    let mut props = Props::new();
    GRANTED.store(i % 5 != 0, SeqCst);
    // SAFETY: Fixed-size device fields and aligned capture storage fit all
    // formats. The event callback is detached before these locals expire.
    unsafe {
        api.h_is_DefaultDev(name.as_mut_ptr());
        api.h_is_RawDevice(raw.as_mut_ptr());
        assert_eq!(name, raw);
        let dev = name.as_ptr();
        assert_eq!(CStr::from_ptr(dev), c"RawAudioIn");
        assert_eq!(api.h_is_List(raw.as_mut_ptr().cast(), 3), 1);
        assert_eq!(api.h_is_List(null_mut(), 1), 0);
        assert_eq!(api.h_is_Props(&mut props, c"missing".as_ptr()), FAIL);
        assert_eq!(api.h_is_Props(&mut props, dev), 0);
        let n = 5 + i * 41 % 1700;
        let threshold = if i % 9 != 0 { n / 2 } else { 0 };
        let mut fmt = Format {
            format: if i % 2 != 0 { 2 } else { 5 },
            channels: 1 + (i / 2) % 2,
            rate: 44100,
        };
        let f = ptr::from_mut(&mut fmt).cast_const().cast();
        assert!(!api.h_is_FmtSupported(dev, f));
        assert_eq!(api.h_is_Open(g, null_mut(), 0, dev, f, n), FAIL);
        fmt.rate = 48000;
        assert!(api.h_is_FmtSupported(dev, f));
        assert_eq!(
            api.h_is_OpenEv(g, event(), null_mut(), 0, dev, f, n, n + 1),
            FAIL
        );
        assert_eq!(
            api.h_is_OpenEv(g, null_mut(), null_mut(), 0, dev, f, n, 0),
            FAIL
        );
        let ev = (i / 4) % 2 != 0;
        let opened = if ev {
            api.h_is_OpenEv(g, event(), null_mut(), 0, dev, f, n, threshold)
        } else {
            api.h_is_Open(g, null_mut(), 0, dev, f, n)
        };
        assert_eq!(opened, 0);
        assert_eq!(api.h_is_Open(g, null_mut(), 0, dev, f, n), FAIL);
        assert_eq!(api.h_is_Format(g), fmt);
        assert_eq!(api.h_is_State(g), 1);
        let mut debug = [(65 + i % 26) as c_char; 80];
        debug[i as usize % 80] = 0;
        let mut dest = [0x7b; 66];
        api.h_is_SetName(g, debug.as_ptr());
        api.h_is_GetName(dest.as_mut_ptr(), g);
        let len = (i as usize % 80).min(63);
        assert_eq!(&dest[..len], &debug[..len]);
        assert_eq!(dest[len], 0);
        assert_eq!((dest[63], dest[64]), (0, 0x7b));
        api.h_is_SetName(g, c"xy".as_ptr());
        api.h_is_GetName(dest.as_mut_ptr(), g);
        let gain = (i - 13) as f32 / 64.;
        api.h_is_SetGain(g, gain, 1i64 << 35);
        assert_eq!(api.h_is_GetGain(g), gain);
        assert_eq!(api.h_is_Capacity(g), n);
        assert_eq!(api.h_is_Stats(g, i & 1 != 0), Stats::default());
        let mut samples = Aligned([0x5e; 1800 * 8]);
        let data = samples.0.as_mut_ptr().cast();
        assert_eq!(api.h_is_Read(g, data, 3), 0);
        assert_eq!(api.h_is_Start(g), 0);
        assert_eq!(api.h_is_State(g), 2);
        let before = SIGNALS.load(SeqCst);
        let count = n - i % (n / 2);
        feed(count);
        if ev {
            wait_until(|| SIGNALS.load(SeqCst) > before);
        }
        assert_eq!(api.h_is_Free(g), n - count);
        assert_eq!(api.h_is_Filled(g), count);
        let want = if i % 3 != 0 { n + 15 } else { n / 3 };
        let read = api.h_is_Read(g, data, want);
        assert_eq!(read, want.min(count));
        println!(
            "capture {i} {read} {:x} {:x} {:x}",
            checksum(&samples.0),
            digest(&dest),
            digest(&props)
        );
        api.h_is_Purge(g);
        assert_eq!(api.h_is_Filled(g), 0);
        api.h_is_Stop(g);
        api.h_is_Close(g);
        api.h_is_Purge(g);
        assert_eq!(api.h_is_Stats(g, false), Stats::default());
        assert!(MIC.load(SeqCst).is_null());
        assert_eq!(
            (api.h_is_State(g), api.h_is_Free(g), api.h_is_Capacity(g)),
            (0, 0, 0)
        );
        assert_eq!(api.h_is_GetGain(g), 1.);
        assert_eq!(
            api.h_is_Format(g),
            Format {
                format: 2,
                channels: 1,
                rate: 48000
            }
        );
    }
}
