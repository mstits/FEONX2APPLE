// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Runtime Vulkan fallback. The C++ shim owns the SPIRV-Cross objects and
//! catches exceptions. All per-entry data lives in one translation context.
use std::{
    ffi::{CStr, c_void},
    ptr, slice,
};

const NONE: u32 = u32::MAX;
const OOM: &[u8] = b"out of memory";
const EXCEEDED: &[u8] = b"resource slots exceeded Metal limits";
type Result<T> = std::result::Result<T, &'static [u8]>;

unsafe extern "C" {
    fn feo_vk_cross(ctx: *mut c_void, raw: *const u32, count: usize, error: *mut u8) -> i32;
    fn CC_SHA256(bytes: *const c_void, count: u32, id: *mut u8) -> *mut u8;
    fn malloc(size: usize) -> *mut c_void;
    fn calloc(count: usize, size: usize) -> *mut u8;
    fn free(p: *mut c_void);
}

// vk_spirv.h
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Resource {
    kind: u8,
    set: u8,
    slot: u8,
    count: u16,
    binding: u16,
    arg_id: u16,
}
#[repr(C)]
struct Entry {
    entry_key: [u8; 17],
    metal_key: [u8; 52],
    stage: i32,
    wg: [u16; 3],
    res: *mut Resource,
    nres: i32,
    msl: *mut u8,
    dual: *mut u8,
}
#[repr(C)]
struct Output {
    entries: *mut Entry,
    count: i32,
    error: [u8; 256],
}

// Shared only with the installer-generated shim. NONE denotes an absent
// binding. The shim fills used/arg_used/pc_used after comp.compile().
#[repr(C)]
struct Input {
    set: u32,
    binding: u32,
    kind: u32,
    dimensions: u32,
    count: u32,
}
#[repr(C)]
struct Binding {
    set: u32,
    binding: u32,
    kind: u32,
    count: u32,
    slot: u32,
    dynamic_index: u32,
    used: u32,
}
#[repr(C)]
struct Layout {
    bindings: *mut Binding,
    count: usize,
    arg: [u32; 8],
    pc: u32,
    dynamic: u32,
    arg_used: u32,
    pc_used: u32,
}
const _: () = {
    assert!(size_of::<Resource>() == 10 && size_of::<Entry>() == 120 && size_of::<Output>() == 272);
    assert!(size_of::<Input>() == 20 && size_of::<Binding>() == 28 && size_of::<Layout>() == 64);
};

#[derive(Default, Clone, Copy)]
struct Counts {
    buffer: u32,
    texture: u32,
    sampler: u32,
}

impl Counts {
    fn fits(self) -> bool {
        self.buffer <= 31 && self.texture <= 31 && self.sampler <= 16
    }

    // A combined image sampler consumes matching slots in both namespaces.
    fn place(&mut self, kind: u8, n: u32) -> u32 {
        let slot = match kind {
            b'u' | b'b' => &mut self.buffer,
            b't' => &mut self.texture,
            b's' => &mut self.sampler,
            _ => {
                let start = self.texture.max(self.sampler);
                self.texture = start + n;
                self.sampler = start + n;
                return start;
            }
        };
        let start = *slot;
        *slot += n;
        start
    }
}

