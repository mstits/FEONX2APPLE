// SPDX-License-Identifier: MIT
//! Bindless texture array lowering adapted from Ryujinx.Graphics.Shader's
//! Translation/Optimizations/BindlessToArray.cs, BindlessElimination.cs and TextureHandle.cs.
//! Copyright (c) Ryujinx Team and Contributors and nxnative contributors.

// The first four words become binding slots, handle, length and instruction
// count. Each instruction uses four words, with its destination implicit.
// Register 0 is the LDC vector, 1 the element, 2..=5 the vector expression's
// successive left operands and 6..=13 the new temporaries in emission order.
const WORDS: usize = 4 + 8 * 4;
const FIRST_TEMP: i32 = 6;
const IMM: i32 = -1;
const REG: i32 = -2;

// Pinned IntermediateRepresentation/Instruction.cs.
const ADD: i32 = 2;
const LT_U32: i32 = 40;
const SELECT: i32 = 42;
const MIN_U32: i32 = 93;
const SHL: i32 = 104;
const SHR_U32: i32 = 106;
const NVN: i32 = 2;

#[derive(Default)]
pub(crate) struct Plan {
    pub(crate) words: [i32; 4],
    pub(crate) ops: [[i32; 4]; 8],
}

impl Plan {
    fn binding(slots: i32, handle: i32, length: i32) -> Self {
        Self {
            words: [slots, handle, length, 0],
            ..Self::default()
        }
    }

    fn emit(&mut self, opcode: i32, x: i32, y: i32, z: i32) -> i32 {
        let i = self.words[3];
        self.ops[i as usize] = [opcode, x, y, z];
        self.words[3] += 1;
        FIRST_TEMP + i
    }

    // NVN2 compute places the combined and separate texture tables after
    // push data and 16-byte descriptors in c0. Convert each index to its
    // canonical c2 row. Preserve the translator's unchecked int arithmetic.
    fn remap(&mut self, index: i32, layout: &[i32]) -> i32 {
        let align = |n: i32| n.wrapping_add(15) & !15;
        let descriptors = layout[0].wrapping_add(layout[1]).wrapping_mul(16);
        let combined = 16i32
            .wrapping_add(align(layout[4]))
            .wrapping_add(align(layout[7]))
            .wrapping_add(descriptors);
        let separate = combined.wrapping_add(layout[2].wrapping_mul(8));
        let a = self.emit(ADD, index, 0x20i32.wrapping_sub(combined) / 8, IMM);
        let b = self.emit(ADD, index, 0x168i32.wrapping_sub(separate) / 8, IMM);
        let before = self.emit(LT_U32, index, separate / 8, IMM);
        self.emit(SELECT, before, a, b)
    }

    fn write(self, row: &mut [i32; WORDS]) {
        row[..4].copy_from_slice(&self.words);
        row[4..].copy_from_slice(self.ops.as_flattened());
    }
}

// Four (opcode, constant RHS flag, RHS value) triples, outside in. Match
// ((index + byte offset) >> 2 [ + 0 ]) >> 2. The older GL pass accepts
// either shift count, requires a direct chain and doesn't check alignment.
fn table_base(chain: &[[i32; 3]], ogl: bool) -> Option<(i32, i32)> {
    let shifted = |[op, known, rhs]: [i32; 3]| op == SHR_U32 && (ogl || (known == 1 && rhs == 2));
    if !shifted(chain[0]) {
        return None;
    }
    let inner = 1 + usize::from(!ogl && chain[1] == [ADD, 1, 0]);
    if !shifted(chain[inner]) {
        return None;
    }
    let [ADD, 1, offset] = chain[inner + 1] else {
        return None;
    };
    (ogl || (offset > 0 && offset & 7 == 0)).then_some((inner as i32 + 3, offset))
}

