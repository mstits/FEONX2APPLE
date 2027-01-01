// SPDX-License-Identifier: MIT
// Compiled alongside nvn_record.rs to check the private ABI and allocation
// state without exporting any additional symbols from the production host.
use core::{ffi::CStr, mem::size_of_val, slice};

unsafe extern "C" {
    static mut trial_frame: u64;
    static mut messages: [c_char; 8192];
    fn ref_expand(h: Header, p: *const u8, out: *mut u8) -> usize;
    fn ref_linear(handle: u64, len: *mut usize) -> *mut u8;
    fn ref_sync_next(iter: *mut ControlIter, entry: *mut u64) -> i32;
    fn ref_sync_record(
        list: *const c_void,
        entry: u64,
        p: *const u8,
        end: *const u8,
        out: *mut Header,
    ) -> i32;
}

fn take_log() -> Vec<u8> {
    unsafe {
        let p = (&raw mut messages).cast::<c_char>();
        let bytes = CStr::from_ptr(p).to_bytes().to_vec();
        p.write(0);
        bytes
    }
}

struct Rng(u32);
impl Rng {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(1664525).wrapping_add(1013904223);
        self.0
    }
}

fn entry(kind: u64, p: *const u8, bytes: usize) -> u64 {
    kind | ((bytes as u64 >> 3) << 44) | (p as u64 >> 3)
}

fn compact(rng: &mut Rng, tag: u8, trial: u32) -> Vec<u64> {
    let a = rng.next() & 0xff_ffff;
    let n = trial % 17;
    let n32 = trial % 33;
    let (args, bytes) = match tag {
        DRAW | DRAW_IND | STATE8 | SCISSOR => (a, 8),
        DRAW_INST | DRAW_IDX | DRAW_IDX_IND => (a, 16),
        DRAW_IDX_INST => (a, 24),
        VIEWPORTS => ((a & 0x03_00ff) | n << 8, n * 16),
        STENCIL | STATE | BARRIER | PRIM_RESTART => (a, 0),
        HANDLES => (
            (a & 0x1ffc0) | [21, 22, 35][trial as usize % 3] | n32 << 17,
            n32 * 4,
        ),
        BUFS => (
            (a & 0x1ffc0) | [20, 49][trial as usize % 2] | n32 << 17,
            n32 * 12,
        ),
        VBUFS => ((a & 255) | n << 8, n * 12),
        VATTR => (n32, n32 * 4),
        VSTREAM => (n, n * 8),
        UBO => ((a & 127) | (trial % 32) << 7, (trial % 32) * 8),
        _ => unreachable!(),
    };
    let size = bytes.next_multiple_of(8) + 8;
    let mut data = vec![pair(u32::from(tag) | (args << 8), size)];
    for _ in 1..size / 8 {
        data.push(pair(rng.next(), rng.next()));
    }
    if trial % 8 == 1 && matches!(tag, DRAW_IND | DRAW_IDX_IND) {
        *data.last_mut().unwrap() = 0;
    }
    data
}

fn equal_bytes(expected: &[u8], actual: &[u8], trial: u32, op: u32) {
    assert_eq!(expected.len(), actual.len(), "trial {trial} op {op:#x}");
    if let Some(i) = expected.iter().zip(actual).position(|(a, b)| a != b) {
        panic!(
            "trial {trial} op {op:#x} byte {i}: expected {}, got {}",
            expected[i], actual[i]
        );
    }
}

fn linear(trial: u32, rng: &mut Rng) {
    let mut records = Vec::new();
    // Compare the complete guarded output as well as its return length.
    for tag in DRAW..=SCISSOR {
        let data = compact(rng, tag, trial);
        let p = data.as_ptr().cast::<u8>();
        let mut expected = [0x55aa_aa55_55aa_aa55u64; 514];
        let mut actual = expected;
        unsafe {
            let h = p.cast::<Header>().read();
            let bytes = ref_expand(h, p, expected.as_mut_ptr().add(1).cast());
            let expanded = feo_nvn_record_expand(h, p, actual.as_mut_ptr().add(1).cast());
            assert_eq!(bytes, expanded, "trial {trial}, op {:#x}", h.op);
            equal_bytes(
                slice::from_raw_parts(expected.as_ptr().cast(), size_of_val(&expected)),
                slice::from_raw_parts(actual.as_ptr().cast(), size_of_val(&actual)),
                trial,
                h.op,
            );
        }
        records.extend(data);
    }
    let mut canonical = vec![0x5555_aaaau64; 512 + trial as usize];
    canonical[0] = pair(3, (canonical.len() * 8) as u32);
    let p = canonical.as_ptr().cast::<u8>();
    let rest = records.as_ptr().cast::<u8>();
    let tail = [
        entry(SYNC, p, 0),
        entry(CHUNK, rest, records.len() * 8),
        entry(SYNC, rest, 8) | LAST,
    ];
    let list = [
        entry(CHUNK, p, SINGLE),
        entry(LINK, tail.as_ptr().cast(), 0),
    ];
    let handle = list.as_ptr() as u64;
    unsafe {
        let mut expected = 0;
        let mut actual = 0;
        let a = ref_linear(handle, &mut expected);
        let b = nvn_rec_linear(handle, &mut actual);
        equal_bytes(
            slice::from_raw_parts(a, expected),
            slice::from_raw_parts(b, actual),
            trial,
            0,
        );
        free(a.cast());
        free(b.cast());
        if trial.is_multiple_of(8) {
            free(ref_linear(handle, ptr::null_mut()).cast());
            free(nvn_rec_linear(handle, ptr::null_mut()).cast());
        }
    }
}

