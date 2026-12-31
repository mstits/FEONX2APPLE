//! Emit the SPIR-V module from a single batch of Ryujinx instruction data.
//! The input is a version, ID bound, addressing and memory models, absolute
//! section ends, then sections. Instructions carry opcode, result type,
//! result ID, operand word count and operands. An absent type or ID is !0.
//!
//! Based on Spv.Generator, Copyright (c) Ryujinx Team and Contributors.
//! SPDX-License-Identifier: MIT. See the Ryujinx and Spv.Generator licenses.

use std::{panic::catch_unwind, slice};

const MISSING: u32 = u32::MAX;
const SECTION_COUNT: usize = 12;
const META: usize = 4 + SECTION_COUNT;
const OP_EXTENSION: u32 = 10;
const OP_MEMORY_MODEL: u32 = 14;
const OP_CAPABILITY: u32 = 17;

#[derive(Debug, PartialEq)]
#[repr(i32)]
enum Error {
    Layout = 1,
    Record,
    WordCount,
    Output,
    Allocation,
    Declaration,
}
type Result<T> = std::result::Result<T, Error>;

fn take<'a>(words: &mut &'a [u32], n: usize) -> Result<&'a [u32]> {
    let (data, rest) = words.split_at_checked(n).ok_or(Error::Record)?;
    *words = rest;
    Ok(data)
}

struct Output<'a>(&'a mut [u32]);

impl Output<'_> {
    fn reserve(&mut self, n: usize) -> Result<&mut [u32]> {
        let (slot, rest) = std::mem::take(&mut self.0)
            .split_at_mut_checked(n)
            .ok_or(Error::Output)?;
        self.0 = rest;
        Ok(slot)
    }

    fn emit(&mut self, i: Instruction<'_>) -> Result<()> {
        let count = 1 + usize::from(i.ty != MISSING) + usize::from(i.id != MISSING) + i.args.len();
        if count > u16::MAX as usize || i.op > u16::MAX.into() {
            return Err(Error::WordCount);
        }
        let slot = self.reserve(count)?;
        slot[0] = (count as u32) << 16 | i.op;
        let mut at = 1;
        if i.ty != MISSING {
            slot[at] = i.ty;
            at += 1;
        }
        if i.id != MISSING {
            slot[at] = i.id;
            at += 1;
        }
        slot[at..].copy_from_slice(i.args);
        Ok(())
    }

    fn plain(&mut self, op: u32, args: &[u32]) -> Result<()> {
        self.emit(Instruction {
            op,
            ty: MISSING,
            id: MISSING,
            args,
        })
    }

    fn section(&mut self, mut records: &[u32]) -> Result<()> {
        while !records.is_empty() {
            self.emit(read(&mut records)?)?;
        }
        Ok(())
    }
}

struct Instruction<'a> {
    op: u32,
    ty: u32,
    id: u32,
    args: &'a [u32],
}

fn read<'a>(records: &mut &'a [u32]) -> Result<Instruction<'a>> {
    let h = take(records, 4)?;
    Ok(Instruction {
        op: h[0],
        ty: h[1],
        id: h[2],
        args: take(records, h[3] as usize)?,
    })
}

fn generate(batch: &[u32], output: &mut [u32]) -> Result<()> {
    let meta = batch.get(..META).ok_or(Error::Layout)?;
    let mut sections = [&[][..]; SECTION_COUNT];
    let mut start = META;
    for (s, &end) in sections.iter_mut().zip(&meta[4..]) {
        *s = batch.get(start..end as usize).ok_or(Error::Layout)?;
        start = end as usize;
    }
    if start != batch.len() || meta[1] == 0 {
        return Err(Error::Layout);
    }
    let [
        caps,
        mut extensions,
        imports,
        entries,
        modes,
        debug,
        annotations,
        types,
        globals,
        constants,
        declarations,
        functions,
    ] = sections;
    let mut out = Output(output);
    out.reserve(5)?
        .copy_from_slice(&[0x0723_0203, meta[0], 0, meta[1], 0]);
    for cap in caps {
        out.plain(OP_CAPABILITY, slice::from_ref(cap))?;
    }
    while !extensions.is_empty() {
        let count = take(&mut extensions, 1)?[0] as usize;
        let text = take(&mut extensions, count)?;
        if text.last().is_none_or(|w| w >> 24 != 0) {
            return Err(Error::Record);
        }
        out.plain(OP_EXTENSION, text)?;
    }
    out.section(imports)?;
    out.plain(OP_MEMORY_MODEL, &meta[2..4])?;
    for group in [entries, modes, debug, annotations] {
        out.section(group)?;
    }

    // Type, global and constant definitions may reference one another.
    // Emit in ID order, retaining borrowed operand ranges during the sort.
    let mut defs = Vec::new();
    defs.try_reserve_exact((types.len() + globals.len() + constants.len()) / 4)
        .map_err(|_| Error::Allocation)?;
    for mut group in [types, globals, constants] {
        while !group.is_empty() {
            let i = read(&mut group)?;
            if i.id == 0 || i.id >= meta[1] {
                return Err(Error::Declaration);
            }
            defs.push(i);
        }
    }
    defs.sort_unstable_by_key(|i| i.id);
    let mut previous = 0;
    for i in defs {
        if i.id == previous {
            return Err(Error::Declaration);
        }
        previous = i.id;
        out.emit(i)?;
    }
    out.section(declarations)?;
    out.section(functions)?;
    if !out.0.is_empty() {
        return Err(Error::Output);
    }
    Ok(())
}

