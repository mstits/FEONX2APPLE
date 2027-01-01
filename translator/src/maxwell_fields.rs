// SPDX-License-Identifier: MIT
//! Decode the pinned Maxwell instruction fields into 16-byte emitter views.
//! Adapted from Ryujinx.Graphics.Shader/Decoders/{InstDecoders,InstTable}.cs.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

use std::mem::MaybeUninit;

const SLOTS: usize = 1 << 14;
const ROWS: usize = 295; // Invalid plus the instruction declarations.
const PHYSICAL: u32 = 1 << 31;

struct Decoder<'a> {
    code: &'a [u8],
    start: u64,
    slots: &'a [u16; SLOTS],
    plan: &'a [u32],
}

impl Decoder<'_> {
    // Each extraction describes a contiguous piece of a field. Combining
    // pieces also handles split immediates, selector bits and format enums.
    fn fields(&self, pc: u64) -> Option<[u64; 2]> {
        let data = self.code.get(self.start.wrapping_add(pc) as usize..)?;
        let raw = u64::from_le_bytes(*data.first_chunk()?);
        let row = self.slots[(raw >> 50) as usize] as usize;
        if row >= ROWS {
            return None;
        }
        let begin = *self.plan.get(row)? as usize;
        let end = *self.plan.get(row + 1)? as usize;
        let mut out = 0_u128;
        for &piece in self.plan.get(begin..end)? {
            let source = piece & 63;
            let width = ((piece >> 6) & 31) + 1;
            let dest = (piece >> 11) & 127;
            let value = if piece & PHYSICAL != 0 {
                // ALD / AST with zero byte offset, !P and a register index.
                u64::from((raw >> 20) & 0xfff == 0 && (raw >> 8) as u8 != 255)
            } else {
                (raw >> source) & ((1_u64 << width) - 1)
            };
            out |= (value as u128) << dest;
        }
        // Reuse the lookup for managed delegate selection. The field plan
        // occupies the first 14 bytes, leaving a u16 for the exact row.
        Some([
            out as u64,
            ((out >> 64) as u64 & 0xffff_ffff_ffff) | ((row as u64) << 48),
        ])
    }

    // decode_cfg writes split fragments in scan order. Consume that exact
    // sequence, including repeated PCs across functions, without decoding
    // unused code or allocating an array indexed by the highest address.
    fn batch(&self, graph: &[u64], output: &mut [MaybeUninit<[u64; 2]>]) -> Option<i32> {
        let mut graph = Graph(graph);
        graph.pop()?; // C1 extent
        let notes = graph.pop()?;
        graph.skip(notes.checked_mul(2)?)?;
        let functions = graph.pop()?;
        graph.skip(functions)?;
        let mut written = 0_usize;
        for _ in 0..functions {
            graph.list()?; // callers
            let blocks = graph.list()?; // sorted addresses
            for _ in 0..blocks {
                graph.skip(2)?; // block ID and end
                let mut pc = graph.pop()? as u64;
                let count = graph.pop()?;
                let end = written.checked_add(count)?;
                if let Some(out) = output.get_mut(written..end) {
                    for item in out {
                        if pc & 31 == 0 {
                            pc = pc.wrapping_add(8);
                        }
                        item.write(self.fields(pc)?);
                        pc = pc.wrapping_add(8);
                    }
                }
                written = end;
                graph.list()?; // predecessors
                graph.list()?; // successors
            }
            let links = graph.pop()?;
            graph.skip(links.checked_mul(2)?)?;
        }
        if !graph.0.is_empty() {
            return None;
        }
        i32::try_from(written).ok()
    }
}

struct Graph<'a>(&'a [u64]);

impl Graph<'_> {
    fn pop(&mut self) -> Option<usize> {
        let (&value, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(value as usize)
    }

    fn skip(&mut self, count: usize) -> Option<()> {
        self.0 = self.0.get(count..)?;
        Some(())
    }

    fn list(&mut self) -> Option<usize> {
        let count = self.pop()?;
        self.skip(count)?;
        Some(count)
    }
}

unsafe fn input<'a, T>(p: *const T, len: i32) -> Option<&'a [T]> {
    if len == 0 {
        return Some(&[]);
    }
    if p.is_null() || !p.is_aligned() || len < 0 {
        return None;
    }
    // SAFETY: The nonempty input is pinned by the caller. All elements
    // are at most eight bytes, so positive i32 lengths fit on arm64.
    Some(unsafe { std::slice::from_raw_parts(p, len as usize) })
}