fn control(trial: u32, rng: &mut Rng) {
    let mut links = [0u64; 1026];
    let p = links.as_ptr().cast::<u8>();
    let hops = match trial % 4 {
        0 => 1023,
        1 => 1024,
        2 => 0,
        _ => (rng.next() % 1000) as usize,
    };
    for (i, e) in links[..hops].iter_mut().enumerate() {
        *e = entry(LINK, p.wrapping_add((i + 1) * 8), 0);
    }
    links[hops] = if trial % 3 == 1 {
        u64::from(rng.next())
    } else {
        entry(CHUNK, p, 0)
    };
    links[hops + 1] = entry(SYNC, p, 8) | LAST;
    let p = links.as_ptr().cast::<u8>();
    let mut a = ControlIter { cursor: p, done: 0 };
    let mut b = ControlIter { cursor: p, done: 0 };
    for _ in 0..3 {
        let (mut e1, mut e2) = (42, 42);
        unsafe {
            let x = ref_sync_next(&mut a, &mut e1);
            let expected = take_log();
            let y = feo_nvn_sync_next(&mut b, &mut e2);
            assert_eq!(
                (x, a.cursor, a.done, e1, expected),
                (y, b.cursor, b.done, e2, take_log())
            );
        }
    }
    let mut piece = [0u8; 128];
    let start = piece.as_mut_ptr();
    let header = start.wrapping_add((trial as usize % 16) + 1);
    let v = entry(CHUNK, start, piece.len());
    for (size, rem) in [
        (8, 0),
        (8, 6),
        (0, 8),
        (16, 15),
        (12, 16),
        (8, 8),
        (88, 95),
        (rng.next(), 72),
    ] {
        unsafe {
            header.cast::<Header>().write_unaligned(Header {
                op: rng.next(),
                size,
            });
            let mut h1 = Header { op: 123, size: 456 };
            let mut h2 = h1;
            let end = header.add(rem);
            let x = ref_sync_record(p.cast(), v, header, end, &mut h1);
            let expected = take_log();
            let y = feo_nvn_sync_record(p.cast(), v, header, end, &mut h2);
            assert_eq!(
                (x, h1.op, h1.size, expected),
                (y, h2.op, h2.size, take_log())
            );
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn check_record() {
    let mut rng = Rng(0xe234_11a8);
    for trial in 0..256 {
        unsafe {
            trial_frame = u64::from(trial + 1) * 301;
        }
        linear(trial, &mut rng);
        control(trial, &mut rng);
    }
    allocator_checks();
    println!(
        "NVN records matched 256 trials with statistics {}",
        stats_on()
    );
}

unsafe extern "C" {
    fn ref_size(c: *const Command, empty: i32, n: usize) -> usize;
    fn ref_alloc(c: Cmd, size: u32) -> *mut u8;
    fn ref_commands_alloc(c: Ptr, op: u32, size: u32) -> *mut u8;
    fn ref_sync_copy_alloc(c: Cmd, op: u32, size: u32) -> *mut u8;
    fn ref_sync_segment(c: Cmd, p: *mut u8, len: usize, empty: i32);
    fn ref_sync_written(c: *const Command, p: *const u8, len: u64);
    fn ref_dump();
}

#[derive(Clone, Copy)]
struct Allocator {
    raw: unsafe extern "C" fn(Cmd, u32) -> *mut u8,
    payload: unsafe extern "C" fn(Ptr, u32, u32) -> *mut u8,
    copy: unsafe extern "C" fn(Cmd, u32, u32) -> *mut u8,
    segment: unsafe extern "C" fn(Cmd, *mut u8, usize, i32),
    written: unsafe extern "C" fn(*const Command, *const u8, u64),
    dump: unsafe extern "C" fn(),
}

const REFERENCE: Allocator = Allocator {
    raw: ref_alloc,
    payload: ref_commands_alloc,
    copy: ref_sync_copy_alloc,
    segment: ref_sync_segment,
    written: ref_sync_written,
    dump: ref_dump,
};
const PORT: Allocator = Allocator {
    raw: feo_nvn_record_alloc,
    payload: feo_nvn_commands_alloc,
    copy: feo_nvn_sync_copy_alloc,
    segment: feo_nvn_sync_segment,
    written: feo_nvn_sync_written,
    dump: feo_nvn_record_dump,
};

struct Request {
    allocator: Allocator,
    count: usize,
    wait: usize,
    bytes: usize,
    mem: *mut u8,
}

unsafe extern "C" fn supply(c: Cmd, event: u32, size: usize, data: Ptr) {
    assert_eq!(event, 0);
    unsafe {
        let request = data.cast::<Request>();
        (*request).count += 1;
        (*request).bytes += size;
        if (*request).count > (*request).wait {
            ((*request).allocator.segment)(c, (*request).mem, 2048, 0);
        }
    }
}

struct Guest {
    command: Command,
    control: [u64; 64],
    memory: [u64; 1024],
    request: Request,
}

// Capture the guest object, control queue, all potentially written bytes
// and the loan ownership metadata. Never inspect C struct padding.
unsafe fn snapshot(g: &Guest, trace: &mut Vec<u64>) {
    unsafe {
        let c = &raw const g.command;
        for i in 0..size_of::<Command>() / 8 {
            trace.push(c.cast::<u64>().add(i).read_unaligned());
        }
        trace.extend(g.control);
        trace.extend(g.memory);
        trace.extend([g.request.count as u64, g.request.bytes as u64]);
        let pool = &feo_nvn_record_pool;
        trace.extend([
            *pool.count as u64,
            *pool.capacity as u64,
            *pool.bytes,
            (*pool.held).load(Relaxed) as u64,
        ]);
        for i in 0..*pool.count {
            let s = &*(*pool.segments).add(i);
            trace.extend([
                s.mem as u64,
                s.len as u64,
                s.frame,
                s.busy as u64,
                s.lo as u64,
                s.hi as u64,
                s.rec_id as u64,
            ]);
            trace.extend_from_slice(slice::from_raw_parts(s.mem.cast::<u64>(), 32));
        }
    }
}

unsafe fn allocation(
    g: &mut Guest,
    large: &mut [u64],
    api: Allocator,
    trial: u32,
) -> (Vec<u64>, Vec<u8>) {
    let mut trace = Vec::new();
    unsafe {
        // Seed an exact-size free list at fixed addresses for both sides.
        let pool = &feo_nvn_record_pool;
        (*pool.held).store(0, Relaxed);
        for i in 0..*pool.count {
            let s = &mut *(*pool.segments).add(i);
            s.mem.write_bytes(0xaa, 256);
            s.frame = 0;
            s.busy = 0;
            s.lo = 0;
            s.hi = 0;
            s.rec_id = 0;
        }
        g.memory.fill(0xa5a5_a5a5_a5a5_a5a5);
        g.control.fill(0);
        g.command = core::mem::zeroed();
        let c = &raw mut g.command;
        let mem = g.memory.as_mut_ptr().cast::<u8>();
        let grant = mem.add(trial as usize % 8);
        g.request = Request {
            allocator: api,
            count: 0,
            wait: trial as usize % 3,
            bytes: 0,
            mem: mem.add(4096),
        };
        (*c).ctl_mem = g.control.as_mut_ptr().cast();
        (*c).ctl_size = size_of_val(&g.control) as u32;
        (*c).rec_id = trial + 1;
        (*c).user = (&raw mut g.request).cast();
        for recording in 0..3 {
            (*c).recording = recording;
            for n in [
                0,
                1,
                4096,
                4097,
                SEGMENT,
                SEGMENT + trial as usize,
                usize::MAX,
            ] {
                for empty in 0..2 {
                    assert_eq!(ref_size(c, empty, n), feo_nvn_record_size(c, empty, n));
                }
            }
        }
        (*c).recording = 0;
        (api.segment)(c, ptr::null_mut(), 1 + trial as usize, 1);
        (api.segment)(c, grant, 1024 + trial as usize, 0);
        (*c).recording = 2;
        for i in 0..12 {
            let size = 8 + (trial + i * 5) % 51;
            let op = (trial << 8) | (i + 10);
            let p = match i % 3 {
                0 => (api.payload)(c.cast(), op, size.next_multiple_of(8)),
                1 => (api.copy)(c, op, size.next_multiple_of(8)),
                _ => (api.raw)(c, size),
            };
            trace.push(p as u64);
        }
        snapshot(g, &mut trace);
        (api.segment)(c, mem.add(2048), 8 + trial as usize % 23, 0);
        (*c).callback = Some(supply);
        trace.push((api.payload)(c.cast(), 13, 64) as u64);
        snapshot(g, &mut trace);

        // Force a second short segment, both with and without an owned
        // byte at its end, then borrow again from that borrowed segment.
        (*c).callback = None;
        let short = mem.add(2560);
        (api.segment)(c, short, 8 + trial as usize % 24, 0);
        if trial.is_multiple_of(4) {
            (*c).cursor = (*c).end;
        } else {
            (api.raw)(c, 8);
        }
        (api.payload)(c.cast(), 17, 64);
        (api.segment)(c, ptr::null_mut(), 8, 1);
        (api.copy)(c, 0, 16);
        snapshot(g, &mut trace);
        (api.written)(c, mem, 8192); // The same recording keeps its loans.
        (*c).rec_id += 1;
        (api.written)(c, short, 0);
        (api.written)(c, short.sub(8), 8);
        snapshot(g, &mut trace);
        (api.written)(c, short, 1);
        snapshot(g, &mut trace);
        (api.written)(c, mem, 8192);
        snapshot(g, &mut trace);

        // Force a full piece followed by a record too long for the length
        // field. Check both control entries and the oversized header.
        let start = large.as_mut_ptr().cast::<u8>();
        let len = SINGLE + (trial as usize % 16) * 8;
        large[0] = 0;
        large[MAX_CHUNK / 8] = 0;
        (api.segment)(c, start, size_of_val(large), 0);
        (api.raw)(c, MAX_CHUNK as u32);
        (api.payload)(c.cast(), 7, len as u32);
        trace.extend([large[0], large[MAX_CHUNK / 8]]);
        snapshot(g, &mut trace);
        (api.dump)();
    }
    (trace, take_log())
}

fn allocator_checks() {
    unsafe {
        let pool = &feo_nvn_record_pool;
        let mut g = Guest {
            command: core::mem::zeroed(),
            control: [0; 64],
            memory: [0; 1024],
            request: Request {
                allocator: PORT,
                count: 0,
                wait: 0,
                bytes: 0,
                mem: ptr::null_mut(),
            },
        };
        let mut large = vec![0u64; 270_000];
        // Grow beyond the initial 64 slots, then exercise the same teardown
        // used by the host when it releases the queue.
        for api in [REFERENCE, PORT] {
            for i in 0..70 {
                (api.segment)(&mut g.command, ptr::null_mut(), 1 + i, 1);
                assert_eq!(*pool.count, i + 1);
                assert_eq!(*pool.capacity, if i < 64 { 64 } else { 128 });
                assert_eq!(*pool.bytes, ((i + 1) * SMALL) as u64);
            }
            feo_nvn_record_reset();
            assert!((*pool.segments).is_null());
            assert_eq!(
                (
                    *pool.count,
                    *pool.capacity,
                    *pool.bytes,
                    (*pool.held).load(Relaxed)
                ),
                (0, 0, 0, 0)
            );
            g.command = core::mem::zeroed();
        }
        take_log();
        *pool.capacity = 16;
        *pool.segments = malloc(16 * size_of::<Segment>()).cast();
        *pool.count = 8;
        for i in 0..8 {
            let len = if i == 1 { SMALL } else { SEGMENT };
            *pool.bytes += len as u64;
            (*pool.segments).add(i).write(Segment {
                mem: malloc(len).cast(),
                len,
                frame: 0,
                busy: 0,
                lo: 0,
                hi: 0,
                rec_id: 0,
            });
        }
        for trial in 0..256 {
            trial_frame = u64::from(trial + 1) * 301;
            let (a, log) = allocation(&mut g, &mut large, REFERENCE, trial);
            let (b, actual) = allocation(&mut g, &mut large, PORT, trial);
            assert_eq!(
                String::from_utf8(log).unwrap(),
                String::from_utf8(actual).unwrap(),
                "trial {trial}"
            );
            assert_eq!(a.len(), b.len());
            if let Some(i) = a.iter().zip(&b).position(|(a, b)| a != b) {
                panic!(
                    "allocation trial {trial} word {i} expected {:#x}, got {:#x}",
                    a[i], b[i]
                );
            }
        }
        feo_nvn_record_reset();
    }
}