fn argument_sets(bindings: &[Binding], push: bool) -> Result<[bool; 8]> {
    let mut sets = [Counts::default(); 8];
    for b in bindings {
        let s = &mut sets[b.set as usize];
        match b.kind as u8 {
            b'u' | b'b' => s.buffer += b.count,
            b't' => s.texture += b.count,
            b's' => s.sampler += b.count,
            _ => {
                s.texture += b.count;
                s.sampler += b.count;
            }
        }
    }
    // Count arrays at their full length. Every promoted set costs a buffer,
    // plus one shared dynamic offsets buffer if any contain buffers.
    let mut chosen = [false; 8];
    loop {
        let mut total = Counts::default();
        let mut dynamic = false;
        for (i, s) in sets.iter().enumerate() {
            if chosen[i] {
                total.buffer += 1;
                dynamic |= s.buffer != 0;
            } else {
                total.buffer += s.buffer;
                total.texture += s.texture;
                total.sampler += s.sampler;
            }
        }
        total.buffer += u32::from(push) + u32::from(dynamic);
        if total.fits() {
            return Ok(chosen);
        }

        // Strictly greater keeps the lower set number on equal savings.
        let mut best = 0;
        let mut promote = None;
        for (i, s) in sets.iter().enumerate() {
            if chosen[i] {
                continue;
            }
            let mut score = 0;
            if total.buffer > 31 {
                score += s.buffer.saturating_sub(1 + u32::from(!dynamic));
            }
            if total.texture > 31 {
                score += s.texture;
            }
            if total.sampler > 16 {
                score += s.sampler;
            }
            if score > best {
                best = score;
                promote = Some(i);
            }
        }
        chosen[promote.ok_or(EXCEEDED)?] = true;
    }
}

fn plan(input: &[Input], push_count: usize, bindings: &mut Vec<Binding>) -> Result<Layout> {
    if push_count > 1 {
        return Err(b"multiple push constant blocks are not supported");
    }
    // Fixed host table bounds also bound all slot arithmetic. Later resource
    // lists overwrite earlier declarations at the same (set, binding).
    let mut indices = [u16::MAX; 8 * 128];
    bindings.clear();
    bindings
        .try_reserve(input.len().min(indices.len()))
        .map_err(|_| OOM)?;
    for r in input {
        if r.set >= 8 || r.binding >= 128 {
            return Err(b"descriptor binding out of host table bounds");
        }
        let count = match r.dimensions {
            0 => 1,
            1 if (1..=4096).contains(&r.count) => r.count,
            1 => return Err(b"unsupported resource array length"),
            _ => return Err(b"multidimensional resource arrays are not supported"),
        };
        let item = Binding {
            set: r.set,
            binding: r.binding,
            kind: r.kind,
            count,
            slot: 0,
            dynamic_index: NONE,
            used: 0,
        };
        let i = &mut indices[(r.set * 128 + r.binding) as usize];
        if *i == u16::MAX {
            *i = bindings.len() as u16;
            bindings.push(item);
        } else {
            bindings[*i as usize] = item;
        }
    }
    bindings.sort_unstable_by_key(|b| (b.set, b.binding));
    let chosen = argument_sets(bindings, push_count != 0)?;
    let mut next_id = [0; 8];
    let mut next = Counts::default();
    let mut dynamic_count = 0;
    for b in bindings.iter_mut() {
        let set = b.set as usize;
        let kind = b.kind as u8;
        if chosen[set] {
            if kind == b'c' {
                return Err(b"combined image sampler in argument buffer not supported");
            }
            b.slot = next_id[set];
            next_id[set] += b.count;
            if matches!(kind, b'u' | b'b') && b.count == 1 {
                b.dynamic_index = dynamic_count;
                dynamic_count += 1;
            }
        } else {
            b.slot = next.place(kind, b.count);
        }
    }
    if dynamic_count > 32 {
        return Err(b"too many dynamic argument-buffer entries");
    }
    let mut buffer = |needed| if needed { next.place(b'b', 1) } else { NONE };
    let pc = buffer(push_count != 0);
    let arg = chosen.map(&mut buffer);
    let dynamic = buffer(dynamic_count != 0);
    if !next.fits() {
        return Err(EXCEEDED);
    }
    Ok(Layout {
        bindings: bindings.as_mut_ptr(),
        count: bindings.len(),
        arg,
        pc,
        dynamic,
        arg_used: 0,
        pc_used: 0,
    })
}

