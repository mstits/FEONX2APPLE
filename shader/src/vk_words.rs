//! Normalize Vulkan modules for SPIRV-Cross before Metal translation.
//! Follows nxnative's vk_shaders.py. One byte-buffer call per shader.
//! No shader IDs are used as allocation sizes or unchecked offsets.
use std::collections::{HashMap, HashSet};

const STRIDES: u8 = 1;
const NAMES: u8 = 2;
const INPUTS: u8 = 4;
const MAGIC: u32 = 0x0723_0203;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
enum Error {
    Truncated = -1,
    ZeroLength = -2,
    PointerUse = -3,
    Overflow = -4,
}

type Result<T> = std::result::Result<T, Error>;

// Use unaligned byte slices for embedded records. Only records that reach
// actual translation need a native word buffer.
pub(crate) fn complete(bytes: &[u8]) -> bool {
    if bytes.len() < 24
        || !bytes.len().is_multiple_of(4)
        || bytes[..4] != MAGIC.to_le_bytes()
        || bytes[16..20] != [0; 4]
    {
        return false;
    }
    let mut at = 20;
    while at < bytes.len() {
        let len = u16::from_le_bytes([bytes[at + 2], bytes[at + 3]]) as usize;
        if len == 0 {
            return false;
        }
        at += len * 4;
    }
    at == bytes.len()
}

fn instructions(words: &[u32]) -> impl Iterator<Item = Result<&[u32]>> {
    let mut tail = words.get(5..).unwrap_or_default();
    std::iter::from_fn(move || {
        let count = (*tail.first()? >> 16) as usize;
        let remaining = std::mem::take(&mut tail);
        if count == 0 {
            return Some(Err(Error::ZeroLength));
        }
        let Some((ins, rest)) = remaining.split_at_checked(count) else {
            return Some(Err(Error::Truncated));
        };
        tail = rest;
        Some(Ok(ins))
    })
}

fn normalize(words: &[u32], flags: u8) -> Result<Option<Vec<u32>>> {
    let mut arrays = HashSet::new();
    let mut decorated = HashSet::new();
    let mut structs = HashMap::new();
    let mut members = Vec::new();
    let mut functions = HashSet::new();
    let mut debug_names = Vec::new();
    let mut insert_at = 0;
    let mut offset = 5;
    for ins in instructions(words) {
        let ins = ins?;
        let args = &ins[1..];
        match (ins[0] as u16, args) {
            (54, [_, id, ..]) if flags & NAMES != 0 => {
                functions.insert(*id);
            }
            (5, [id, ..]) if flags & NAMES != 0 => debug_names.push((*id, offset, ins.len())),
            (71, [id, 6, _, ..]) if flags & STRIDES != 0 => {
                decorated.insert(*id);
            }
            (72, [id, index, 6, stride, ..]) if flags & STRIDES != 0 => {
                members.push((*id, *index, *stride));
                insert_at = offset + ins.len();
            }
            (28..=30, []) if flags & STRIDES != 0 => return Err(Error::Truncated),
            (28 | 29, [id, ..]) if flags & STRIDES != 0 => {
                arrays.insert(*id);
            }
            (30, [id, fields @ ..]) if flags & STRIDES != 0 => {
                structs.insert(*id, fields);
            }
            _ => {}
        }
        offset += ins.len();
    }

    // First declaration wins. Emit in member order after the last member
    // stride, even if its own array already had a stride.
    let mut strides = Vec::new();
    for (id, index, stride) in members {
        if let Some(&array) = structs
            .get(&id)
            .and_then(|fields| fields.get(index as usize))
            && arrays.contains(&array)
            && decorated.insert(array)
        {
            strides.extend_from_slice(&[(4 << 16) | 71, array, 6, stride]);
        }
    }
    debug_names.retain(|(id, _, _)| functions.contains(id));
    if strides.is_empty() && debug_names.is_empty() {
        return Ok(None);
    }

    // Copy contiguous spans between edits. A debug name can lie on either
    // side of the insertion, including immediately at that boundary.
    let mut out = Vec::with_capacity(words.len() + strides.len());
    let mut start = 0;
    for (_, pos, len) in debug_names.into_iter().chain([(0, words.len(), 0)]) {
        if !strides.is_empty() && insert_at <= pos {
            out.extend_from_slice(&words[start..insert_at]);
            out.append(&mut strides);
            start = insert_at;
        }
        out.extend_from_slice(&words[start..pos]);
        start = pos + len;
    }
    Ok(Some(out))
}

fn fresh(bound: &mut u32) -> Result<u32> {
    let id = *bound;
    *bound = id.checked_add(1).ok_or(Error::Overflow)?;
    Ok(id)
}

