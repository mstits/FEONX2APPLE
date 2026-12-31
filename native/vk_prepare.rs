// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Prepare the Vulkan fallback module before handing it to SPIRV-Cross.
//! Keep the original instruction stream intact except for missing array
//! strides and function names that can collide with the Metal library.
use std::{
    collections::{HashMap, HashSet, TryReserveError},
    ffi::c_void,
    ops::Range,
    slice,
};

const MAGIC: u32 = 0x0723_0203;
const NAME: u32 = 5;
const TYPE_ARRAY: u32 = 28;
const TYPE_RUNTIME_ARRAY: u32 = 29;
const TYPE_STRUCT: u32 = 30;
const FUNCTION: u32 = 54;
const DECORATE: u32 = 71;
const MEMBER_DECORATE: u32 = 72;
const ARRAY_STRIDE: u32 = 6;

enum Error {
    Malformed,
    Allocation,
}
impl From<TryReserveError> for Error {
    fn from(_: TryReserveError) -> Self {
        Self::Allocation
    }
}

fn prepare<'a>(
    raw: &[u32],
    allocate: impl FnOnce(usize) -> Result<&'a mut [u32], Error>,
) -> Result<(), Error> {
    if raw.len() < 6 || raw[0] != MAGIC || raw[4] != 0 {
        return Err(Error::Malformed);
    }

    // IDs and the module's ID bound come from the caller. Allocate only
    // for records actually present and borrow the struct member lists.
    let mut arrays = HashSet::new();
    let mut decorated = HashSet::new();
    let mut members = HashMap::new();
    let mut strides = Vec::new();
    let mut insert_at = 0;
    let mut names = Vec::new();
    let mut functions = HashSet::new();
    let mut pos = 5;
    while pos < raw.len() {
        let len = (raw[pos] >> 16) as usize;
        if len == 0 || len > raw.len() - pos {
            return Err(Error::Malformed);
        }
        let end = pos + len;
        let args = &raw[pos + 1..end];
        match (raw[pos] & 0xffff, args) {
            (DECORATE, &[id, ARRAY_STRIDE, _, ..]) => {
                decorated.try_reserve(1)?;
                decorated.insert(id);
            }
            (MEMBER_DECORATE, &[id, member, ARRAY_STRIDE, stride, ..]) => {
                strides.try_reserve(1)?;
                strides.push((id, member, stride));
                insert_at = end;
            }
            (TYPE_ARRAY | TYPE_RUNTIME_ARRAY, &[id, ..]) => {
                arrays.try_reserve(1)?;
                arrays.insert(id);
            }
            (TYPE_STRUCT, &[id, ref fields @ ..]) => {
                members.try_reserve(1)?;
                members.insert(id, fields);
            }
            (FUNCTION, &[_, id, ..]) => {
                functions.try_reserve(1)?;
                functions.insert(id);
            }
            (NAME, &[_, ..]) => {
                names.try_reserve(1)?;
                names.push(pos..end);
            }
            _ => {}
        }
        pos = end;
    }

    // The first member stride wins, even if several structs share an
    // array type. Explicit decorations anywhere in the module win over all.
    let mut extra = Vec::new();
    for (id, index, stride) in strides {
        if let Some(&ty) = members
            .get(&id)
            .and_then(|fields| fields.get(index as usize))
            && arrays.remove(&ty)
            && !decorated.contains(&ty)
        {
            extra.try_reserve(4)?;
            extra.extend_from_slice(&[(4 << 16) | DECORATE, ty, ARRAY_STRIDE, stride]);
        }
    }

    names.retain(|name| functions.contains(&raw[name.start + 1]));
    let removed: usize = names.iter().map(Range::len).sum();
    let count = (raw.len() - removed)
        .checked_add(extra.len())
        .filter(|&n| n <= isize::MAX as usize / size_of::<u32>())
        .ok_or(Error::Allocation)?;
    let words = allocate(count)?;

    // Copy the runs between edits straight into the C++ vector. A stride
    // insertion always falls on an instruction boundary outside an OpName.
    let mut written = 0;
    let mut append = |part: &[u32]| {
        words[written..written + part.len()].copy_from_slice(part);
        written += part.len();
    };
    let mut start = 0;
    for skip in names
        .into_iter()
        .chain(std::iter::once(raw.len()..raw.len()))
    {
        if start < insert_at && insert_at <= skip.start {
            append(&raw[start..insert_at]);
            append(&extra);
            start = insert_at;
        }
        append(&raw[start..skip.start]);
        start = skip.end;
    }
    debug_assert_eq!(written, count);
    Ok(())
}

type Resize = unsafe extern "C" fn(*mut c_void, usize) -> *mut u32;

// The bridge passes readable code for the duration of this call and an
// independent vector. Its noexcept callback returns initialized writable
// storage for exactly count words, or null on failure.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_prepare(
    raw: *const u32,
    count: usize,
    vector: *mut c_void,
    resize: Resize,
) -> i32 {
    if raw.is_null() || count < 6 || count > isize::MAX as usize / size_of::<u32>() {
        return 0;
    }
    let mut aligned = Vec::new();
    let input = if raw.is_aligned() {
        unsafe { slice::from_raw_parts(raw, count) }
    } else {
        // The public translator takes a byte buffer.
        if aligned.try_reserve_exact(count).is_err() {
            return -1;
        }
        let words = unsafe { slice::from_raw_parts(raw.cast::<[u8; 4]>(), count) };
        aligned.extend(words.iter().copied().map(u32::from_ne_bytes));
        &aligned
    };
    match prepare(input, |n| {
        let ptr = unsafe { resize(vector, n) };
        if ptr.is_null() {
            Err(Error::Allocation)
        } else {
            Ok(unsafe { slice::from_raw_parts_mut(ptr, n) })
        }
    }) {
        Ok(()) => 1,
        Err(Error::Malformed) => 0,
        Err(Error::Allocation) => -1,
    }
}