pub(crate) fn lower(row: &[i32; WORDS], ogl: bool) -> Plan {
    let [slot, sampler, sampler_offset, requested, short, native, ..] = *row;
    let (chain, _) = row[14..26].as_chunks::<3>();
    if ogl {
        if slot == NVN
            && let Some((source, base)) = table_base(chain, true)
        {
            let mut plan = Plan::binding(NVN, base / 4, 4);
            plan.emit(SHR_U32, source, 3, IMM);
            return plan;
        }
        return Plan::default();
    }

    let slot = if native != 0 { NVN } else { slot };
    let mut length = requested.max(2);
    if slot != NVN && short != 0 {
        length = length.min(32);
    }

    // Replay fills an indexed array starting at zero unless the entire
    // region lies beyond its length. In that case move the binding's base
    // (in words) and index from the byte address before the addition.
    if native == 0
        && sampler < 0
        && let Some((source, base)) = table_base(chain, false)
        && base / 8 >= length
    {
        let mut plan = Plan::binding(slot, base / 4, length);
        let element = plan.emit(SHR_U32, source, 3, IMM);
        plan.emit(MIN_U32, element, length - 1, IMM);
        return plan;
    }

    let (slots, handle) = if sampler < 0 {
        (slot, 0)
    } else {
        // TextureHandle.PackSlots/PackOffsets, SeparateSamplerHandle = 1.
        (
            slot | (sampler.wrapping_add(1) << 16),
            (sampler_offset << 14) | (1 << 28),
        )
    };
    let mut plan = Plan::binding(slots, handle, length);
    let vector = plan.emit(SHL, 0, 1, IMM);
    let element = plan.emit(SHR_U32, 1, 1, IMM);
    let mut index = plan.emit(ADD, vector, element, REG);
    if native != 0 {
        index = plan.remap(index, &row[6..14]);
    }
    plan.emit(MIN_U32, index, length - 1, IMM);
    plan
}

/// Convert one block's candidate LDCs to array binding and IR edits.
/// The bridge supplies six resource facts, up to eight layout words padded
/// with zero, four expression triples and room for the longest result.
/// A zero operation count leaves the original texture instruction untouched.
///
/// # Safety
/// For a positive word count, `data` must refer to an exclusively borrowed,
/// aligned and initialized span of that many i32s for the call's lifetime.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_bindless_arrays(data: *mut i32, words: i32, ogl: i32) -> i32 {
    if data.is_null() || words <= 0 || words % WORDS as i32 != 0 || !matches!(ogl, 0 | 1) {
        return -1;
    }
    // SAFETY: The bridge pins its initialized span for this synchronous call.
    let rows = unsafe { std::slice::from_raw_parts_mut(data, words as usize) };
    for row in rows.as_chunks_mut::<WORDS>().0 {
        lower(row, ogl != 0).write(row);
    }
    0
}

// Metadata queries use the same descriptor ABI for every shader. Build
// their instruction lists once for slot and pool access. Register 1 is the
// handle, 2 the requested LOD, 3 the dimension's field (including the pool
// prefix), 4 its mip mask. Negative arguments are complemented literals.
// A zero opcode terminates all plans shorter than the 18-op pool variant.
const AND: i32 = 20;
const NE: i32 = 41;
const LOAD: i32 = 79;
const MAX_U32: i32 = 90;
const MUL: i32 = 95;
const QUERY_OPS: usize = 18;
const QUERY_WORDS: usize = 6 * QUERY_OPS * 4;

struct Query {
    ops: [[i32; 4]; QUERY_OPS],
    count: usize,
    row: i32,
}

impl Query {
    fn emit(&mut self, inst: i32, x: i32, y: i32, z: i32) -> i32 {
        self.ops[self.count] = [inst, x, y, z];
        self.count += 1;
        self.count as i32 + 4
    }

    fn read(&mut self, field: i32) -> i32 {
        let word = if self.row == 0 {
            field
        } else {
            self.emit(ADD, self.row, field, 0)
        };
        self.emit(LOAD, word, 0, 0)
    }

    fn build(pooled: bool, kind: usize) -> Self {
        let mut q = Self {
            ops: [[0; 4]; QUERY_OPS],
            count: 0,
            row: 0,
        };
        // A pool begins with its maximum index, then six words per ID.
        let prefix = i32::from(pooled);
        if pooled {
            let id = q.emit(AND, 1, !0xfffff, 0);
            let limit = q.read(!0);
            let index = q.emit(MIN_U32, id, limit, 0);
            q.row = q.emit(MUL, index, !6, 0);
        }
        if kind != 0 {
            // Level count and sample count need no LOD adjustment.
            q.read(!(prefix + if kind == 1 { 3 } else { 4 }));
        } else {
            let dimension = q.read(3);
            let axes = q.read(!(prefix + 5));
            let mipped = q.emit(AND, axes, 4, 0);
            let enabled = q.emit(NE, mipped, !0, 0);
            let lod = q.emit(MIN_U32, 2, !31, 0);
            let shift = q.emit(SELECT, enabled, lod, !0);
            let scaled = q.emit(SHR_U32, dimension, shift, 0);
            let size = q.emit(MAX_U32, scaled, !1, 0);
            let levels = q.read(!(prefix + 3));
            let valid = q.emit(LT_U32, 2, levels, 0);
            q.emit(SELECT, valid, size, !0);
        }
        q
    }
}