fn unsigned_inputs(words: &[u32]) -> Result<Option<Vec<u32>>> {
    let mut names = HashSet::new();
    let mut locations = HashSet::new();
    let mut interface = HashSet::new();
    let mut variables = HashMap::new();
    let mut ints = Vec::new();
    let mut pointers = Vec::new();
    let mut model = None;
    for ins in instructions(words) {
        let ins = ins?;
        match (ins[0] as u16, &ins[1..]) {
            (5, [] | [_]) | (15 | 21 | 32 | 59 | 61, [] | [_] | [_, _]) => {
                return Err(Error::Truncated);
            }
            (5, [id, text @ ..]) if text.len() >= 3 => {
                // Both affected names occupy three little-endian words.
                let mut bytes = [0; 12];
                for (dst, src) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(text) {
                    dst.copy_from_slice(&src.to_le_bytes());
                }
                if matches!(
                    bytes.split(|&b| b == 0).next(),
                    Some(b"a_indices" | b"a_texcoord4")
                ) {
                    names.insert(*id);
                }
            }
            (15, [entry_model, _, rest @ ..]) => {
                // Validate every name before deciding whether to transform.
                // Only a single vertex entry can use the special input layout.
                model = Some(model.is_none() && *entry_model == 0);
                let end = rest
                    .iter()
                    .position(|w| w.to_le_bytes().contains(&0))
                    .ok_or(Error::Truncated)?;
                interface.extend(rest[end + 1..].iter().copied());
            }
            (21, [id, 32, signed]) => ints.push((*id, *signed)),
            (32, [id, 1, ty]) => pointers.push((*id, *ty)),
            (59, [ty, id, 1, ..]) => {
                variables.insert(*id, *ty);
            }
            (71, [id, 30, _, ..]) => {
                locations.insert(*id);
            }
            _ => {}
        }
    }
    if model != Some(true) {
        return Ok(None);
    }
    let mut targets = names;
    targets.retain(|v| {
        interface.contains(v)
            && locations.contains(v)
            && variables.get(v).is_some_and(|id| {
                pointers
                    .iter()
                    .any(|(p, t)| p == id && ints.contains(&(*t, 1)))
            })
    });
    if targets.is_empty() {
        return Ok(None);
    }
    // The unsigned interface contract only supports direct loads. Reject
    // unfamiliar uses before changing any type, even for an unread input.
    let mut in_function = false;
    let mut read = HashSet::new();
    for ins in instructions(words) {
        let ins = ins?;
        let op = ins[0] as u16;
        in_function |= op == 54;
        if matches!(op, 8 | 317) {
            continue;
        }
        if op == 61
            && let Some(id) = ins.get(3)
            && targets.contains(id)
        {
            read.insert(*id);
        } else if in_function && ins[1..].iter().any(|id| targets.contains(id)) {
            return Err(Error::PointerUse);
        }
    }
    if read.is_empty() {
        return Ok(None);
    }

    let mut bound = words[3];
    let uint = match ints.iter().find(|(_, s)| *s == 0) {
        Some(&(id, _)) => id,
        None => fresh(&mut bound)?,
    };
    let pointer = match pointers.iter().find(|(_, t)| *t == uint) {
        Some(&(id, _)) => id,
        None => fresh(&mut bound)?,
    };
    let mut out = Vec::with_capacity(words.len() + 12);
    out.extend_from_slice(&words[..5]);
    let mut inserted = false;
    for ins in instructions(words) {
        let ins = ins?;
        let op = ins[0] as u16;
        if op == 21 && !inserted {
            out.extend_from_slice(&[
                (4 << 16) | 21,
                uint,
                32,
                0,
                (4 << 16) | 32,
                pointer,
                1,
                uint,
            ]);
            inserted = true;
        }
        match (op, &ins[1..]) {
            (21 | 32, [id, ..]) if *id == uint || *id == pointer => {}
            (59, [_, id, ..]) if read.contains(id) => {
                out.extend_from_slice(&[ins[0], pointer]);
                out.extend_from_slice(&ins[2..]);
            }
            (61, [ty, id, var, ..]) if read.contains(var) => {
                let temp = fresh(&mut bound)?;
                out.extend_from_slice(&[ins[0], uint, temp]);
                out.extend_from_slice(&ins[3..]);
                out.extend_from_slice(&[(4 << 16) | 124, *ty, *id, temp]);
            }
            _ => out.extend_from_slice(ins),
        }
    }
    out[3] = bound;
    Ok(Some(out))
}

fn prepare(bytes: &[u8], flags: u8) -> Result<Option<Vec<u32>>> {
    if bytes.len() < 20 || !bytes.len().is_multiple_of(4) {
        return Err(Error::Truncated);
    }
    let words: Vec<u32> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(u32::from_le_bytes)
        .collect();
    let changed = normalize(&words, flags)?;
    if flags & INPUTS != 0
        && let Some(out) = unsigned_inputs(changed.as_deref().unwrap_or(&words))?
    {
        return Ok(Some(out));
    }
    Ok(changed)
}

