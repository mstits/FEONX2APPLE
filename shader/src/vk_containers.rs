// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Locate complete Vulkan modules in bgfx and The Forge shader containers.
//! Offsets are byte positions in the original input, including unaligned starts.
use crate::vk_words::complete;
use std::{ptr, slice};

type Span = [usize; 2];

fn bgfx(data: &[u8]) -> Vec<Span> {
    let mut modules = Vec::new();
    // A header can occur anywhere, including inside another matched record.
    // Advance by candidate signature, never by an untrusted record length.
    for (at, tag) in data.windows(4).enumerate() {
        let (hash_bytes, uniform_bytes) = match tag {
            [b'V' | b'F', b'S', b'H', 5] | [b'C', b'S', b'H', 3] => (4, 7),
            [b'V' | b'F', b'S', b'H', 6] => (8, 7),
            [b'V' | b'F', b'S', b'H', 8] => (8, 9),
            _ => continue,
        };
        let mut pos = at + 4 + hash_bytes;
        let Some(&count) = data.get(pos..).and_then(<[u8]>::first_chunk) else {
            break;
        };
        pos += 2;
        for _ in 0..u16::from_le_bytes(count) {
            let Some(&name_len) = data.get(pos) else {
                break;
            };
            pos += uniform_bytes + usize::from(name_len);
        }
        let Some(&size) = data.get(pos..).and_then(<[u8]>::first_chunk) else {
            continue;
        };
        let size = u32::from_le_bytes(size) as usize;
        let start = pos + 4;
        if data[start..].get(..size).is_some_and(complete) {
            modules.push([start, size]);
        }
    }
    modules
}

fn fsl_table(data: &[u8], header: usize, count: usize) -> Option<Vec<Span>> {
    let entries = data.get(header..)?.as_chunks::<24>().0.get(..count)?;
    let mut end = header + 24 * count;
    let mut modules = Vec::new();
    for entry in entries {
        let fields = entry.as_chunks::<8>().0;
        let start = usize::try_from(u64::from_le_bytes(fields[1])).ok()?;
        let size = usize::try_from(u64::from_le_bytes(fields[2])).ok()?;
        // One overlapping or truncated record invalidates the entire table,
        // even when some earlier entries contained valid modules.
        if start < end {
            return None;
        }
        end = start.checked_add(size)?;
        if complete(data.get(start..end)?) {
            modules.push([start, size]);
        }
    }
    (!modules.is_empty()).then_some(modules)
}

fn fsl(data: &[u8]) -> Vec<Span> {
    if data.len() < 36 || !data.starts_with(b"@FSL") {
        return Vec::new();
    }
    let count = u32::from_le_bytes(data.as_chunks::<4>().0[1]) as usize;
    // Prefer The Forge 1.54+ and retry 1.53 if no usable shader was found.
    [36, 12]
        .into_iter()
        .find_map(|header| fsl_table(data, header, count))
        .unwrap_or_default()
}

/// Return a count of (offset, size) pairs. Empty or unsupported inputs return
/// zero and a null pointer. The input buffer is borrowed only during the call.
///
/// # Safety
/// The caller provides len readable bytes and an independent writable pointer
/// slot. Free a nonempty result with feo_vk_modules_free and the returned count.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_vk_modules(
    input: *const u8,
    len: usize,
    kind: u8,
    out: *mut *mut Span,
) -> usize {
    if out.is_null() {
        return 0;
    }
    unsafe { out.write(ptr::null_mut()) };
    if input.is_null() || len > isize::MAX as usize {
        return 0;
    }
    let data = unsafe { slice::from_raw_parts(input, len) };
    let modules = match kind {
        0 => bgfx(data),
        1 => fsl(data),
        _ => return 0,
    };
    let count = modules.len();
    if count != 0 {
        unsafe { out.write(Box::into_raw(modules.into_boxed_slice()).cast()) };
    }
    count
}

/// # Safety
/// Both arguments must come from one call to feo_vk_modules. Release once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_vk_modules_free(spans: *mut Span, count: usize) {
    if !spans.is_null() {
        unsafe { drop(Box::from_raw(ptr::slice_from_raw_parts_mut(spans, count))) }
    }
}
