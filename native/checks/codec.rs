//! Exercise all registered Opus calls using synthetic packets and events.
//! Compare the exact PCM, result codes, side effects and diagnostic output.
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    ffi::{CStr, c_char, c_void},
    io::Write,
    ptr::{null, null_mut},
};

type P = *mut c_void;
type Input = *const u8;
type Text = *const c_char;
type Table = BTreeMap<&'static str, P>;
type Decode = unsafe extern "C" fn(P, *mut usize, *mut i32, *mut i16, usize, Input, usize) -> i32;
type Planar =
    unsafe extern "C" fn(P, *mut usize, *mut i32, *mut *mut i16, i32, usize, Input, usize) -> i32;
const BUSY: i32 = 0x3a6f;
const GUARD: i16 = 0x5a5a;
#[repr(C)]
struct Entry {
    name: Text,
    handler: P,
    reason: Text,
    alias: Text,
}
unsafe extern "C" {
    static __dso_handle: u8;
    fn getsectiondata(
        header: *const u8,
        segment: Text,
        section: Text,
        size: *mut usize,
    ) -> *const Entry;
}

fn services() -> Table {
    let mut size = 0;
    let mut all = BTreeMap::new();
    let mut table = Table::new();
    // SAFETY: Only the service under test registers entries in swforce.
    unsafe {
        let p = getsectiondata(
            &raw const __dso_handle,
            c"__DATA".as_ptr(),
            c"swforce".as_ptr(),
            &mut size,
        );
        assert!(!p.is_null() && p.is_aligned());
        assert_eq!(size, size_of::<[Entry; 58]>());
        for e in std::slice::from_raw_parts(p, 58) {
            assert!(
                !e.name.is_null()
                    && !e.reason.is_null()
                    && !e.handler.is_null()
                    && e.alias.is_null()
            );
            let name = CStr::from_ptr(e.name).to_str().unwrap();
            let reason = CStr::from_ptr(e.reason);
            assert!(all.insert(name, (e.handler, reason)).is_none());
        }
    }
    for line in include_str!(env!("FEO_CODEC_NAMES")).lines() {
        let (label, name) = line.split_once(' ').unwrap();
        let (handler, reason) = all.remove(name).unwrap_or_else(|| panic!("missing {name}"));
        assert!(table.insert(label, handler).is_none());
        println!("{label} {name} {reason:?}");
    }
    assert!(all.is_empty());
    table
}

thread_local! {
    static MAP: RefCell<BTreeMap<P,P>> = const { RefCell::new(BTreeMap::new()) };
    static GUEST: Cell<usize> = const { Cell::new(0) };
    static EVENT: Cell<usize> = const { Cell::new(0) };
    static SIGNALS: Cell<i32> = const { Cell::new(0) };
}
fn sp() -> usize {
    let addr;
    unsafe { core::arch::asm!("mov {}, sp", out(reg) addr, options(nostack, nomem)) };
    addr
}
#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(addr: usize) -> i32 {
    i32::from(GUEST.get().abs_diff(addr) < 64 * 1024)
}
#[unsafe(no_mangle)]
extern "C" fn objmap_put(key: P, value: P) {
    assert_eq!(dm_guest_as_contains(sp()), 0);
    MAP.with_borrow_mut(|map| assert!(map.insert(key, value).is_none()));
}
#[unsafe(no_mangle)]
extern "C" fn objmap_get(key: P) -> P {
    assert_eq!(dm_guest_as_contains(sp()), 0);
    MAP.with_borrow(|map| map.get(&key).copied().unwrap_or(null_mut()))
}
#[unsafe(no_mangle)]
extern "C" fn objmap_del(key: P) -> P {
    MAP.with_borrow_mut(|map| map.remove(&key).unwrap_or(null_mut()))
}
#[unsafe(no_mangle)]
extern "C" fn hle_bind_system_event(event: P, auto: i32) {
    assert_eq!(dm_guest_as_contains(sp()), 0);
    assert_eq!(auto, 1);
    EVENT.set(event as usize);
}
#[unsafe(no_mangle)]
extern "C" fn hle_system_event_binding(event: P) -> u64 {
    assert_eq!(event as usize, EVENT.get());
    event as u64 ^ 0x4581
}
#[unsafe(no_mangle)]
extern "C" fn hle_signal_system_event_binding(binding: u64) -> i32 {
    assert_eq!(binding, EVENT.get() as u64 ^ 0x4581);
    SIGNALS.set(SIGNALS.get() + 1);
    1
}