fn resources(bindings: &[Binding], layout: &Layout, msl: &[u8]) -> Result<Vec<Resource>> {
    let mut out = Vec::new();
    // At most one normal record per binding, one per dynamic offset and
    // one each for the push constant and dynamic offsets buffers.
    out.try_reserve(bindings.len() + 34).map_err(|_| OOM)?;
    let single = |kind, slot| Resource {
        kind,
        slot: slot as u8,
        count: 1,
        ..Resource::default()
    };
    let record = |b: &Binding| Resource {
        kind: b.kind as u8,
        set: b.set as u8,
        slot: b.slot as u8,
        binding: b.binding as u16,
        count: b.count as u16,
        arg_id: b.binding as u16,
    };
    for b in bindings {
        if b.used != 0 && layout.arg[b.set as usize] == NONE {
            out.push(record(b));
        }
    }
    if layout.pc_used != 0 {
        out.push(single(b'p', layout.pc));
    }
    for b in bindings {
        if b.used != 0 && layout.arg_used & (1 << b.set) != 0 {
            out.push(Resource {
                kind: (b.kind as u8).to_ascii_uppercase(),
                slot: layout.arg[b.set as usize] as u8,
                arg_id: b.slot as u16,
                ..record(b)
            });
        }
    }
    if layout.dynamic != NONE && find(msl, b"spvDynamicOffsets").is_some() {
        out.push(single(b'q', layout.dynamic));
        for b in bindings {
            if b.used != 0 && b.dynamic_index != NONE {
                out.push(Resource {
                    kind: b'o',
                    slot: b.dynamic_index as u8,
                    ..record(b)
                });
            }
        }
    }
    Ok(out)
}

fn ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

fn find(src: &[u8], token: &[u8]) -> Option<usize> {
    src.windows(token.len()).position(|w| w == token)
}

fn replace(src: &[u8], from: &[u8], to: &[u8], accept: impl Fn(usize) -> bool) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    out.try_reserve(src.len().saturating_add(64))
        .map_err(|_| OOM)?;
    let (mut start, mut at) = (0, 0);
    while let Some(offset) = find(&src[at..], from) {
        at += offset;
        if accept(at) {
            out.try_reserve(at - start + to.len()).map_err(|_| OOM)?;
            out.extend_from_slice(&src[start..at]);
            out.extend_from_slice(to);
            start = at + from.len();
        }
        at += from.len();
    }
    out.try_reserve(src.len() - start).map_err(|_| OOM)?;
    out.extend_from_slice(&src[start..]);
    Ok(out)
}

// Preserve Maxwell NaN/underflow semantics for exactly these four calls.
fn precise(src: &[u8]) -> Result<Vec<u8>> {
    replace(src, b"fast::", b"precise::", |i| {
        let call = &src[i + 6..];
        (i == 0 || !ident(src[i - 1]))
            && (call.starts_with(b"min(")
                || call.starts_with(b"max(")
                || call.starts_with(b"clamp(")
                || call.starts_with(b"normalize("))
    })
}

fn previous_word<'a>(src: &mut &'a [u8]) -> Option<&'a [u8]> {
    while let Some((&last, prefix)) = src.split_last() {
        if !last.is_ascii_whitespace() && last != 11 {
            break;
        }
        *src = prefix;
    }
    let end = *src;
    while let Some((&last, prefix)) = src.split_last() {
        if !ident(last) {
            break;
        }
        *src = prefix;
    }
    (end.len() != src.len()).then_some(&end[src.len()..end.len()])
}

fn dual_source(src: &[u8], name: &[u8]) -> Result<Option<Vec<u8>>> {
    let mut colors = [None; 2];
    let mut pos = 0;
    while let Some(offset) = find(&src[pos..], b"[[color(") {
        let mut before = &src[..pos + offset];
        pos += offset + 8;
        let start = pos;
        while src.get(pos).is_some_and(u8::is_ascii_digit) {
            pos += 1;
        }
        if pos == start || !src[pos..].starts_with(b")]]") {
            continue;
        }
        let mut idx = 0usize;
        for &digit in &src[start..pos] {
            idx = (idx * 10 + usize::from(digit - b'0')).min(2);
        }
        pos += 3;
        if previous_word(&mut before).is_some()
            && let Some(ty) = previous_word(&mut before)
        {
            let Some(color) = colors.get_mut(idx) else {
                return Ok(None);
            };
            *color = Some(ty);
        }
    }
    if colors[0].is_none() || colors[0] != colors[1] {
        return Ok(None);
    }
    let mut suffixed = [0; 58];
    suffixed[..name.len()].copy_from_slice(name);
    suffixed[name.len()..name.len() + 2].copy_from_slice(b"_d");
    let renamed = replace(src, name, &suffixed[..name.len() + 2], |_| true)?;
    replace(&renamed, b"[[color(1)]]", b"[[color(0), index(1)]]", |_| {
        true
    })
    .map(Some)
}