/// Return the required record count or -1 for an invalid batch. A short
/// output may contain a prefix and must be discarded before retrying.
///
/// # Safety
/// The four input spans must be pinned for this call. The output span
/// must be disjoint and writable for capacity records of two u64s each.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_maxwell_fields(
    code: *const u8,
    code_len: i32,
    start: u64,
    slots: *const u16,
    slot_count: i32,
    plan: *const u32,
    plan_len: i32,
    graph: *const u64,
    graph_len: i32,
    output: *mut [u64; 2],
    capacity: i32,
) -> i32 {
    if slot_count != SLOTS as i32
        || plan_len <= ROWS as i32
        || capacity < 0
        || (capacity != 0 && (output.is_null() || !output.is_aligned()))
    {
        return -1;
    }
    (|| {
        // SAFETY: Caller pins the four read-only buffers and a separate
        // writable output span. Null pointers are allowed for empty spans.
        let (code, slots, plan, graph, output) = unsafe {
            (
                input(code, code_len)?,
                input(slots, slot_count)?.try_into().ok()?,
                input(plan, plan_len)?,
                input(graph, graph_len)?,
                if capacity == 0 {
                    &mut []
                } else {
                    std::slice::from_raw_parts_mut(
                        output.cast::<MaybeUninit<[u64; 2]>>(),
                        capacity as usize,
                    )
                },
            )
        };
        Decoder {
            code,
            start,
            slots,
            plan,
        }
        .batch(graph, output)
    })()
    .unwrap_or(-1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::{null, null_mut};

    const ROW_BITS: u64 = ((ROWS - 1) as u64) << 48;
    const GRAPH: [u64; 14] = [0, 0, 1, 0, 0, 1, 0, 0, 32, 8, 3, 0, 0, 0];

    fn piece(src: u32, width: u32, dst: u32) -> u32 {
        src | ((width - 1) << 6) | (dst << 11)
    }

    fn plan(pieces: &[u32]) -> Vec<u32> {
        let mut words = vec![ROWS as u32 + 1; ROWS + 1];
        words[ROWS] += pieces.len() as u32;
        words.extend_from_slice(pieces);
        words
    }

    fn call(code: &[u64], pieces: &[u32], graph: &[u64], out: &mut [[u64; 2]]) -> i32 {
        let slots = [(ROWS - 1) as u16; SLOTS];
        let plan = plan(pieces);
        // SAFETY: The test owns all disjoint spans through the call.
        unsafe {
            feo_ryu_maxwell_fields(
                code.as_ptr().cast(),
                size_of_val(code) as i32,
                0,
                slots.as_ptr(),
                SLOTS as i32,
                plan.as_ptr(),
                plan.len() as i32,
                graph.as_ptr(),
                graph.len() as i32,
                out.as_mut_ptr(),
                out.len() as i32,
            )
        }
    }

    #[test]
    fn split_immediates_predicates_and_full_width_destinations() {
        let plan = [
            piece(20, 19, 0),
            piece(56, 1, 19),
            piece(16, 3, 24),
            piece(19, 1, 31),
            piece(20, 32, 32),
            piece(39, 8, 64),
            piece(48, 1, 111),
        ];
        let mut out = [[0; 2]; 3];
        for i in 0_u64..512 {
            let x = i.wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let words = [0, x, !x, x.rotate_left(13)];
            assert_eq!(call(&words, &plan, &GRAPH, &mut out), 3);
            for (value, &word) in out.iter().zip(&words[1..]) {
                let immediate = ((word >> 20) & 0x7ffff) | ((word >> 37) & 0x80000);
                let pred = ((word >> 16) & 7) << 24;
                let pred_inv = ((word >> 19) & 1) << 31;
                assert_eq!(
                    value[0],
                    immediate | pred | pred_inv | (word << 12 & 0xffff_ffff_0000_0000)
                );
                assert_eq!(
                    value[1],
                    (word >> 39 & 255) | ((word >> 48 & 1) << 47) | ROW_BITS
                );
            }
        }
    }

    #[test]
    fn physical_addressing_excludes_patch_offset_and_zero_register() {
        for index in 0_u64..=255 {
            let address = index << 8;
            let code = [0, address, address | 1 << 20, address | 1 << 31];
            let mut out = [[u64::MAX; 2]; 3];
            assert_eq!(call(&code, &[PHYSICAL], &GRAPH, &mut out), 3);
            assert_eq!(
                out,
                [
                    [u64::from(index != 255), ROW_BITS],
                    [0, ROW_BITS],
                    [0, ROW_BITS]
                ]
            );
        }
    }

    #[test]
    fn graph_order_skips_scheduling_and_retains_repeated_pcs() {
        let graph = [
            40, 1, 36, 1, 2, 0, 24, // C1 miss, two functions
            0, 2, 0, 24, // callers and sorted addresses
            1, 48, 24, 2, 1, 0, 0, // PC 24, skip scheduling at 32, PC 40
            0, 24, 8, 2, 0, 1, 1, // PC 8 and 16
            1, 8, 1, // one synchronization link
            1, 0, 1, 24, 0, 48, 24, 2, 0, 0, 0, // second function shares PCs
        ];
        let code = [0, 10, 20, 30, 0xffff, 50];
        let mut out = [[999; 2]; 7];
        for capacity in 0..=7 {
            assert_eq!(
                call(&code, &[piece(0, 8, 0)], &graph, &mut out[..capacity]),
                6
            );
            assert_eq!(out[6], [999; 2]);
        }
        assert_eq!(out[..6], [30, 50, 10, 20, 30, 50].map(|x| [x, ROW_BITS]));
        for len in 0..graph.len() {
            assert_eq!(call(&code, &[], &graph[..len], &mut out), -1);
        }
    }

    #[test]
    fn malformed_lengths_plans_and_images() {
        let mut out = [[0; 2]; 3];
        assert_eq!(call(&[0; 3], &[], &GRAPH, &mut out), -1);
        let mut graph = GRAPH;
        graph[1] = u64::MAX;
        assert_eq!(call(&[], &[], &graph, &mut out), -1);
        let mut slots = [0; SLOTS];
        let mut plan = plan(&[]);
        let code = [0; 32];
        plan[1] = u32::MAX;
        let check = |slots: &[u16]| {
            let decoder = Decoder {
                code: &code,
                start: 0,
                slots: slots.try_into().unwrap(),
                plan: &plan,
            };
            assert!(decoder.fields(8).is_none());
        };
        check(&slots);
        slots[0] = ROWS as u16;
        check(&slots);
        for (len, cap) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
            // SAFETY: The ABI rejects a null pointer for nonempty spans.
            let status = unsafe {
                feo_ryu_maxwell_fields(
                    null(),
                    len,
                    0,
                    slots.as_ptr(),
                    SLOTS as i32,
                    plan.as_ptr(),
                    plan.len() as i32,
                    GRAPH.as_ptr(),
                    GRAPH.len() as i32,
                    null_mut(),
                    cap,
                )
            };
            assert_eq!(status, -1);
        }
    }
}
