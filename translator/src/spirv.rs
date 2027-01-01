//! Emit the SPIR-V module from a single batch of Ryujinx instruction data.
//! The input is a version, ID bound, addressing and memory models, absolute
//! section ends, then sections. Instructions carry opcode, result type,
//! result ID, operand word count and operands. An absent type or ID is !0.
//!
//! Based on Spv.Generator, Copyright (c) Ryujinx Team and Contributors.
//! SPDX-License-Identifier: MIT. See the Ryujinx and Spv.Generator licenses.

// Native parity tests also compile this generator as a standalone cdylib.
#[path = "spv_hash.rs"]
mod spv_hash;

use std::{panic::catch_unwind, slice};

const MISSING: u32 = u32::MAX;
const SECTION_COUNT: usize = 4;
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
        let count = i.word_count();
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

// The managed builder records non-function instructions as they arrive.
// These are the logical layout groups of the pinned Spv.Generator grammar.
// OpMemoryModel is synthesized after the import group.
const IMPORT: usize = 0;
const ENTRY: usize = 1;
const MODE: usize = 2;
const DEBUG: usize = 3;
const ANNOTATION: usize = 4;
const DECLARATION: usize = 5;
const GROUPS: usize = DECLARATION + 1;

impl Instruction<'_> {
    fn group(&self) -> usize {
        match self.op {
            11 => IMPORT, // OpExtInstImport
            15 => ENTRY,  // OpEntryPoint
            16 => MODE,   // OpExecutionMode
            2..=8 | 317 | 330 => DEBUG,
            71..=75 | 332 | 5632 | 5633 => ANNOTATION,
            _ => DECLARATION,
        }
    }

    fn word_count(&self) -> usize {
        1 + usize::from(self.ty != MISSING) + usize::from(self.id != MISSING) + self.args.len()
    }
}

fn module(records: &[u32], out: &mut Output<'_>, bound: u32, memory: &[u32]) -> Result<()> {
    // Count once to find the final output ranges. Unlike functions this
    // prefix is small and interleaved. Neither pass copies operand lists.
    let mut remaining = records;
    let mut lengths = [0usize; GROUPS];
    let mut previous = 0;
    let mut ordered = true;
    let mut declarations = 0;
    while !remaining.is_empty() {
        let i = read(&mut remaining)?;
        let group = i.group();
        lengths[group] += i.word_count();
        if group == DECLARATION {
            if i.id == 0 || i.id >= bound {
                return Err(Error::Declaration);
            }
            ordered &= previous < i.id;
            previous = i.id;
            declarations += 1;
        }
    }

    let mut slots = [0; GROUPS];
    let mut total = 0;
    for (group, length) in lengths.into_iter().enumerate() {
        slots[group] = total;
        total += length;
        if group == IMPORT {
            total += 3;
        }
    }
    let data = out.reserve(total)?;
    Output(&mut data[lengths[IMPORT]..]).plain(OP_MEMORY_MODEL, memory)?;

    // IDs normally increase at insertion time. Only a caller rebinding IDs
    // after insertion needs the former generator's declaration sort.
    let mut pending = Vec::new();
    if !ordered {
        pending
            .try_reserve_exact(declarations)
            .map_err(|_| Error::Allocation)?;
    }
    let mut remaining = records;
    while !remaining.is_empty() {
        let i = read(&mut remaining)?;
        let group = i.group();
        if group == DECLARATION && !ordered {
            pending.push(i);
        } else {
            let at = slots[group];
            slots[group] += i.word_count();
            Output(&mut data[at..slots[group]]).emit(i)?;
        }
    }
    if !ordered {
        pending.sort_unstable_by_key(|i| i.id);
        let mut dst = Output(&mut data[slots[DECLARATION]..]);
        previous = 0;
        for i in pending {
            if i.id == previous {
                return Err(Error::Declaration);
            }
            previous = i.id;
            dst.emit(i)?;
        }
    }
    Ok(())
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
    let [caps, mut extensions, records, functions] = sections;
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
    module(records, &mut out, meta[1], &meta[2..4])?;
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
            &[
                21, MISSING, 1, 2, 32, 0, 28, MISSING, 3, 2, 1, 2, 43, 1, 2, 1, 4,
            ],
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

    // Independent model of the original managed lists, including IDs
    // reassigned after insertion. The synthetic argument payloads identify
    // each record so we can observe stability within each list.
    #[test]
    fn interleaved_module_records_follow_logical_layout() {
        let debug = [2, 3, 4, 5, 6, 7, 8, 317, 330];
        let annotations = [71, 72, 73, 74, 75, 332, 5632, 5633];
        for seed in 0..512u32 {
            let mut input = Vec::new();
            let mut imports = Vec::new();
            let mut entries = Vec::new();
            let mut modes = Vec::new();
            let mut names = Vec::new();
            let mut decorations = Vec::new();
            let mut declarations = Vec::new();
            let mut next = 1;
            for j in 0..(seed % 95) {
                let n = seed * 97 + j;
                let (op, dst) = match n % 7 {
                    0 => (11, &mut imports),
                    1 => (15, &mut entries),
                    2 => (16, &mut modes),
                    3 => (debug[n as usize % debug.len()], &mut names),
                    4 => (
                        annotations[n as usize % annotations.len()],
                        &mut decorations,
                    ),
                    _ => {
                        let id = if seed & 1 == 0 { next } else { 96 - next };
                        next += 1;
                        input.extend([43, 97, id, 1, n]);
                        declarations.push([0x4_002b, 97, id, n]);
                        continue;
                    }
                };
                let len = n % 4 + 1;
                input.extend([op, MISSING, MISSING, len]);
                input.extend(n..n + len);
                dst.push((len + 1) << 16 | op);
                dst.extend(n..n + len);
            }
            declarations.sort_by_key(|item| item[2]);
            let mut expected = imports;
            expected.extend([0x3_000e, 0, 1]);
            expected.extend(entries);
            expected.extend(modes);
            expected.extend(names);
            expected.extend(decorations);
            expected.extend(declarations.into_iter().flatten());
            let mut actual = vec![0; expected.len()];
            module(&input, &mut Output(&mut actual), 98, &[0, 1]).unwrap();
            assert_eq!(actual, expected, "seed {seed}");
        }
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
        let id = data[5] as usize + 12 + 2;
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