struct Translation {
    key: [u8; 16],
    output: Output,
    last_error: &'static [u8],
    name: [u8; 56],
    bindings: Vec<Binding>,
}

impl Translation {
    // The shim invokes begin once for each of total entries. Increment count
    // only after all results have been allocated and transferred successfully.
    fn begin(&mut self, total: usize, name: &[u8], model: u32) -> Result<()> {
        if self.output.entries.is_null() {
            if total == 0 || total > i32::MAX as usize {
                return Err(OOM);
            }
            self.output.entries = unsafe { calloc(total, size_of::<Entry>()).cast() };
            if self.output.entries.is_null() {
                return Err(OOM);
            }
        }
        let stage = match model {
            0 => 0,
            4 => 1,
            5 => 2,
            _ => return Err(b"unsupported shader stage"),
        };
        let entry = unsafe { &mut *self.output.entries.add(self.output.count as usize) };
        *entry = unsafe { std::mem::zeroed() };
        entry.stage = stage;
        entry.metal_key[..16].copy_from_slice(&self.key);
        let mut len = 16;
        if total > 1 {
            let mut digest = [0; 32];
            unsafe { CC_SHA256(name.as_ptr().cast(), name.len() as u32, digest.as_mut_ptr()) };
            let hex = b"0123456789abcdef";
            for (pair, &byte) in entry.entry_key[..16]
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .zip(&digest)
            {
                pair[0] = hex[usize::from(byte >> 4)];
                pair[1] = hex[usize::from(byte & 15)];
            }
            entry.metal_key[16..19].copy_from_slice(&[b'_', b'0' + model as u8, b'_']);
            entry.metal_key[19..35].copy_from_slice(&entry.entry_key[..16]);
            len = 35;
        }
        self.name[..3].copy_from_slice(b"vk_");
        self.name[3..4 + len].copy_from_slice(&entry.metal_key[..=len]);
        Ok(())
    }

    fn finish(&mut self, layout: &Layout, source: &[u8]) -> Result<()> {
        let entry = unsafe { &mut *self.output.entries.add(self.output.count as usize) };
        let msl = precise(source)?;
        let used = resources(&self.bindings, layout, &msl)?;
        let dual = if entry.stage == 1 {
            let name = self.name.split(|b| *b == 0).next().unwrap_or_default();
            dual_source(&msl, name)?
        } else {
            None
        };
        // The public contract requires malloc-compatible, NUL-terminated
        // strings. Allocate independently of Rust's Vec representation.
        let text = |bytes: &[u8]| -> Result<*mut u8> {
            let p = unsafe { malloc(bytes.len() + 1).cast::<u8>() };
            if p.is_null() {
                return Err(OOM);
            }
            unsafe {
                ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
                *p.add(bytes.len()) = 0;
            }
            Ok(p)
        };
        if !used.is_empty() {
            entry.res = unsafe { calloc(used.len(), size_of::<Resource>()).cast() };
            if entry.res.is_null() {
                return Err(OOM);
            }
            entry.nres = used.len() as i32;
            unsafe { ptr::copy_nonoverlapping(used.as_ptr(), entry.res, used.len()) };
        }
        entry.msl = text(&msl)?;
        if let Some(dual) = dual {
            entry.dual = text(&dual)?;
        }
        self.output.count += 1;
        Ok(())
    }
}

unsafe fn release(entry: &mut Entry) {
    unsafe {
        free(entry.res.cast());
        free(entry.msl.cast());
        free(entry.dual.cast());
    }
}

