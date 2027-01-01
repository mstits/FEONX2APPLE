// Shared fixture for the installed Rust bindings and the pinned Metal calls.
// No real device, queue or shader is created.
use super::*;
use std::{cell::RefCell, ffi::CStr, mem::zeroed, ptr::null};

#[repr(C)]
struct Api {
    init: unsafe extern "C-unwind" fn(*mut Pipeline, i32, Id, *const ShaderInfo) -> i32,
    ok: unsafe extern "C-unwind" fn(*const ShaderInfo) -> i32,
    release: unsafe extern "C-unwind" fn(*mut Pipeline),
    resources: unsafe extern "C-unwind" fn(*mut Replay, *mut Pipeline, *const ShaderInfo, i32),
    push: unsafe extern "C-unwind" fn(*mut Replay, *mut Pipeline, *const ShaderInfo, i32),
    arguments:
        unsafe extern "C-unwind" fn(*mut Replay, *mut Pipeline, *const ShaderInfo, i32) -> i32,
    encode: unsafe extern "C-unwind" fn(*mut Argument, *const Set, *const ShaderInfo, u64) -> i32,
}

unsafe extern "C" {
    static reference: Api;
    static installed: Api;
    fn configure(faults: u32, length: u32, tier: u32);
    fn mock_tag(object: Id) -> u64;
    fn mock_new(tag: u64) -> Id;
    fn record_keep(array: Id);
    fn remaining() -> u32;
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
}