fn packet(seed: u32, streams: i32) -> Vec<u8> {
    let mut data = vec![0; 4];
    data.extend(seed.to_be_bytes());
    // Single-frame 20 ms CELT or SILK. Include a self-delimited size for
    // every stream before the last, and vary the test bits per stream.
    for i in 0..streams {
        data.push(if seed & 2 == 0 { 0xfc } else { 0x48 });
        let n = 2 + (seed >> 4) as u8 % 23;
        if i + 1 != streams {
            data.push(n);
        }
        for j in 0..n {
            data.push(seed.rotate_left((i as u32 + u32::from(j)) % 32) as u8);
        }
    }
    let len = data.len() as u32 - 8;
    data[..4].copy_from_slice(&len.to_be_bytes());
    data
}

fn record(pcm: &[i16]) {
    // Compare even untouched samples, including sentinels after the output.
    let bytes = unsafe { std::slice::from_raw_parts(pcm.as_ptr().cast(), size_of_val(pcm)) };
    std::io::stdout().write_all(bytes).unwrap();
}

macro_rules! hook {
    ($t:expr, $label:expr, $sig:ty) => {
        std::mem::transmute::<P, $sig>($t[$label])
    };
    ($t:expr, $label:expr, ($($ty:ty),*) -> $ret:ty) => {
        hook!($t, $label, unsafe extern "C" fn($($ty),*) -> $ret)
    };
}
macro_rules! get {
    ($t:expr, $name:expr, $hw:expr) => {
        hook!($t, $name, (P) -> i32)($hw)
    };
}
macro_rules! action {
    ($t:expr, $name:expr, $hw:expr) => {
        hook!($t, $name, (P) -> ())($hw)
    };
}

