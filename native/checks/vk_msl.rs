// SPDX-License-Identifier: MIT
//! Drive the pinned translator and the Rust port through the same C++
//! compiler double. Compare each call, returned binding, source and error.
#[path = "../vk_msl.rs"]
mod vk_msl;
#[path = "../vk_prepare.rs"]
mod vk_prepare;
mod vk_result;

use std::{
    cell::{Cell, RefCell},
    ffi::{CStr, CString, c_char},
    ptr, slice,
};
use vk_result::{KEY, Output};

const VERTEX: u32 = 0;
const FRAGMENT: u32 = 4;
const COMPUTE: u32 = 5;
const UNIFORM: u32 = 0;
const STORAGE: u32 = 1;
const IMAGE: u32 = 2;
const STORAGE_IMAGE: u32 = 3;
const SAMPLER: u32 = 4;
const COMBINED: u32 = 5;
const MODULE: &[u32] = &[0x0723_0203, 0x10000, 0, 1, 0, 1 << 16];

#[repr(C)]
struct Entry {
    name: *const c_char,
    model: u32,
}
struct Input {
    group: u32,
    set: u32,
    binding: u32,
    counts: [u32; 2],
    dimensions: usize,
    literal: [u32; 2],
}

// Read-only slices for the compiler double in vk_msl.hpp. The fixture
// lives on the calling thread and the compiler borrows it synchronously.
#[repr(C)]
struct View<T> {
    data: *const T,
    len: usize,
}
fn view<T>(items: &[T]) -> View<T> {
    View {
        data: items.as_ptr(),
        len: items.len(),
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Resource {
    id: u32,
    type_id: u32,
}
#[repr(C)]
struct Descriptor {
    set: u32,
    binding: u32,
    counts: View<u32>,
    literal: View<u32>,
}
#[repr(C)]
struct RawFixture {
    entries: View<Entry>,
    descriptors: View<Descriptor>,
    resources: [View<Resource>; 7],
    source: *const c_char,
    fail: *const c_char,
    seed: u32,
    workgroup: [u32; 3],
    fail_at: u32,
    special: bool,
}
const _: () = {
    assert!(size_of::<RawFixture>() == 184 && size_of::<Descriptor>() == 40);
};

thread_local! {
    static CURRENT: Cell<*const RawFixture> = const { Cell::new(ptr::null()) };
    static LIVE: Cell<i32> = const { Cell::new(0) };
    static CONSTRUCTED: Cell<u32> = const { Cell::new(0) };
    static PEAK: Cell<i32> = const { Cell::new(0) };
    static TRACE: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
}

#[unsafe(no_mangle)]
extern "C" fn vk_fixture() -> *const RawFixture {
    CURRENT.get()
}

#[unsafe(no_mangle)]
extern "C" fn vk_lifetime(delta: i32) {
    LIVE.set(LIVE.get() + delta);
    PEAK.set(PEAK.get().max(LIVE.get()));
    if delta > 0 {
        CONSTRUCTED.set(CONSTRUCTED.get() + 1);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn vk_trace(data: *const u32, len: usize) {
    // SAFETY: copy the nonempty initializer list before record() returns.
    let values = unsafe { slice::from_raw_parts(data, len) };
    TRACE.with_borrow_mut(|calls| calls.extend_from_slice(values));
}

struct Fixture {
    entries: Vec<(CString, u32)>,
    inputs: Vec<Input>,
    source: String,
    fail: &'static CStr,
    seed: u32,
    workgroup: [u32; 3],
    special: bool,
    push: u32,
    fail_at: u32,
}

impl Fixture {
    fn new(seed: u32) -> Self {
        Self {
            entries: vec![],
            inputs: vec![],
            source: String::new(),
            fail: c"",
            seed,
            workgroup: [1; 3],
            special: false,
            push: 0,
            fail_at: 0,
        }
    }

    fn entry(&mut self, name: &str, model: u32) {
        self.entries.push((CString::new(name).unwrap(), model));
    }

    fn add(&mut self, group: u32, set: u32, binding: u32, count: u32) -> &mut Input {
        self.inputs.push(Input {
            group,
            set,
            binding,
            counts: [count; 2],
            dimensions: usize::from(count != 1),
            literal: [1; 2],
        });
        self.inputs.last_mut().unwrap()
    }

    fn run(&self, translate: impl FnOnce() -> Output) -> (Output, Vec<u32>) {
        let source = CString::new(self.source.as_str()).unwrap();
        let entries: Vec<_> = self
            .entries
            .iter()
            .map(|(name, model)| Entry {
                name: name.as_ptr(),
                model: *model,
            })
            .collect();

        // Push constants are counted separately. All other groups index
        // the same descriptor table in the original declaration order.
        let mut groups: [Vec<Resource>; 7] = Default::default();
        groups[0].resize(self.push as usize, Resource::default());
        let mut descriptors = Vec::with_capacity(self.inputs.len());
        for input in &self.inputs {
            let id = descriptors.len() as u32;
            groups[1 + input.group as usize].push(Resource { id, type_id: id });
            descriptors.push(Descriptor {
                set: input.set,
                binding: input.binding,
                counts: view(&input.counts[..input.dimensions]),
                literal: view(&input.literal[..input.dimensions]),
            });
        }
        let raw = RawFixture {
            entries: view(&entries),
            descriptors: view(&descriptors),
            resources: std::array::from_fn(|i| view(&groups[i])),
            source: source.as_ptr(),
            fail: self.fail.as_ptr(),
            seed: self.seed,
            workgroup: self.workgroup,
            fail_at: self.fail_at,
            special: self.special,
        };
        // The two APIs each finish and destroy their C++ objects here.
        // Never expose the fixture outside the dynamic extent of this call.
        CONSTRUCTED.set(0);
        PEAK.set(0);
        assert!(CURRENT.replace(&raw).is_null());
        let result = translate();
        CURRENT.set(ptr::null());
        assert_eq!(LIVE.get(), 0, "leaked compiler");
        (result, TRACE.take())
    }

    fn compare(&self, key: Option<&CStr>) {
        let (expected, trace) = self.run(|| vk_result::pinned(MODULE, key));
        let original = CONSTRUCTED.get();
        let (actual, calls) = self.run(|| vk_result::adapted(vk_result::bytes(MODULE), key));
        // Enumeration and first accepted entry now share one compiler.
        assert_eq!(CONSTRUCTED.get(), original - u32::from(original > 1));
        assert!(PEAK.get() <= 1);
        assert_eq!(calls, trace, "compiler trace for seed {}", self.seed);
        assert_eq!(actual, expected, "translation for seed {}", self.seed);
        if self.fail_at != 0 {
            check_failure(actual, &format!("synthetic phase {}", self.fail_at));
        }
    }
}

fn check_failure(out: Output, error: &str) {
    assert_eq!(out.status, 0);
    assert!(out.entries.is_empty());
    assert_eq!(out.error, error.as_bytes());
}

fn source(i: u32) -> String {
    let mut src = String::from(
        "fast::min(1) fast::max(2) fast::clamp(3) fast::normalize(4)\n\
         _fast::min(1) 3fast::max(2) xfast::normalize(3) fast::clamp (4) fast::sqrt(5)\n",
    );
    src.push_str(&" ".repeat(i as usize));
    src.push_str("float4 frag0 [[color(0)]];\n");
    src.push_str(if i & 8 != 0 { "half4 " } else { "float4 " });
    src.push_str("frag1\t[[color(1)]];\n");
    for (mask, text) in [
        (16, "float4 extra [[color(2)]];\n"),
        (
            32,
            "float4 again [[color(01)]]; [[color(a)]] [[color(12x]]\n",
        ),
        (64, "spvDynamicOffsets\n"),
        (128, "vk_0123456789abcdef fast::min(fast::max(q))\n"),
    ] {
        if i & mask != 0 {
            src.push_str(text);
        }
    }
    src
}

fn resources(i: u32) {
    let mut f = Fixture::new(i);
    f.entry(&format!("fragment_{i}"), FRAGMENT);
    f.source = source(i);
    f.compare(Some(KEY));

    f.push = i % 2;
    for j in 0..4 + i % 45 {
        let count = if j % 3 == 0 { 1 + (j + i) % 35 } else { 1 };
        f.add((i + j) % 5, (3 * j + i) % 8, 127 - j, count);
    }
    f.add(STORAGE, i % 8, 127, 1);
    f.compare(Some(KEY));
    f.add(COMBINED, (i + 3) % 8, 0, 1 + i % 18);
    f.compare(Some(KEY));

    f.inputs.clear();
    f.push = 0;
    for j in 0..28 + i % 9 {
        f.add(UNIFORM, i % 8, j, 1);
    }
    f.compare(Some(KEY));
    f.inputs.clear();
    f.add(IMAGE, 0, 0, 15 + i % 17);
    f.add(COMBINED, 1, 1, 1 + i % 4);
    f.compare(Some(KEY));

    f.inputs.clear();
    match i % 8 {
        0..=4 => {
            let (set, binding, count) = [
                (8, 0, 1),
                (1, 128, 1),
                (1, 127, 0),
                (1, 127, 4097),
                (1, 127, 4096),
            ][i as usize % 8];
            f.add(IMAGE, set, binding, count);
        }
        5 => f.add(STORAGE_IMAGE, 2, 126, 5).literal[0] = 0,
        6 => f.add(SAMPLER, 0, 0, 2).dimensions = 2,
        _ => f.push = 2,
    }
    f.compare(Some(KEY));

    f.inputs.clear();
    f.push = 0;
    f.entry(&format!("compute_{i}"), COMPUTE);
    f.entry("vertex", VERTEX);
    f.entry("unknown", 6);
    f.workgroup[1] = if i.is_multiple_of(3) { 65536 } else { 65535 };
    f.special = i.is_multiple_of(5);
    f.compare(Some(KEY));
    f.fail = c"vertex";
    f.compare(Some(KEY));
    f.entries.clear();
    f.entry("compute", COMPUTE);
    f.workgroup[2] = i;
    f.compare(Some(KEY));
}

fn streamed_bindings(i: u32) {
    let mut f = Fixture::new(i);
    f.entry("one", VERTEX);
    f.entry("two", FRAGMENT);
    // More declarations than slots. Later lists replace prior entries
    // without retaining a second copy of the full reflection stream.
    for n in 0..1025 + i {
        let set = (i + n) % 8;
        let binding = (n / 8 + i) % 128;
        f.add(IMAGE, set, binding, 1 + (i + n) % 5);
    }
    for set in 0..8 {
        f.add(STORAGE_IMAGE, set, (i + set) % 128, 6 + i % 7);
    }
    f.compare(Some(KEY));

    // The first invalid descriptor wins. Multiple push constants have
    // higher priority even when a descriptor is also malformed.
    f.inputs.clear();
    f.add(UNIFORM, i % 8, i % 128, 1);
    f.add(STORAGE, 0, 128 + i, 1);
    f.add(IMAGE, 1, 2, 4097 + i);
    f.compare(Some(KEY));
    f.push = 2 + i % 4;
    f.compare(Some(KEY));
}

fn exceptions(i: u32) {
    // All eight sets require argument buffers. Exercise all 32 dynamic
    // offsets, optional push constants and multi-entry cleanup.
    let mut f = Fixture::new(i);
    f.entry("first", VERTEX);
    f.entry("second", COMPUTE);
    f.source = "spvDynamicOffsets".into();
    f.workgroup[0] = i + 1;
    f.push = i % 2;
    for set in 0..8 {
        f.add(IMAGE, set, 127, 32 + (i + set) % 128);
        for b in 0..4 {
            let group = if (set + b + i) % 2 == 1 {
                UNIFORM
            } else {
                STORAGE
            };
            f.add(group, set, b, 1);
        }
    }
    f.compare(Some(KEY));
    for phase in 1..=6 {
        f.fail_at = phase;
        f.compare(Some(KEY));
    }

    // The pinned translator catches only standard exceptions. Test this
    // path through the staged catch-all alone, never across the Rust ABI.
    f.fail_at = 7;
    let (out, calls) = f.run(|| vk_result::adapted(vk_result::bytes(MODULE), Some(KEY)));
    check_failure(out, "unknown SPIRV-Cross exception");
    assert!(!calls.is_empty());
}

fn main() {
    vk_result::check_null();
    let empty = Fixture::new(0);
    for key in [Some(KEY), None, Some(c"short")] {
        empty.compare(key);
    }
    for i in 0..256 {
        resources(i);
        streamed_bindings(i);
        exceptions(i);
    }
    println!(
        "Vulkan MSL matched 4,864 synthetic compiler cases and caught 256 nonstandard exceptions"
    );
}
