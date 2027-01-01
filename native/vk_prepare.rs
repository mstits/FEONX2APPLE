// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Prepare the Vulkan fallback module before handing it to SPIRV-Cross.
//! Keep the original instruction stream intact except for missing array
//! strides and function names that can collide with the Metal library.
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet, TryReserveError},
    ops::Range,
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

#[derive(Debug)]
pub(super) enum Error {
    Malformed,
    Allocation,
}
impl From<TryReserveError> for Error {
    fn from(_: TryReserveError) -> Self {
        Self::Allocation
    }
}

// The compiler's pointer/count constructor makes its own private copy.
// Unchanged aligned input can therefore remain borrowed through translation.
pub(super) fn prepare(bytes: &[u8]) -> Result<Cow<'_, [u32]>, Error> {
    prepare_with(bytes, Vec::try_reserve_exact)
}

// Keep reservation fallible and independently testable, even for a module
// whose final size changes after stripping names or adding decorations.
pub(super) fn prepare_with(
    bytes: &[u8],
    reserve: impl FnOnce(&mut Vec<u32>, usize) -> Result<(), TryReserveError>,
) -> Result<Cow<'_, [u32]>, Error> {
    if bytes.len() < 24 || !bytes.len().is_multiple_of(4) {
        return Err(Error::Malformed);
    }
    // SAFETY: every bit pattern is valid for u32. An unaligned caller
    // needs an aligned buffer for the compiler as well as for this pass.
    let input = match unsafe { bytes.align_to::<u32>() } {
        ([], words, []) => Cow::Borrowed(words),
        _ => {
            let mut words = Vec::new();
            words.try_reserve_exact(bytes.len() / 4)?;
            words.extend(
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .copied()
                    .map(u32::from_ne_bytes),
            );
            Cow::Owned(words)
        }
    };
    let raw = &*input;
    if raw[0] != MAGIC || raw[4] != 0 {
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
    if extra.is_empty() && names.is_empty() {
        return Ok(input);
    }
    let removed: usize = names.iter().map(Range::len).sum();
    let count = (raw.len() - removed)
        .checked_add(extra.len())
        .filter(|&n| n <= isize::MAX as usize / size_of::<u32>())
        .ok_or(Error::Allocation)?;
    let mut words = Vec::new();
    reserve(&mut words, count)?;

    // Copy each run between edits once. A stride insertion always falls
    // on an instruction boundary outside an OpName.
    let mut start = 0;
    for skip in names
        .into_iter()
        .chain(std::iter::once(raw.len()..raw.len()))
    {
        if start < insert_at && insert_at <= skip.start {
            words.extend_from_slice(&raw[start..insert_at]);
            words.extend_from_slice(&extra);
            start = insert_at;
        }
        words.extend_from_slice(&raw[start..skip.start]);
        start = skip.end;
    }
    debug_assert_eq!(words.len(), count);
    Ok(Cow::Owned(words))
}