#[derive(Debug, PartialEq)]
enum Event {
    Call(String, [u64; 4]),
    Bytes(Vec<u8>),
    State(&'static str, [u64; 4]),
}

thread_local! {
    static TRACE: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
}

fn record(event: Event) {
    TRACE.with_borrow_mut(|trace| trace.push(event));
}

#[unsafe(no_mangle)]
unsafe extern "C" fn observe(selector: *const c_char, object: u64, a: u64, b: u64, c: u64) {
    let text = unsafe { CStr::from_ptr(selector) }.to_str().unwrap();
    // Layout addresses in a diagnostic need not match across two fixtures.
    let text = if text.starts_with("[dm]") {
        text.split_ascii_whitespace()
            .map(|word| {
                if word.starts_with("0x") {
                    "<layout>"
                } else {
                    word
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        text.into()
    };
    record(Event::Call(text, [object, a, b, c]));
}

#[unsafe(no_mangle)]
unsafe extern "C" fn payload(p: *const u8, len: usize) {
    assert!(len <= 256 && len.is_multiple_of(16));
    record(Event::Bytes(
        unsafe { slice::from_raw_parts(p, len) }.to_vec(),
    ));
}

#[derive(Default)]
struct Owners(Vec<Id>);
impl Owners {
    fn object(&mut self, tag: u64) -> Id {
        let object = unsafe { mock_new(tag) };
        self.0.push(object);
        object
    }
}
impl Drop for Owners {
    fn drop(&mut self) {
        for &object in &self.0 {
            unsafe { objc_release(object) };
        }
    }
}

fn checkpoint(arg: &Argument) {
    unsafe {
        record(Event::State(
            "cache",
            [
                arg.slot.into(),
                arg.set.into(),
                mock_tag(arg.encoder),
                mock_tag(arg.buffer),
            ],
        ));
        record(Event::State(
            "identity",
            [
                arg.source.is_null().into(),
                arg.generation,
                arg.serial,
                arg.encoder_id,
            ],
        ));
        record(Event::State(
            "residency",
            [
                arg.offset as u64,
                arg.counts[0].into(),
                arg.counts[1].into(),
                arg.keep.is_null().into(),
            ],
        ));
        for i in 0..2 {
            record(Event::State(
                "capacity",
                [
                    i as u64,
                    arg.capacities[i].into(),
                    arg.resources[i].is_null().into(),
                    0,
                ],
            ));
            for j in 0..arg.counts[i] as usize {
                record(Event::State(
                    "resource",
                    [i as u64, j as u64, mock_tag(*arg.resources[i].add(j)), 0],
                ));
            }
        }
        record_keep(arg.keep);
    }
}

fn row(kind: u8, set: u8, slot: u8, binding: u16, count: u16, arg_id: u16) -> ShaderResource {
    ShaderResource {
        kind,
        set,
        slot,
        binding,
        count,
        arg_id,
    }
}

fn descriptors(owners: &mut Owners, count: u16, round: u32) -> Vec<Descriptor> {
    let mut entries: Vec<Descriptor> = vec![unsafe { zeroed() }];
    for i in 0..count {
        // Beyond 64 unique samplers the pinned implementation spills to heap.
        // Put the failing sampler last in those cases to exercise cleanup.
        let id = if count > 64 { (i + 2) % count } else { i };
        let n = u64::from(id);
        let mut d = Descriptor {
            buffer: owners.object(1000 + n),
            texture: owners.object(2000 + n),
            sampler: owners.object(3000 + n),
            offset: if i == 1 {
                u64::MAX - 3
            } else {
                n * 512 + u64::from(round)
            },
        };
        if count <= 64 && i > 2 && i % 3 == 0 {
            d.buffer = entries[1].buffer;
            d.texture = entries[2].texture;
            d.sampler = entries[1].sampler;
        }
        if i == 0 && !round.is_multiple_of(3) {
            d.buffer = null_mut();
            d.texture = null_mut();
            d.sampler = null_mut();
        }
        entries.push(d);
    }
    entries
}

fn trial(api: &Api, round: u32) -> Vec<Event> {
    let stage = (round % 7) as i32;
    let idx = stage as usize;
    let first = (round % 4) as u8;
    let second = first + 4;
    let primary = first as usize;
    let secondary = second as usize;
    let binding = ((round * 23) % 127) as u16;
    let slot = (round % 12 + 1) as u8;
    let count = if round.is_multiple_of(127) {
        137 + (round % 23) as u16
    } else if round.is_multiple_of(31) {
        67 + (round % 23) as u16
    } else {
        2 + (round % 18) as u16
    };
    let encoded_length = (round * 43) % 800;
    let pool = unsafe { objc_autoreleasePoolPush() };
    let mut owners = Owners::default();
    let mut inputs = Owners::default();
    let mut pipeline = Box::new(unsafe { zeroed::<Pipeline>() });
    pipeline.push_size = round * 13 % 257;
    pipeline.set_count = 8;
    pipeline.compat = std::array::from_fn(|i| (i as u64 + 1) * 111);
    let mut replay = Box::new(unsafe { zeroed::<Replay>() });
    replay.render = owners.object(10);
    replay.compute = owners.object(11);
    replay.encoder_id = 7;
    let serials = [1 + round as u64, 7 + round as u64];
    replay.submit = &serials[0];
    replay.push[idx] = std::array::from_fn(|i| (i as u32 * 19 + round) as u8);
    let function = owners.object(12);

    let mut layout = Box::new(unsafe { zeroed::<Layout>() });
    layout.index.fill(-1);
    layout.count = 2;
    layout.total = u32::from(count) + 1;
    layout.index[binding as usize] = 0;
    layout.index[127] = 1;
    layout.bindings[0].binding = binding.into();
    layout.bindings[0].base = 1;
    layout.bindings[0].count = count.into();
    layout.bindings[0].dynamic = (round % 21) as i32 - 2;
    layout.bindings[1].binding = 127;
    layout.bindings[1].dynamic = 3;
    pipeline.layouts[primary] = &*layout;
    pipeline.layouts[secondary] = &*layout;
    let descriptors = descriptors(&mut inputs, count, round);
    let regular = ptr::dangling_mut::<u8>().cast();
    let mut sets: [Set; 2] = std::array::from_fn(|i| Set {
        layout: &*layout,
        pool: if (round as usize + i).is_multiple_of(2) {
            regular
        } else {
            null_mut()
        },
        prev: null_mut(),
        next: null_mut(),
        descriptors: descriptors.as_ptr(),
        generation: round as u64 * 100 + i as u64 + 1,
    });
    let bound = if stage == COMPUTE {
        &mut replay.compute_sets
    } else {
        &mut replay.graphics_sets
    };
    for (i, index) in [primary, secondary].into_iter().enumerate() {
        bound[index].set = &raw const sets[i];
        bound[index].compat = pipeline.compat[index];
        bound[index].offsets = std::array::from_fn(|k| (index * 123 + k + 7) as u32);
    }

    let mut rows = Vec::new();
    for (i, &kind) in b"ubtcs".iter().enumerate() {
        rows.push(row(kind, first, i as u8, binding, (count + 3).min(12), 0));
    }
    rows.push(row(b'p', first, slot, 0, 1, 0));
    rows.push(row(b'x', first, slot, 0, 1, 0));
    rows.push(row(b't', first, slot, 127, 1, 0));
    rows.push(row(b'u', 9, slot, 200, 1, 0));
    let direct = rows.len();
    for (i, &kind) in b"UBTS".iter().enumerate() {
        rows.push(row(
            kind,
            first,
            slot,
            binding,
            count + 2,
            5 + 160 * i as u16,
        ));
    }
    rows.push(row(b'U', first, slot, 128, 2, 0));
    rows.push(row(b'T', second, slot + 12, binding, count, 9));
    rows.push(row(b'S', second, slot + 12, binding, count, 169));
    for &at in &[0, (round % 32) as u8, 32] {
        rows.push(row(b'o', first, at, binding, 1, 0));
    }
    rows.push(row(b'o', second, 3, 127, 1, 0));
    rows.push(row(b'o', 8, 4, binding, 1, 0));
    if !round.is_multiple_of(5) {
        rows.push(row(b'q', first, 8, 0, 1, 0));
    }
    if round.is_multiple_of(13) {
        rows.push(row(b'q', first, 5, 0, 1, 0));
    }
    rows.push(row(b'U', first, 25, binding, 1, 0));
    let mut si = ShaderInfo {
        res: rows.as_mut_ptr(),
        nres: direct as i32,
        ..ShaderInfo::default()
    };
    si.key[..16].copy_from_slice(b"0123456789abcdef");
    let p = &raw mut *pipeline;
    let s = &raw mut *replay;
    unsafe {
        configure(
            if round.is_multiple_of(8) { 8 } else { 0 },
            encoded_length,
            0,
        );
        assert_eq!((api.ok)(null()), 1);
        assert_eq!((api.ok)(&si), 1);
        assert_eq!((api.init)(p, stage, null_mut(), &si), 1);
        assert_eq!((api.init)(p, stage, function, null()), 1);
        (api.resources)(s, p, null(), stage);
        (api.push)(s, p, null(), stage);
        assert_eq!((api.arguments)(s, p, null(), stage), 1);
        assert_eq!((api.arguments)(s, p, &si, stage), 1);
        si.nres = rows.len() as i32 - 1;
        assert_eq!((api.ok)(&si), 0);
        (api.resources)(s, p, &si, stage);
        (api.push)(s, p, &si, stage);

        if round.is_multiple_of(7) {
            configure(1, encoded_length, 1);
            assert_eq!((api.init)(p, stage, function, &si), 0);
            checkpoint(&pipeline.args[idx][0]);
        }
        configure(0, encoded_length, 1);
        assert_eq!((api.ok)(&si), 1);
        if round.is_multiple_of(9) {
            si.nres += 1;
            assert_eq!((api.init)(p, stage, function, &si), 0);
            si.nres -= 1;
        }
        assert_eq!((api.init)(p, stage, function, &si), 1);
        assert_eq!(pipeline.counts[idx], 2);
        let bind = || (api.arguments)(s, p, &si, stage);
        let fault = match round % 3 {
            0 => 2,
            1 => 4,
            _ => 0,
        };
        configure(fault, encoded_length, 1);
        assert_eq!(bind(), i32::from(fault == 0));
        checkpoint(&pipeline.args[idx][0]);
        configure(0, encoded_length, 1);
        assert_eq!(bind(), 1);
        // A second use on this encoder rebinds the buffers but reuses
        // residency. Changing the encoder re-declares both resource lists.
        assert_eq!(bind(), 1);
        replay.encoder_id += 1;
        assert_eq!(bind(), 1);
        replay.submit = &serials[1];
        assert_eq!(bind(), 1);
        sets[0].generation += 4;
        configure(2, encoded_length, 1);
        assert_eq!(bind(), 0);
        checkpoint(&pipeline.args[idx][0]);
        configure(0, encoded_length, 1);
        assert_eq!(bind(), 1);

        // A pushed set is only usable with a compatible layout prefix.
        let push_index = if sets[0].pool.is_null() {
            primary
        } else {
            secondary
        };
        pipeline.compat[push_index] ^= 1;
        assert_eq!(bind(), 0);
        (api.resources)(s, p, &si, stage);
        pipeline.compat[push_index] ^= 1;
        assert_eq!(bind(), 1);
        for arg in &pipeline.args[idx] {
            checkpoint(arg);
        }
        let a = &raw mut pipeline.args[idx][0];
        assert_eq!((api.encode)(a, &sets[0], &si, 999), 1);
        checkpoint(&*a);
        assert_eq!(bind(), 1);

        // The argument buffers must keep the objects alive even after the
        // descriptor owners and the producing autorelease pool have gone.
        drop(inputs);
        objc_autoreleasePoolPop(pool);
        let cleanup = objc_autoreleasePoolPush();
        for arg in &pipeline.args[idx] {
            checkpoint(arg);
        }
        (api.release)(p);
        (api.release)(p);
        for arg in &pipeline.args[idx] {
            checkpoint(arg);
        }
        drop(owners);
        objc_autoreleasePoolPop(cleanup);
        assert_eq!(remaining(), 0, "leaked objects after round {round}");
    }
    TRACE.take()
}

// Replacing a cache entry many times before a submission's autorelease
// pool drains should retain just the latest list of wrappers.
fn replacement_lifetime() {
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let mut owners = Owners::default();
        let mut many = Samplers::new();
        let mut one = Samplers::new();
        for i in 0..160 {
            let sampler = owners.object(3000 + i);
            many.add(sampler);
            many.add(sampler);
            if i == 137 {
                one.add(sampler);
            }
        }
        objc_autoreleasePoolPop(pool);
        let pool = objc_autoreleasePoolPush();
        let mut arg: Argument = zeroed();
        arg.retain_objects(&many);
        drop(owners);
        assert_eq!(remaining(), 160);
        arg.retain_objects(&one);
        assert_eq!(remaining(), 1, "old cache retained until pool drain");
        arg.retain_objects(&Samplers::new());
        assert_eq!(remaining(), 0);
        objc_autoreleasePoolPop(pool);
    }
}

pub(super) fn run() {
    replacement_lifetime();
    let mut events = 0;
    for round in 0..768 {
        let expected = trial(unsafe { &reference }, round);
        let actual = trial(unsafe { &installed }, round);
        if expected != actual {
            let i = expected
                .iter()
                .zip(&actual)
                .take_while(|(a, b)| a == b)
                .count();
            panic!(
                "round {round} event {i}: {:?} vs {:?}",
                expected.get(i),
                actual.get(i)
            );
        }
        events += actual.len();
    }
    println!(
        "Vulkan bindings matched in 768 paired rounds across seven stages, {events} events, ARC release verified"
    );
}