/// # Safety
/// The input must be immutable and readable for len bytes during the call.
/// For nonzero flags, out and count must be distinct writable locations.
/// A return of 1 with nonzero flags publishes a buffer the caller must
/// release once with feo_vk_words_free. Zero leaves the input unchanged.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_vk_words(
    data: *const u8,
    len: usize,
    flags: u8,
    out: *mut *mut u32,
    count: *mut usize,
) -> i32 {
    if data.is_null() || len > isize::MAX as usize || flags > 7 {
        return Error::Truncated as i32;
    }
    let bytes = unsafe { std::slice::from_raw_parts(data, len) };
    if flags == 0 {
        return i32::from(complete(bytes));
    }
    if out.is_null() || count.is_null() {
        return Error::Truncated as i32;
    }
    match std::panic::catch_unwind(|| prepare(bytes, flags)) {
        Ok(Ok(None)) => 0,
        Ok(Ok(Some(words))) => {
            unsafe {
                count.write(words.len());
                out.write(Box::into_raw(words.into_boxed_slice()).cast());
            }
            1
        }
        Ok(Err(e)) => e as i32,
        Err(_) => Error::Truncated as i32,
    }
}

/// # Safety
/// Use only a pointer and count returned together by feo_vk_words or feo_vk_mesh,
/// once, after all reads are complete.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_vk_words_free(out: *mut u32, count: usize) {
    if !out.is_null() {
        unsafe {
            drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(
                out, count,
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|word| word.to_le_bytes()).collect()
    }

    #[test]
    fn frame_and_validate_embedded_records() {
        let mut words = vec![MAGIC, 0x10000, 0, 256, 0];
        for n in 1..=256 {
            words.push((n << 16) | 17);
            words.resize(words.len() + n as usize - 1, n);
            let mut record = vec![0; n as usize % 4];
            let base = record.len();
            record.extend_from_slice(&bytes(&words));
            let data = &record[base..];
            assert!(complete(data));
            assert!(!complete(&data[..data.len() - 1]));
            assert!(!complete(&data[..data.len() - 2]));
            if n > 1 {
                let cut = &data[..data.len() - 4];
                assert!(!complete(cut));
                assert_eq!(prepare(cut, 7), Err(Error::Truncated));
            }
        }
    }

    #[test]
    fn edit_order_and_existing_array_stride() {
        let words = [
            MAGIC,
            0x10000,
            0,
            123,
            0,
            3 << 16 | 5,
            30,
            88,
            5 << 16 | 72,
            10,
            0,
            6,
            16,
            5 << 16 | 72,
            10,
            0,
            6,
            32,
            5 << 16 | 72,
            10,
            1,
            6,
            48,
            3 << 16 | 5,
            31,
            88,
            4 << 16 | 71,
            12,
            6,
            64,
            3 << 16 | 29,
            11,
            1,
            3 << 16 | 29,
            12,
            1,
            4 << 16 | 30,
            10,
            11,
            12,
            5 << 16 | 54,
            1,
            30,
            0,
            99,
            5 << 16 | 54,
            1,
            31,
            0,
            99,
        ];
        let expected = [
            &words[..5],
            &words[8..23],
            &[4 << 16 | 71, 11, 6, 16],
            &words[26..],
        ]
        .concat();
        let repaired = prepare(&bytes(&words), 3).unwrap().unwrap();
        assert_eq!(repaired, expected);
        assert_eq!(prepare(&bytes(&repaired), 3), Ok(None));
    }

    #[test]
    fn rejects_incomplete_operands_even_when_skipping_a_stage() {
        let header = [MAGIC, 0x10000, 0, 10, 0];
        for op in [5, 15, 21, 28, 29, 30, 32, 59, 61] {
            let input = [&header[..], &[1 << 16 | op]].concat();
            assert_eq!(prepare(&bytes(&input), 7), Err(Error::Truncated));
        }
        for prefix in [&[][..], &[4 << 16 | 15, 0, 1, 0], &[4 << 16 | 15, 4, 1, 0]] {
            let input = [&header[..], prefix, &[4 << 16 | 15, 4, 1, u32::MAX]].concat();
            assert_eq!(prepare(&bytes(&input), 7), Err(Error::Truncated));
        }
    }

    #[test]
    fn material_rejects_exhausted_ids_and_invalid_uses() {
        let mut words = vec![
            MAGIC,
            0x10000,
            0,
            u32::MAX,
            0,
            5 << 16 | 15,
            0,
            10,
            0,
            7,
            5 << 16 | 5,
            7,
            u32::from_le_bytes(*b"a_in"),
            u32::from_le_bytes(*b"dice"),
            115,
            4 << 16 | 71,
            7,
            30,
            0,
            4 << 16 | 21,
            1,
            32,
            1,
            4 << 16 | 32,
            2,
            1,
            1,
            4 << 16 | 59,
            2,
            7,
            1,
            5 << 16 | 54,
            1,
            10,
            0,
            9,
            4 << 16 | 61,
            1,
            6,
            7,
        ];
        assert_eq!(prepare(&bytes(&words), 7), Err(Error::Overflow));
        words[3] = 12;
        let changed = prepare(&bytes(&words), 7).unwrap().unwrap();
        assert_eq!(changed[3], 15);
        assert!(changed.ends_with(&[4 << 16 | 61, 12, 14, 7, 4 << 16 | 124, 1, 6, 14]));
        words.extend_from_slice(&[4 << 16 | 83, 1, 2, 7]);
        assert_eq!(prepare(&bytes(&words), 7), Err(Error::PointerUse));
    }
}