/// Serialize an instruction batch to an exactly sized managed byte array.
/// The return value is zero on success. Discard the output on any error.
///
/// # Safety
/// Both pointers must refer to disjoint, pinned and aligned arrays, each
/// containing at least the given number of initialized 32-bit words. The
/// output must be exclusively writable for the lifetime of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_spirv_generate(
    batch: *const u32,
    words: u32,
    output: *mut u32,
    capacity: u32,
) -> i32 {
    if cfg!(target_endian = "big")
        || batch.is_null()
        || !batch.is_aligned()
        || output.is_null()
        || !output.is_aligned()
        || words > i32::MAX as u32 / 4
        || capacity > i32::MAX as u32 / 4
    {
        return Error::Layout as i32;
    }
    // SAFETY: caller pins separate arrays until this call returns.
    let (batch, output) = unsafe {
        (
            slice::from_raw_parts(batch, words as usize),
            slice::from_raw_parts_mut(output, capacity as usize),
        )
    };
    match catch_unwind(std::panic::AssertUnwindSafe(|| generate(batch, output))) {
        Ok(Ok(())) => 0,
        Ok(Err(err)) => err as i32,
        Err(_) => -1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Two interleaved declaration groups plus a resultless function body.
    fn batch() -> Vec<u32> {
        let mut data = vec![0x1_0300, 5, 0, 1];
        data.resize(META, 0);
        let sections: [&[u32]; SECTION_COUNT] = [
            &[1],
            &[1, 0x0063_6261],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[21, MISSING, 1, 2, 32, 0, 28, MISSING, 3, 2, 1, 2],
            &[],
            &[43, 1, 2, 1, 4],
            &[],
            &[253, MISSING, MISSING, 0],
        ];
        for (index, group) in sections.into_iter().enumerate() {
            data.extend_from_slice(group);
            data[4 + index] = data.len() as u32;
        }
        data
    }

    #[test]
    fn result_type_and_declaration_order() {
        let mut words = [0; 25];
        generate(&batch(), &mut words).unwrap();
        assert_eq!(
            words,
            [
                0x0723_0203,
                0x1_0300,
                0,
                5,
                0,
                0x2_0011,
                1,
                0x2_000a,
                0x0063_6261,
                0x3_000e,
                0,
                1,
                0x4_0015,
                1,
                32,
                0,
                0x4_002b,
                1,
                2,
                4,
                0x4_001c,
                3,
                1,
                2,
                0x1_00fd,
            ]
        );
    }

    #[test]
    fn malformed_lengths_and_declarations_are_rejected() {
        let mut words = [0; 25];
        let mut data = batch();
        for n in 0..data.len() {
            assert!(generate(&data[..n], &mut words).is_err());
        }
        for n in 0..words.len() {
            assert_eq!(generate(&data, &mut words[..n]), Err(Error::Output));
        }
        for i in 0..256 {
            let original = *data.last().unwrap();
            *data.last_mut().unwrap() = u32::MAX - i;
            assert_eq!(generate(&data, &mut words), Err(Error::Record));
            *data.last_mut().unwrap() = original;
        }
        let id = data[4 + 8] as usize + 2;
        data[id] = 1;
        assert_eq!(generate(&data, &mut words), Err(Error::Declaration));
        data[id] = 0;
        assert_eq!(generate(&data, &mut words), Err(Error::Declaration));
        data[5] = u32::MAX;
        assert_eq!(generate(&data, &mut words), Err(Error::Layout));
    }

    #[test]
    fn instruction_too_long_for_word_count() {
        let mut data = batch();
        *data.last_mut().unwrap() = u16::MAX.into();
        data.resize(data.len() + usize::from(u16::MAX), 0);
        data[META - 1] = data.len() as u32;
        assert_eq!(generate(&data, &mut [0; 25]), Err(Error::WordCount));
    }
}