// The non-throwing bridge borrows ctx synchronously. begin returns a name
// consumed before the next callback. plan lends a pointer into bindings
// until compile() returns and finish reads the usage flags. No C++ pointer
// to Rust data is retained across entries.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_msl_begin(
    ctx: *mut Translation,
    total: usize,
    name: *const u8,
    len: usize,
    model: u32,
) -> *const u8 {
    let ctx = unsafe { &mut *ctx };
    let name = unsafe { slice::from_raw_parts(name, len) };
    if let Err(error) = ctx.begin(total, name, model) {
        ctx.last_error = error;
        return ptr::null();
    }
    ctx.name.as_ptr()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_msl_workgroup(
    ctx: *mut Translation,
    special: bool,
    x: u32,
    y: u32,
    z: u32,
) -> bool {
    let ctx = unsafe { &mut *ctx };
    if special {
        ctx.last_error = b"compute local size uses specialization constants";
        return false;
    }
    if ![x, y, z].iter().all(|n| (1..=65535).contains(n)) {
        ctx.last_error = b"invalid compute workgroup size";
        return false;
    }
    let entry = unsafe { &mut *ctx.output.entries.add(ctx.output.count as usize) };
    entry.wg = [x as u16, y as u16, z as u16];
    true
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_msl_plan(
    ctx: *mut Translation,
    input: *const Input,
    count: usize,
    push: usize,
    layout: *mut Layout,
) -> bool {
    let ctx = unsafe { &mut *ctx };
    let input = if count == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(input, count) }
    };
    match plan(input, push, &mut ctx.bindings) {
        Ok(value) => {
            unsafe { layout.write(value) };
            true
        }
        Err(error) => {
            ctx.last_error = error;
            false
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_msl_finish(
    ctx: *mut Translation,
    layout: *const Layout,
    source: *const u8,
    len: usize,
) {
    let ctx = unsafe { &mut *ctx };
    let source = unsafe { slice::from_raw_parts(source, len) };
    if let Err(error) = ctx.finish(unsafe { &*layout }, source) {
        let entry = unsafe { &mut *ctx.output.entries.add(ctx.output.count as usize) };
        unsafe { release(entry) };
        ctx.last_error = error;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn vk_spirv_free(out: *mut Output) {
    let Some(out) = (unsafe { out.as_mut() }) else {
        return;
    };
    if !out.entries.is_null() {
        for i in 0..out.count {
            unsafe { release(&mut *out.entries.add(i as usize)) };
        }
        unsafe { free(out.entries.cast()) };
    }
    out.entries = ptr::null_mut();
    out.count = 0;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn vk_spirv_translate(
    code: *const c_void,
    size: usize,
    key: *const u8,
    out: *mut Output,
) -> i32 {
    if out.is_null() {
        return 0;
    }
    // vk_spirv_result, vk_spirv_entry are C records with nullable pointers
    // and integer fields. All zeroes is the empty representation.
    let mut ctx = Translation {
        key: [0; 16],
        output: unsafe { std::mem::zeroed() },
        last_error: b"SPIR-V module has no entry points",
        name: [0; 56],
        bindings: Vec::new(),
    };
    let mut exception = [0; 256];
    let error: &[u8] = if code.is_null()
        || key.is_null()
        || !size.is_multiple_of(4)
        || unsafe { CStr::from_ptr(key.cast()) }.to_bytes().len() != 16
    {
        b"invalid SPIR-V buffer or key"
    } else {
        unsafe { ptr::copy_nonoverlapping(key, ctx.key.as_mut_ptr(), 16) };
        let status = unsafe {
            feo_vk_cross(
                ptr::from_mut(&mut ctx).cast(),
                code.cast(),
                size / 4,
                exception.as_mut_ptr(),
            )
        };
        match status {
            1 if ctx.output.count > 0 => {
                unsafe { out.write(ctx.output) };
                return 1;
            }
            1 => ctx.last_error,
            0 => b"malformed SPIR-V module",
            -1 => OOM,
            _ => &exception,
        }
    };
    unsafe { vk_spirv_free(&mut ctx.output) };
    let n = error.len().min(255);
    ctx.output.error[..n].copy_from_slice(&error[..n]);
    unsafe { out.write(ctx.output) };
    0
}