fn direct(t: &Table, seed: u32, rate: i32, ch: i32, multi: bool) {
    let mut object = [0x4210u64; 8];
    let cpp = object.as_mut_ptr().cast::<c_void>();
    let hw = cpp.wrapping_byte_add(8);
    let streams = if multi { 1 + (seed % 3) as i32 } else { 1 };
    let stereo = (seed >> 7) as i32 % (streams + 1);
    let channels = if multi {
        streams + stereo + ((seed >> 3) & 1) as i32
    } else {
        ch
    };
    let mut map: Vec<u8> = (0..channels)
        .map(|i| if i >= streams + stereo { 255 } else { i as u8 })
        .collect();
    if seed & 8 != 0 {
        map.reverse();
    }
    let mut packet = packet(seed, streams);
    let len = packet.len();
    packet.extend_from_within(..);
    let input = packet.as_ptr();
    let n = rate / 50;
    let count = (channels * n) as usize;
    let mut pcm = vec![GUARD; count + 8];
    let mut consumed = 0;
    let mut samples = 0;
    let pick = |a, b| if multi { b } else { a };
    // SAFETY: Signatures match the pinned service. Each guest body starts
    // after the C++ vtable, and the backing arrays outlive all callbacks.
    unsafe {
        let size = if multi {
            let sz = hook!(t, "MsWorkSize", (i32, i32, i32, i32) -> usize)(
                rate, channels, streams, stereo,
            );
            assert_eq!(
                hook!(t, "MsWorkSize5", (i32, i32, i32, i32, i32) -> usize)(
                    rate,
                    channels,
                    streams,
                    stereo,
                    seed as i32
                ),
                sz
            );
            assert_eq!(
                hook!(t, "MsCppWorkSize", (P, i32, i32, i32, i32) -> usize)(
                    cpp, rate, channels, streams, stereo
                ),
                sz
            );
            sz
        } else {
            let sz = hook!(t, "WorkSize2", (i32, i32) -> usize)(rate, channels);
            assert_eq!(
                hook!(t, "WorkSize", (i32, i32, i32) -> usize)(rate, channels, seed as i32),
                sz
            );
            assert_eq!(
                hook!(t, "CppWorkSize", (P, i32, i32) -> usize)(cpp, rate, channels),
                sz
            );
            sz
        };
        assert!(size > 0);
        let mut work = vec![0u8; size];
        let buf = work.as_mut_ptr().cast();
        let is_init = pick("CppIsInit", "MsCppIsInit");
        assert_eq!(get!(t, is_init, cpp), 0);
        if multi {
            let init = hook!(t, "MsInit", (P, i32, i32, i32, i32, Input, P, usize, i32) -> i32);
            assert_eq!(
                init(
                    hw,
                    rate,
                    channels,
                    streams,
                    stereo,
                    null(),
                    buf,
                    size - 1,
                    3
                ),
                8
            );
            assert_eq!(
                init(hw, rate, channels, streams, stereo, null(), buf, size, 3),
                11
            );
            let mut bad = map.clone();
            bad[0] = (streams + stereo) as u8;
            assert_eq!(
                init(
                    hw,
                    rate,
                    channels,
                    streams,
                    stereo,
                    bad.as_ptr(),
                    buf,
                    size,
                    3
                ),
                11
            );
            assert_eq!(
                init(
                    hw,
                    rate,
                    channels,
                    streams,
                    stereo,
                    map.as_ptr(),
                    buf,
                    size,
                    3
                ),
                0
            );
            assert_eq!(
                hook!(t, "MsCppInit", (P, i32, i32, i32, i32, Input, P, usize) -> i32)(
                    cpp,
                    rate,
                    channels,
                    streams,
                    stereo,
                    map.as_ptr(),
                    buf,
                    size
                ),
                0
            );
            for label in ["MsTotal", "MsCppTotal", "MsStereo", "MsCppStereo"] {
                assert_eq!(
                    get!(t, label, if label.contains("Cpp") { cpp } else { hw }),
                    if label.ends_with("Total") {
                        streams
                    } else {
                        stereo
                    }
                );
            }
        } else {
            let init = hook!(t, "Init", (P, i32, i32, P, usize, i32) -> i32);
            assert_eq!(init(hw, rate, channels, buf, size - 1, 0), 8);
            assert_eq!(init(hw, rate, channels, buf, size, 0), 0);
            assert_eq!(
                hook!(t, "CppInit", (P, i32, i32, P, usize) -> i32)(cpp, rate, channels, buf, size),
                0
            );
        }
        assert_eq!(object[0], 0x4210);
        assert_eq!(object[1], 1);
        assert_eq!(get!(t, is_init, cpp), 1);
        assert_eq!(get!(t, pick("Rate", "MsRate"), hw), rate);
        assert_eq!(get!(t, pick("CppRate", "MsCppRate"), cpp), rate);
        assert_eq!(get!(t, pick("Ch", "MsCh"), hw), channels);
        assert_eq!(get!(t, pick("CppCh", "MsCppCh"), cpp), channels);
        assert_eq!(hook!(t,pick("Time","MsTime"),(P) -> i64)(hw), 0);

        let decode = hook!(t, pick("Decode", "MsDecode"), Decode);
        let interleaved = hook!(
            t,
            pick("CppDecodeInterleaved", "MsCppDecodeInterleaved"),
            Decode
        );
        let planar = hook!(t, pick("CppDecodePlanar", "MsCppDecodePlanar"), Planar);
        let bytes = count * 2;
        let out = pcm.as_mut_ptr();
        assert_eq!(
            decode(hw, &mut consumed, &mut samples, out, bytes, input, len - 1),
            6
        );
        assert_eq!(
            decode(hw, &mut consumed, &mut samples, out, bytes - 1, input, len),
            7
        );
        assert_eq!(
            decode(
                hw,
                &mut consumed,
                &mut samples,
                null_mut(),
                bytes,
                input,
                len
            ),
            7
        );
        assert_eq!((consumed, samples), (0, 0));
        assert_eq!(
            decode(
                hw,
                &mut consumed,
                &mut samples,
                out,
                bytes,
                input,
                packet.len()
            ),
            0
        );
        assert_eq!((consumed, samples), (len, n));
        assert!(pcm[count..].iter().all(|&x| x == GUARD));
        record(&pcm);
        action!(t, pick("Reset", "MsReset"), hw);
        assert_eq!(
            interleaved(cpp, null_mut(), null_mut(), out, bytes + 1, input, len),
            0
        );
        record(&pcm);

        let mut planes = vec![GUARD; count + 8];
        let mut pointers: Vec<_> = (0..channels)
            .map(|i| planes.as_mut_ptr().add((i * n) as usize))
            .collect();
        let pp = pointers.as_mut_ptr();
        action!(t, pick("CppReset", "MsCppReset"), cpp);
        let plane_bytes = if seed & 8 != 0 {
            usize::MAX
        } else {
            n as usize * 2 + 1
        };
        assert_eq!(
            planar(
                cpp,
                &mut consumed,
                &mut samples,
                pp,
                channels - 1,
                plane_bytes,
                input,
                len
            ),
            7
        );
        assert_eq!(
            planar(
                cpp,
                &mut consumed,
                &mut samples,
                pp,
                channels,
                plane_bytes,
                input,
                len
            ),
            0
        );
        for (c, plane) in planes[..count].chunks_exact(n as usize).enumerate() {
            assert!(
                plane
                    .iter()
                    .copied()
                    .eq(pcm[c..count].iter().copied().step_by(channels as usize))
            );
        }
        record(&planes);
        pointers[0] = null_mut();
        consumed = 0;
        samples = -1;
        assert_eq!(
            planar(
                cpp,
                &mut consumed,
                &mut samples,
                pp,
                channels,
                plane_bytes,
                input,
                len
            ),
            7
        );
        assert_eq!((consumed, samples), (len, -1));
        assert_eq!(
            hook!(t,pick("CppSetContext","MsCppSetContext"),(P,Input,usize) -> i32)(
                cpp, input, len
            ),
            0
        );

        // The same arbitrary data after resetting is also decoded by both
        // builds. Cover malformed lengths, packet counts and TOC bytes.
        let mut malformed = packet[..len].to_vec();
        match seed % 5 {
            0 => malformed[..4].fill(0xff),
            1 => malformed[..4].fill(0),
            2 => malformed[8] = 0xff,
            _ => malformed[8] = (seed >> 12) as u8,
        }
        let err = decode(
            hw,
            &mut consumed,
            &mut samples,
            out,
            bytes,
            malformed.as_ptr(),
            len,
        );
        println!("{seed} {size} {err} {consumed} {samples}");
        record(&pcm);
        if seed & 2 == 0 {
            action!(t, pick("Fini", "MsFini"), hw);
        } else {
            action!(t, pick("CppFini", "MsCppFini"), cpp);
        }
        assert_eq!(get!(t, is_init, cpp), 0);
        assert_eq!(object[1], 0);
        assert!(work.iter().all(|&b| b == 0));
    }
}

