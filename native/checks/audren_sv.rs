//! Run both service implementations with the same synthetic HIPC buffers.
//! The fake device blocks the worker only after the four slots are occupied,
//! so the test can issue updates between frames without timing assumptions.
#[path = "../audren_sv.rs"]
mod audren_sv;
#[path = "../mixer.rs"]
mod mixer;
#[allow(dead_code)]
#[path = "../service.rs"]
mod service;

use service::{Answer, Buffer, Request};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    ffi::{CStr, c_char, c_void},
    ptr::null_mut,
    sync::{Condvar, Mutex},
    time::Duration,
};

type Handle = *mut c_void;
type Action = unsafe extern "C" fn(Handle);
unsafe extern "C" {
    fn reference(q: *mut Request) -> u32;
    fn malloc(len: usize) -> Handle;
    fn free(p: Handle);
    static mut g_is_arm32: i32;
    static mut g_guest32_base: *mut u8;
}

#[derive(Clone, Copy)]
struct Session {
    answer: Answer,
    ctx: Handle,
    close: Action,
    stop: Action,
    teardown: Action,
}

thread_local! {
    static SESSION: Cell<Option<Session>> = const { Cell::new(None) };
    static ENTRY: Cell<Option<Action>> = const { Cell::new(None) };
    static THREAD: RefCell<Option<std::thread::JoinHandle<()>>> = const { RefCell::new(None) };
    static DUP: Cell<u32> = const { Cell::new(0) };
    static SPAWN: Cell<bool> = const { Cell::new(true) };
    static ENDS: Cell<(u32, u32)> = const { Cell::new((0x1001, 0x2001)) };
    static CLOSED: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sf_session_lifecycle(
    name: *const c_char,
    answer: Option<Answer>,
    ctx: Handle,
    close: Option<Action>,
    stop: Option<Action>,
    teardown: Option<Action>,
) -> u32 {
    match unsafe { CStr::from_ptr(name) }.to_bytes() {
        b"audren:r" => {
            assert!(!ctx.is_null());
            assert!(
                SESSION
                    .replace(Some(Session {
                        answer: answer.unwrap(),
                        ctx,
                        close: close.unwrap(),
                        stop: stop.unwrap(),
                        teardown: teardown.unwrap(),
                    }))
                    .is_none()
            );
            0xd0001
        }
        b"audren:d" => {
            assert!(
                ctx.is_null()
                    && answer.is_none()
                    && close.is_none()
                    && stop.is_none()
                    && teardown.is_none()
            );
            0xd0002
        }
        _ => panic!("unexpected service"),
    }
}

#[unsafe(no_mangle)]
extern "C" fn hle_new_event(write: *mut u32) -> u32 {
    let (r, w) = ENDS.get();
    unsafe { write.write(w) };
    r
}
#[unsafe(no_mangle)]
unsafe extern "C" fn svc_thread(number: i32, registers: *mut u64) -> i32 {
    assert_eq!(number, 0x16);
    let regs = unsafe { &mut *registers.cast::<[u64; 32]>() };
    assert!(regs[1..].iter().all(|&r| r == 0));
    if let Some(d) = device().as_ref() {
        assert_eq!((d.closes, d.joins), (1, 1));
    }
    CLOSED.with_borrow_mut(|handles| handles.push(regs[0] as u32));
    regs[0] = 0;
    1
}
#[unsafe(no_mangle)]
extern "C" fn hle_dup_readable_handle(read: u32) -> u32 {
    assert_eq!(read, 0x1001);
    DUP.get()
}
#[unsafe(no_mangle)]
extern "C" fn dm_audren_work_size(parameter: *const u8, revision: u32) -> usize {
    assert_eq!(revision, unsafe {
        parameter.add(0x30).cast::<u32>().read_unaligned()
    });
    if revision == u32::from_le_bytes(*b"REV2") {
        0x12000
    } else {
        0
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_guest_thread_spawn(
    entry: Action,
    ctx: Handle,
    priority: i32,
    stack: usize,
) -> Handle {
    assert_eq!((priority, stack), (9, 0x10000));
    assert!(!ctx.is_null());
    if !SPAWN.get() {
        return null_mut();
    }
    assert!(ENTRY.replace(Some(entry)).is_none());
    unsafe { malloc(1) }
}

#[unsafe(no_mangle)]
extern "C" fn dm_guest_thread_join(thread: Handle) {
    assert!(!thread.is_null());
    THREAD.take().unwrap().join().unwrap();
    unsafe { free(thread) };
    device().as_mut().unwrap().joins += 1;
}

#[derive(Default, Debug, PartialEq)]
struct Device {
    queue: VecDeque<usize>,
    blocks: Vec<Vec<i16>>,
    signals: usize,
    starts: usize,
    closes: usize,
    wakes: usize,
    joins: usize,
    waiting: bool,
    release: bool,
}

static DEVICE: Mutex<Option<Device>> = Mutex::new(None);
static READY: Condvar = Condvar::new();

fn device() -> std::sync::MutexGuard<'static, Option<Device>> {
    DEVICE.lock().unwrap()
}

#[unsafe(no_mangle)]
extern "C" fn hle_signal_event_handle(write: u32) -> i32 {
    assert_eq!(write, 0x2001);
    device().as_mut().unwrap().signals += 1;
    1
}
#[unsafe(no_mangle)]
extern "C" fn dm_pcmout_open(channels: i32) -> Handle {
    assert_eq!(channels, 2);
    unsafe { malloc(1) }
}
#[unsafe(no_mangle)]
extern "C" fn dm_pcmout_start(_: Handle) {
    device().as_mut().unwrap().starts += 1;
}
#[unsafe(no_mangle)]
extern "C" fn dm_pcmout_close(output: Handle) {
    device().as_mut().unwrap().closes += 1;
    unsafe { free(output) };
}

#[repr(C)]
struct Stereo {
    next: Handle,
    ptr: *const i16,
    cap: u64,
    size: u64,
    offset: u64,
}

#[unsafe(no_mangle)]
extern "C" fn dm_pcmout_append(_: Handle, buffer: *const Stereo) -> i32 {
    let b = unsafe { &*buffer };
    assert!(b.next.is_null() && b.offset == 0);
    assert_eq!(b.cap, 1024 * 3 * 4);
    assert!(b.size.is_multiple_of(4) && b.size <= b.cap);
    let pcm = unsafe { std::slice::from_raw_parts(b.ptr, b.size as usize / 2) };
    let mut guard = device();
    let d = guard.as_mut().unwrap();
    d.blocks.push(pcm.to_vec());
    // Reject the first write. It must return to the free list for reuse.
    if d.blocks.len() == 1 {
        return 0;
    }
    assert!(d.queue.len() < 4 && !d.queue.contains(&buffer.addr()));
    d.queue.push_back(buffer as usize);
    1
}

#[unsafe(no_mangle)]
extern "C" fn dm_pcmout_released(_: Handle) -> Handle {
    let mut guard = device();
    let d = guard.as_mut().unwrap();
    assert_eq!(d.queue.len(), 4);
    if std::mem::take(&mut d.release) {
        d.queue.pop_front().unwrap() as Handle
    } else {
        null_mut()
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_pcmout_wait(_: Handle, ms: i32) {
    assert_eq!(ms, 10);
    let mut guard = device();
    guard.as_mut().unwrap().waiting = true;
    READY.notify_all();
    let (guard, timeout) = READY
        .wait_timeout_while(guard, Duration::from_secs(5), |g| {
            let d = g.as_ref().unwrap();
            d.wakes == 0 && !d.release
        })
        .unwrap();
    assert!(!timeout.timed_out());
    drop(guard);
}
#[unsafe(no_mangle)]
extern "C" fn dm_pcmout_wake(_: Handle) {
    device().as_mut().unwrap().wakes += 1;
    READY.notify_all();
}

fn wait_frame(release: bool) {
    let mut guard = device();
    if release {
        let d = guard.as_mut().unwrap();
        assert!(d.waiting);
        d.waiting = false;
        d.release = true;
        READY.notify_all();
    }
    let (_guard, timeout) = READY
        .wait_timeout_while(guard, Duration::from_secs(5), |g| {
            !g.as_ref().unwrap().waiting
        })
        .unwrap();
    assert!(!timeout.timed_out());
}

#[derive(PartialEq, Debug)]
struct Reply {
    result: u32,
    message: [u8; 0xc0],
    length: usize,
    moved: u32,
    copy: u32,
    answer: Vec<u8>,
}

fn call(callback: Answer, ctx: Handle, cmd: u32, data: &[u8], answer_len: usize) -> Reply {
    let mut q: Request = unsafe { std::mem::zeroed() };
    q.cmd = cmd;
    q.ctx = ctx;
    q.out.fill(0x91);
    q.out_len = 51;
    q.out_move = 63;
    q.out_copy = 25;
    let mut reply = vec![0xa5; answer_len + 9];
    let mut performance = [0xcd; 192];
    if cmd == 4 {
        q.na = u32::from(!data.is_empty());
        q.nb = if answer_len > 0 { 2 } else { 0 };
        q.a[0] = Buffer {
            p: data.as_ptr().cast_mut(),
            size: data.len() as u64,
        };
        q.b[0] = Buffer {
            p: reply.as_mut_ptr().wrapping_add(1),
            size: answer_len as u64,
        };
        q.b[1] = Buffer {
            p: performance.as_mut_ptr(),
            size: performance.len() as u64,
        };
    } else {
        q.input = data.as_ptr();
        q.in_len = data.len();
    }
    let result = unsafe { callback(&mut q) };
    assert_eq!(performance, [0xcd; 192]);
    assert_eq!(reply[0], 0xa5);
    assert_eq!(&reply[answer_len + 1..], &[0xa5; 8]);
    Reply {
        result,
        message: q.out,
        length: q.out_len,
        moved: q.out_move,
        copy: q.out_copy,
        answer: reply,
    }
}

fn put(p: &mut [u8], at: usize, value: usize) {
    p[at..at + 4].copy_from_slice(&(value as u32).to_le_bytes());
}
fn wide(p: &mut [u8], at: usize, value: usize) {
    p[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

fn update(
    seed: usize,
    phase: usize,
    rate: usize,
    wave: usize,
    coefficients: usize,
) -> (Vec<u8>, usize) {
    let revision = [2, 5, 7, 8][seed % 4];
    let dirty = revision >= 7 && phase != 0;
    let pools = seed % 7;
    let voices = 1 + (seed / 5) % 4;
    let effects = 1 + seed % 3;
    let mut p = vec![0; 0x40];
    p[..4].copy_from_slice(b"REV0");
    p[3] += revision;
    let mut append = |field, size| {
        put(&mut p, field, size);
        let at = p.len();
        p.resize(at + size, 0);
        at
    };
    append(4, 0x10);
    let mp = append(8, pools * 0x20);
    let cr = append(0x10, 0x70);
    let vo = append(0xc, voices * 0x170);
    let fx = append(0x14, effects * 0xc0);
    append(0x24, seed % 19);
    let change = !dirty || phase == 1;
    let mix = append(
        0x18,
        usize::from(dirty) * 0x20 + usize::from(change) * 0x930,
    );
    let sink = append(0x1c, 0x140);
    append(0x20, 0x10);
    let len = p.len();
    put(&mut p, 0x3c, len);
    for i in 0..pools {
        put(&mut p, mp + i * 0x20 + 0x10, (seed + i) % 6);
    }
    for (i, gain) in [1f32, -0.5].iter().enumerate() {
        put(&mut p, cr + 4 + i * 4, gain.to_bits() as usize);
    }
    p[cr + 0x64] = 1;
    for i in 0..voices {
        let v = &mut p[vo + i * 0x170..];
        v[8] = u8::from(phase == 0);
        v[9] = u8::from(i == 0 || phase != 2);
        v[10] = match phase {
            2 => 2,
            3 => 1,
            _ => 0,
        };
        v[11] = [1, 2, 6][(seed + i) % 3];
        put(v, 12, rate);
        put(v, 0x18, 1);
        put(
            v,
            0x1c,
            [1f32, 0.5, 2., 1.25][(seed + i) % 4].to_bits() as usize,
        );
        put(v, 0x20, 0.25f32.to_bits() as usize);
        wide(v, 0x48, coefficients);
        put(v, 0x5c, u32::MAX as usize);
        for slot in 0..4 {
            let w = &mut v[0x60 + 0x38 * slot..];
            wide(w, 0, wave);
            wide(w, 8, 2048);
            put(w, 16, seed % 10);
            put(w, 20, 16 + (seed + slot * 13) % 500);
            w[0x18] = u8::from(slot == seed % 4);
            w[0x19] = u8::from(slot == 1);
            w[0x1a] = u8::from(phase != 0);
        }
        if phase == 1 {
            v[0x159] = (seed % 4) as u8;
        }
    }
    for i in 0..effects {
        let e = &mut p[fx + 0xc0 * i..];
        e[0] = ((seed + i) % 7) as u8;
        e[2] = ((phase + i + seed) % 2) as u8;
    }
    if dirty {
        put(&mut p, mix, 0xcafe_babe);
        put(&mut p, mix + 4, usize::from(change));
    }
    if change {
        let m = &mut p[mix + usize::from(dirty) * 0x20..];
        put(m, 0, if dirty { 0.5f32 } else { 1f32 }.to_bits() as usize);
        put(m, 4, rate);
        put(m, 8, 2);
        m[12] = 1;
        put(m, 0x924, 0x7fff_ffff);
        put(m, 0x928, u32::MAX as usize);
    }
    p[sink] = 1;
    p[sink + 1] = 1;
    put(&mut p, sink + 0x120, 2);
    p[sink + 0x125] = 1;
    let info = if revision >= 5 { 16 } else { 0 };
    (
        p,
        0x40 + 16 * (pools + voices + effects) + 32 + 16 + 0xb0 + info,
    )
}

fn trial(manager: Answer, seed: usize) -> (Vec<Reply>, Device) {
    *device() = Some(Device::default());
    let mut answers = Vec::new();
    let rate = if seed & 4 == 0 { 32000 } else { 48000 };
    let samples = [2, 160, 240, 1024, 32, 12, 144, 20][(seed / 8) % 8];
    let mut parameter = [0u8; 0x48];
    put(&mut parameter, 0, rate);
    put(&mut parameter, 4, samples);
    put(&mut parameter, 8, 1 + seed % 24);
    parameter[0x30..0x34].copy_from_slice(if seed.is_multiple_of(2) {
        b"REV2"
    } else {
        b"REV7"
    });
    for cmd in [1, 2, u32::MAX, 0] {
        answers.push(call(manager, null_mut(), cmd, &parameter, 0));
    }
    let session = SESSION.take().unwrap();
    let ask = |cmd, data: &[u8], n| call(session.answer, session.ctx, cmd, data, n);
    DUP.set(if seed & 8 == 0 { 0x1002 } else { 0 });
    for cmd in [0, 1, 2, 3, 7, 9, 8, 9, 5, 3, 10] {
        answers.push(ask(cmd, &seed.to_le_bytes()[..seed % 8], 0));
    }

    let mut guest = [0i16; 1100];
    for (i, sample) in guest[32..1056].iter_mut().enumerate() {
        *sample = ((i * 343 + seed * 181) as i16).wrapping_sub(701);
    }
    let arm = seed.is_multiple_of(5);
    unsafe {
        g_is_arm32 = i32::from(arm);
        g_guest32_base = guest.as_mut_ptr().cast();
    }
    let base = if arm { 0 } else { guest.as_ptr().addr() };
    for phase in 0..4 {
        let (packet, size) = update(seed, phase, rate, base + 64, base + 2112);
        if phase == 0 {
            let mut bad = packet.clone();
            let field = [4, 8, 12, 16, 20, 24, 28, 32, 36, 60][seed % 10];
            bad[field] ^= 1;
            for (data, n) in [
                (&bad[..], size),
                (&packet[..seed % 64], size),
                (&packet[..], 0),
                (&packet[..], size - 1),
            ] {
                let reply = ask(4, data, n);
                assert_eq!(reply.result, 0x2a2);
                answers.push(reply);
            }
        }
        let reply = ask(4, &packet, size + seed % 3);
        assert_eq!(reply.result, 0);
        answers.push(reply);
        if phase == 0 {
            let entry = ENTRY.take().unwrap();
            let ctx = session.ctx as usize;
            THREAD.replace(Some(std::thread::spawn(move || unsafe {
                entry(ctx as Handle)
            })));
            wait_frame(false);
        } else {
            wait_frame(true);
        }
    }
    answers.push(ask(6, &[], 0));
    answers.push(ask(3, &[], 0));
    wait_frame(true);
    unsafe {
        if !seed.is_multiple_of(3) {
            (session.stop)(session.ctx);
        }
        if seed % 3 == 2 {
            THREAD.take().unwrap().join().unwrap();
            (session.teardown)(session.ctx);
        } else {
            (session.close)(session.ctx);
        }
        g_is_arm32 = 0;
        g_guest32_base = null_mut();
    }
    let mut d = device().take().unwrap();
    assert_eq!(
        (d.starts, d.closes, d.wakes, d.signals, d.blocks.len()),
        (1, 1, 1, 8, 9)
    );
    assert_eq!(d.joins, usize::from(seed % 3 != 2));
    assert!(
        d.blocks
            .iter()
            .all(|b| b.len() == samples * 2 * 48000 / rate)
    );
    assert!(d.blocks.last().unwrap().iter().all(|&s| s == 0));
    assert!(d.blocks[..5].iter().flatten().any(|&s| s != 0));
    d.queue.clear();
    (answers, d)
}

fn main() {
    let entry = &audren_sv::feo_audren_service;
    assert_eq!(unsafe { CStr::from_ptr(entry.name) }, c"audren:u");
    let rust = entry.answer;
    for seed in 0..256 {
        let mut invalid = [0u8; 0x48];
        put(&mut invalid, 0, [44100, 32000, 48000, 0][seed % 4]);
        put(&mut invalid, 4, [240, 1, 1025, 0][seed % 4]);
        for (cmd, size) in [(0, 72), (0, seed % 72), (1, seed % 52)] {
            let invoke = |f| call(f, null_mut(), cmd, &invalid[..size], 0);
            assert_eq!(invoke(reference), invoke(rust));
        }
        let (expected, audio) = trial(reference, seed);
        assert!(CLOSED.take().is_empty());
        let (actual, device) = trial(rust, seed);
        if seed % 3 == 2 {
            // Post-park teardown must not touch the swept handle table.
            assert!(CLOSED.take().is_empty());
        } else {
            assert_eq!(CLOSED.take(), [0x2001, 0x1001]);
        }
        assert_eq!(expected, actual, "reply for {seed}");
        assert_eq!(audio, device, "output for {seed}");
    }
    SPAWN.set(false);
    for manager in [reference as Answer, rust] {
        let mut p = [0; 0x48];
        put(&mut p, 0, 48000);
        put(&mut p, 4, 1);
        assert_eq!(call(manager, null_mut(), 0, &p, 0).result, 0);
        let s = SESSION.take().unwrap();
        unsafe {
            (s.stop)(s.ctx);
            (s.close)(s.ctx);
        }
    }
    assert_eq!(CLOSED.take(), [0x2001, 0x1001]);
    println!("audren:u passed 256 paired renderer sessions and 2304 stereo blocks");
    check_overlaps(rust);
    check_partial_events(rust);
}

fn check_partial_events(rust: Answer) {
    let mut p = [0; 0x48];
    put(&mut p, 0, 48000);
    put(&mut p, 4, 240);
    SPAWN.set(true);
    for seed in 0..256 {
        let handle = 0x1001 + seed;
        let invalid = if seed % 2 == 0 { 0 } else { u32::MAX };
        for pair in [(handle, invalid), (invalid, handle), (handle, handle)] {
            ENDS.set(pair);
            assert_eq!(call(rust, null_mut(), 0, &p, 0).result, 0x2a2);
            assert_eq!(CLOSED.take(), [handle]);
        }
        ENDS.set((invalid, invalid));
        assert_eq!(call(rust, null_mut(), 0, &p, 0).result, 0x2a2);
        assert!(CLOSED.take().is_empty());
        assert!(ENTRY.get().is_none() && SESSION.get().is_none());
    }
    println!("1024 failed renderer event allocations released only owned handles");
}

// The upstream dirty-ID test uses a signed comparison. Exercise the
// unsigned guard and overlapping guest mappings only on the Rust side.
fn check_overlaps(rust: Answer) {
    SPAWN.set(false);
    for seed in 0..256 {
        let mut p = [0; 0x48];
        put(&mut p, 0, 48000);
        put(&mut p, 4, 32);
        assert_eq!(call(rust, null_mut(), 0, &p, 0).result, 0);
        let s = SESSION.take().unwrap();
        let (mut data, size) = update(seed * 4 + 2, 1, 48000, 0, 0);
        let mix = data.len() - 16 - 0x140 - 0x930;
        put(
            &mut data,
            mix + 0x10,
            if seed.is_multiple_of(2) {
                u32::MAX as usize - seed
            } else {
                0x8000_0000 + seed
            },
        );
        let expected = call(s.answer, s.ctx, 4, &data, size);
        assert_eq!(expected.result, 0);
        let offset = seed % 200;
        let mut request: Request = unsafe { std::mem::zeroed() };
        request.ctx = s.ctx;
        request.cmd = 4;
        request.na = 1;
        request.nb = 1;
        let mut copy = data.clone();
        request.a[0] = Buffer {
            p: copy.as_mut_ptr(),
            size: copy.len() as u64,
        };
        request.b[0] = Buffer {
            p: copy.as_mut_ptr().wrapping_add(offset),
            size: size as u64,
        };
        assert_eq!(unsafe { (s.answer)(&mut request) }, 0);
        assert_eq!(&copy[offset..offset + size], &expected.answer[1..1 + size]);
        put(&mut data, mix - 0x20 + 4, seed + 2);
        assert_eq!(call(s.answer, s.ctx, 4, &data, size).result, 0x2a2);
        unsafe {
            (s.close)(s.ctx);
        }
        assert_eq!(CLOSED.take(), [0x2001, 0x1001]);
    }
    println!("256 Rust-only malformed dirty mix and alias tests passed");
}