/// Fill the translator's six cached metadata query plans at initialization.
///
/// # Safety
/// The caller supplies a pinned, exclusively writable span of `words` i32s
/// if the pointer is non-null and the word count matches the table size.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_bindless_queries(data: *mut i32, words: i32) -> i32 {
    if data.is_null() || words != QUERY_WORDS as i32 {
        return -1;
    }
    // SAFETY: The bridge pins the managed table and supplies its exact length.
    let table = unsafe { std::slice::from_raw_parts_mut(data, QUERY_WORDS) };
    for (index, row) in table
        .as_chunks_mut::<{ QUERY_OPS * 4 }>()
        .0
        .iter_mut()
        .enumerate()
    {
        row.copy_from_slice(Query::build(index >= 3, index % 3).ops.as_flattened());
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arrays(words: &mut [i32], gl: i32) -> i32 {
        // SAFETY: The span is initialized and exclusive for the call.
        unsafe { feo_ryu_bindless_arrays(words.as_mut_ptr(), words.len() as i32, gl) }
    }

    fn queries(words: &mut [i32]) -> i32 {
        // SAFETY: The span is initialized and exclusive for the call.
        unsafe { feo_ryu_bindless_queries(words.as_mut_ptr(), words.len() as i32) }
    }

    // Evaluate the returned instruction stream in a tiny unsigned IR model.
    // Check source slot identity by giving each input a different value.
    fn execute(ops: &[i32], mut regs: [u32; 23], memory: &[u32]) -> u32 {
        let query = !memory.is_empty();
        let mut dst = if query { 5 } else { 6 };
        let (ops, tail) = ops.as_chunks::<4>();
        assert!(tail.is_empty());
        for &[op, x, y, z] in ops {
            if op == 0 {
                break;
            }
            let arg = |v: i32| {
                if v < 0 {
                    assert!(query);
                    !v as u32
                } else {
                    assert!((v as usize) < dst);
                    regs[v as usize]
                }
            };
            let a = arg(x);
            let b = if !query && z == IMM { y as u32 } else { arg(y) };
            regs[dst] = match op {
                ADD => a.wrapping_add(b),
                MUL => a.wrapping_mul(b),
                LT_U32 => u32::from(a < b),
                NE => u32::from(a != b),
                AND => a & b,
                SHL => a << b,
                SHR_U32 => a >> b,
                MIN_U32 => a.min(b),
                MAX_U32 => a.max(b),
                SELECT => {
                    if a != 0 {
                        b
                    } else {
                        arg(z)
                    }
                }
                LOAD => memory[a as usize],
                _ => panic!("unexpected opcode {op}"),
            };
            dst += 1;
        }
        regs[dst - 1]
    }

    #[test]
    fn compare_1024_array_bindings_and_indices_per_api() {
        let mut rows = vec![[0; WORDS]; 1024];
        for (n, row) in rows.iter_mut().enumerate() {
            let requested = [-1, 1, 2, 31, 32, 33, 301, 8192][n % 8];
            let native = n % 7 == 1;
            let slot = if native {
                0
            } else if n % 2 == 0 {
                2
            } else {
                14
            };
            let sampler = if n % 5 == 2 { 1 + n as i32 % 30 } else { -1 };
            let short = i32::from(n % 3 == 2);
            let offset = (n * 13) as i32;
            row[..6].copy_from_slice(&[slot, sampler, offset, requested, short, i32::from(native)]);
            // Descriptors start after pushes of 1 and 17 bytes. Combined
            // table at byte 112, separate table at 176.
            row[6..14].copy_from_slice(&[1, 2, 8, 0, 1, 0, 0, 17]);
            let base = [-9, 0, 16, 248, 256, 257, 0x340, 65536][n / 8 % 8];
            let shift = if n % 11 == 0 { 3 } else { 2 };
            let pad = n % 13 == 0;
            let (steps, _) = row[14..26].as_chunks_mut::<3>();
            steps[0] = [106, 1, shift];
            if pad {
                steps[1] = [2, 1, 0];
            }
            steps[1 + usize::from(pad)] = [106, 1, 2];
            steps[2 + usize::from(pad)] = [2, 1, base];
        }
        for gl in [0, 1] {
            let mut plans = rows.clone();
            assert_eq!(arrays(plans.as_flattened_mut(), gl), 0);
            for (n, (input, plan)) in rows.iter().zip(plans).enumerate() {
                let [slot, sampler, offset, requested, short, native, ..] = *input;
                let pad = n % 13 == 0;
                let base = input[22 + 3 * usize::from(pad)];
                let mut regs = [0; 23];
                regs[0] = n as u32 % 30;
                regs[1] = n as u32 % 4;
                regs[4] = 17 * n as u32;
                regs[5] = 13 * n as u32;
                if gl == 1 {
                    if slot != 2 || pad {
                        assert_eq!(plan, [0; WORDS]);
                    } else {
                        assert_eq!(&plan[..8], &[2, base / 4, 4, 1, 106, 4, 3, -1]);
                        assert!(plan[8..].iter().all(|&x| x == 0));
                    }
                    continue;
                }
                let bank = if native != 0 { 2 } else { slot };
                let length = if bank != 2 && short != 0 {
                    requested.clamp(2, 32)
                } else {
                    requested.max(2)
                };
                let mut index = (regs[0] * 4 + regs[1]) / 2;
                let mut handle = 0;
                let mut slots = bank;
                let mut count = 4;
                if native != 0 {
                    index = if index < 22 {
                        index.wrapping_sub(10)
                    } else {
                        index + 23
                    };
                    count = 8;
                }
                if sampler >= 0 {
                    slots += (sampler + 1) * 65536;
                    handle = 0x10000000 | (offset * 16384);
                } else if native == 0 && input[16] == 2 && base % 8 == 0 && base / 8 >= length {
                    handle = base / 4;
                    count = 2;
                    index = regs[if pad { 5 } else { 4 }] / 8;
                }
                assert_eq!(&plan[..4], &[slots, handle, length, count]);
                assert_eq!(execute(&plan[4..], regs, &[]), index.min(length as u32 - 1));
            }
        }
    }

    #[test]
    fn compare_2048_metadata_reads_with_descriptor_values() {
        let mut table = [0; QUERY_WORDS];
        assert_eq!(queries(&mut table), 0);
        for n in 0..2048u32 {
            let pool = n % 2 == 0;
            let mut memory = [0; 1 + 4 * 6];
            let prefix = usize::from(pool);
            memory[0] = 3;
            for i in 0..4 {
                let row = prefix + 6 * i;
                memory[row..row + 6].copy_from_slice(&[
                    101 + i as u32,
                    0,
                    u32::MAX - n,
                    n % 43,
                    1 << (n % 5),
                    n % 8,
                ]);
            }
            let field = n as usize / 2 % 5;
            let kind = field.saturating_sub(2);
            let start = (prefix * 3 + kind) * 72;
            let mut regs = [0; 23];
            regs[1] = 0xfff00000 | (n / 2 % 7);
            regs[2] = [0, 1, 2, 5, 30, 31, 32, u32::MAX][n as usize / 10 % 8];
            regs[3] = (prefix + field) as u32;
            regs[4] = 1 << field;
            let index = if pool { (n / 2 % 7).min(3) } else { 0 };
            let row = &memory[prefix + 6 * index as usize..];
            let expected = if field >= 3 {
                row[field]
            } else if regs[2] >= row[3] {
                0
            } else if row[5] & regs[4] == 0 {
                row[field].max(1)
            } else {
                (row[field] >> regs[2].min(31)).max(1)
            };
            assert_eq!(execute(&table[start..start + 72], regs, &memory), expected);
        }
    }

    #[test]
    fn invalid_batch_extents_and_modes_leave_memory_untouched() {
        let mut data = [37; QUERY_WORDS];
        assert_eq!(arrays(&mut data[..WORDS - 1], 0), -1);
        assert_eq!(arrays(&mut data[..WORDS], 2), -1);
        assert_eq!(arrays(&mut [], 0), -1);
        assert_eq!(queries(&mut data[1..]), -1);
        assert_eq!(data, [37; QUERY_WORDS]);
    }
}