fn manager(t: &Table, seed: u32, rate: i32, channels: i32) {
    let mut storage = [0u64; 3];
    let mut event = [0u64; 8];
    let mut a = [0u64; 6];
    let mut b = [0u64; 6];
    let gm = storage.as_mut_ptr().cast();
    let first = a.as_mut_ptr().cast();
    let second = b.as_mut_ptr().cast();
    let packet = packet(seed, 1);
    let len = packet.len();
    let mut pcm = vec![GUARD; 2 * 960 + 8];
    let mut samples = -1;
    let mut used = 0;
    let decoders = (seed % 4) as i32;
    let io = 2 + (seed % 6) as i32;
    let mut work = [0u8; 4096];
    let frame = 20_000_000;
    // SAFETY: Both guest decoder objects, the manager and its event stay
    // live through teardown, including calls after manager finalization.
    unsafe {
        let size = hook!(t, "MgrWorkSize", (i32, i32, i64, i32, i32) -> usize)(
            rate, channels, frame, decoders, io,
        );
        assert_eq!(size, work.len());
        let init = hook!(t, "MgrInit", (P, P, i32, i32, i64, i32, i32, P, usize) -> i32);
        assert_eq!(
            init(
                gm,
                event.as_mut_ptr().cast(),
                rate,
                channels,
                frame,
                decoders,
                io,
                work.as_mut_ptr().cast(),
                size
            ),
            0
        );
        assert_ne!(storage[0], 0);
        assert_eq!(get!(t, "MgrTotalIo", gm), io);
        assert_eq!(get!(t, "MgrTotalDec", gm), decoders.max(1));
        let open = hook!(t, "MgrDecInit", (P, i32, i32, i64, P) -> i32);
        assert_eq!(open(first, 44100, channels, frame, gm), 8);
        for hw in [first, second] {
            assert_eq!(open(hw, rate, channels, frame, gm), 0);
            assert_eq!(get!(t, "Rate", hw), rate);
            assert_eq!(get!(t, "Ch", hw), channels);
        }
        assert_eq!(get!(t, "MgrUsingDec", gm), 2);
        assert_eq!(get!(t, "MgrFreeDec", gm), (decoders - 2).max(0));
        let enqueue = hook!(t, "Enqueue", (P, *mut usize, Input, usize) -> i32);
        let dequeue = hook!(t, "Dequeue", (P, *mut i32, *mut i16, usize) -> i32);
        let execute = hook!(t, "Execute", (P) -> i32);
        let before = SIGNALS.get();
        assert_eq!(execute(gm), 0);
        assert_eq!(SIGNALS.get(), before);
        assert_eq!(
            enqueue(first, &mut used, packet.as_ptr(), seed as usize % 8),
            BUSY
        );
        assert_eq!(used, 0);
        assert_eq!(enqueue(second, &mut used, packet.as_ptr(), 0x1801), BUSY);
        for i in 0..io {
            let decoder = if i % 2 == 0 { first } else { second };
            let size = if i % 2 == 0 { len } else { 8 };
            assert_eq!(enqueue(decoder, &mut used, packet.as_ptr(), size), 0);
            assert_eq!(used, size);
            assert_eq!(get!(t, "MgrUsingIo", gm), i + 1);
        }
        assert_eq!(enqueue(first, &mut used, packet.as_ptr(), len), BUSY);
        assert_eq!(used, 0);
        assert_eq!(get!(t, "Waiting", first), (io + 1) / 2);
        assert_eq!(get!(t, "Executing", second), 0);
        assert_eq!(get!(t, "MgrFreeIo", gm), 0);
        assert_eq!(execute(gm), 0);
        assert_eq!(SIGNALS.get(), before + 1);
        assert_eq!(get!(t, "Waiting", first), 0);
        assert_eq!(get!(t, "Completed", second), io / 2);
        for (hw, expected) in [(first, rate / 50), (second, 960)] {
            pcm.fill(GUARD);
            let bytes = (expected * channels * 2) as usize;
            assert_eq!(dequeue(hw, &mut samples, pcm.as_mut_ptr(), bytes - 1), BUSY);
            assert_eq!(samples, 0);
            assert_eq!(dequeue(hw, &mut samples, pcm.as_mut_ptr(), bytes), 0);
            assert_eq!(samples, expected);
            if hw == second {
                assert!(pcm[..bytes / 2].iter().all(|&x| x == 0));
            }
            assert!(pcm[bytes / 2..].iter().all(|&x| x == GUARD));
            record(&pcm);
        }
        assert_eq!(enqueue(first, null_mut(), packet.as_ptr(), len), 0);
        action!(t, "Reset", first);
        assert_eq!(get!(t, "Completed", first), 0);
        assert_eq!(get!(t, "Waiting", first), 0);
        assert_eq!(dequeue(first, &mut samples, pcm.as_mut_ptr(), 3840), BUSY);
        assert_eq!(get!(t, "MgrUsingIo", gm), io / 2 - 1);
        action!(t, "Fini", second);
        assert_eq!(get!(t, "MgrFreeIo", gm), io);
        assert_eq!(get!(t, "MgrUsingDec", gm), 1);
        // Test FIFO ordering and packet ownership. Change the same source
        // in-place after each enqueue, then require both original lengths.
        let mut source = packet.clone();
        assert_eq!(enqueue(first, null_mut(), source.as_ptr(), len), 0);
        source[8] = 0xf4; // single 10 ms CELT frame
        assert_eq!(enqueue(first, null_mut(), source.as_ptr(), len), 0);
        source.fill(0);
        assert_eq!(execute(gm), 0);
        assert_eq!(SIGNALS.get(), before + 2);
        for expected in [rate / 50, rate / 100] {
            pcm.fill(GUARD);
            assert_eq!(dequeue(first, &mut samples, pcm.as_mut_ptr(), 3840), 0);
            assert_eq!(samples, expected);
            record(&pcm);
        }
        assert_eq!(get!(t, "MgrFreeIo", gm), io);
        if seed & 4 == 0 {
            action!(t, "Fini", first);
            action!(t, "MgrFini", gm);
        } else {
            assert_eq!(enqueue(first, &mut used, packet.as_ptr(), len), 0);
            action!(t, "MgrFini", gm);
            assert_eq!(get!(t, "Waiting", first), 0);
            assert_eq!(enqueue(first, &mut used, packet.as_ptr(), len), BUSY);
            assert_eq!(dequeue(first, &mut samples, pcm.as_mut_ptr(), 3840), BUSY);
            action!(t, "Reset", first);
            action!(t, "Fini", first);
        }
        action!(t, "MgrFini", gm);
        assert_eq!(storage, [0; 3]);
        assert_eq!(a, [0; 6]);
        assert_eq!(b, [0; 6]);
    }
}

fn main() {
    let t = services();
    for i in 0..512u32 {
        GUEST.set(if i.is_multiple_of(2) { 0 } else { sp() });
        let seed = i.wrapping_mul(0x9e37_79b9).wrapping_add(17);
        let rate = [8000, 12000, 16000, 24000, 48000][i as usize % 5];
        let channels = 1 + ((seed >> 5) & 1) as i32;
        direct(&t, seed, rate, channels, false);
        direct(&t, seed, rate, channels, true);
        manager(&t, seed, rate, channels);
        MAP.with_borrow(|map| assert!(map.is_empty()));
    }
    assert_eq!(SIGNALS.get(), 1024);
}
