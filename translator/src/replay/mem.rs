// SPDX-License-Identifier: MIT
//! Replay Maxwell and Ampere memory plans into register IR.
//! Adapted from Ryujinx.Graphics.Shader/Instructions/InstEmit{Memory,AmpereMem}.cs.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

use super::*;

const INDEX_ERROR: &str = "IndexOutOfRangeException: Index was outside the bounds of the array.";

fn constant_word(ctx: &mut Ctx, slot: i32, vector: V, element: V) -> V {
    let binding = ctx.resources.constant(slot);
    ctx.load(
        storage::CONSTANT_BUFFER,
        [V::Const(binding), V::Const(0), vector, element],
    )
}

/// LDC uses word offsets. Dynamic Ampere banks come from the uniform-handle
/// analysis. The offline GPU accessor has no other known bound banks.
pub(super) fn load_constant(ctx: &mut Ctx, slot: V, offset: V, banks: Option<u32>) -> V {
    let vector = ctx.add(op::SHIFT_RIGHT_U32, [offset, V::Const(2)]);
    let element = ctx.add(op::BITWISE_AND, [offset, V::Const(3)]);
    if let V::Const(slot) = slot {
        return constant_word(ctx, slot, vector, element);
    }
    let mut value = V::Const(0);
    let mut mask = banks.unwrap_or_default();
    while mask != 0 {
        let index = mask.trailing_zeros() as i32;
        let matches = ctx.add(op::COMPARE_EQUAL, [slot, V::Const(index)]);
        let current = constant_word(ctx, index, vector, element);
        value = ctx.add(op::CONDITIONAL_SELECT, [matches, current, value]);
        mask &= mask - 1;
    }
    value
}

pub(super) fn scaled_address(ctx: &mut Ctx, ra: i32, shift: i32, ur: i32) -> V {
    let mut base = gpr(ra);
    if shift != 0 {
        base = ctx.add(op::SHIFT_LEFT, [base, V::Const(shift)]);
    }
    if ur == 63 {
        base
    } else {
        ctx.add(op::ADD, [base, reg(ur, 3)])
    }
}

// The storage pass groups adjacent scalar accesses back into a vector, but
// only when the instruction group and word number agree. Coherency applies
// even to a scalar access.
#[derive(Default)]
struct Access {
    kind: i32,
    width: i32,
    group: i32,
    lane: i32,
    coherent: bool,
}

impl Access {
    fn new(ctx: &mut Ctx, kind: i32, width: i32, coherent: bool) -> Self {
        let group = if width == 0 {
            0
        } else {
            ctx.global_vector_groups += 1;
            ctx.global_vector_groups
        };
        Self {
            kind,
            width,
            group,
            lane: 0,
            coherent,
        }
    }

    fn emit(&mut self, ctx: &mut Ctx, low: V, high: V, data: Option<V>) -> V {
        let (mut access, result) = if let Some(value) = data {
            (Inst::new(op::STORE, [], [low, high, value]), V::Undef)
        } else {
            let result = ctx.local();
            (Inst::new(op::LOAD, [result], [low, high]), result)
        };
        access.storage = self.kind;
        access.count = self.width;
        access.group = self.group;
        access.lane = self.lane;
        access.coherent = self.coherent;
        if self.width != 0 {
            self.lane += 1;
        }
        ctx.push(access);
        result
    }
}

fn atomic(ctx: &mut Ctx, kind: i32, code: i32, src: impl Into<Vec<V>>) -> V {
    let result = ctx.local();
    let mut inst = Inst::new(code, [result], src);
    inst.storage = kind;
    ctx.push(inst);
    result
}

fn diagnostic(ctx: &mut Ctx, code: i32, value: i32) {
    let (description, names): (_, &[&str]) = match code {
        0 => (
            "reduction type",
            &["U32", "S32", "U64", "F32FtzRn", "F16x2FtzRn", "S64"],
        ),
        1 => (
            "atomic operation",
            &[
                "Add", "Min", "Max", "Inc", "Dec", "And", "Or", "Xor", "Exch", "9", "Safeadd",
            ],
        ),
        _ => (
            match code {
                2 => "load size",
                3 => "store size",
                _ => "LDC size",
            },
            &["U8", "S8", "U16", "S16", "B32", "B64", "B128"],
        ),
    };
    let name = names
        .get(value as usize)
        .map_or_else(|| value.to_string(), |s| (*s).to_owned());
    ctx.note(format!("Invalid {description}: {name}."));
}

fn patch_case(ctx: &mut Ctx, location: V, component: V, data: V, index: i32, exit: V) {
    let next = ctx.label();
    let equal = ctx.add(op::COMPARE_EQUAL, [location, V::Const(index)]);
    ctx.write(op::BRANCH_IF_FALSE, [next], [equal]);
    ctx.store(
        storage::OUTPUT_PER_PATCH,
        [V::Const(io::USER_DEFINED), V::Const(index), component, data],
    );
    ctx.write(op::BRANCH, [exit], []);
    ctx.write(op::MARK_LABEL, [next], []);
}

fn memory(ctx: &mut Ctx, shared: bool) -> V {
    V::Const(if shared {
        ctx.resources.memory(1, ctx.defs.shared)
    } else {
        ctx.resources.memory(0, ctx.defs.lmem)
    })
}

// MemoryPlan uses byte-sized value IDs, indexed by plan word offset + 3.
// The first three nonzero IDs are reserved for external operands. Literal
// payloads take an extra word but must not shift the instruction's own ID.
fn replay(
    ctx: &mut Ctx,
    op: &Op,
    plan: &[i32],
    args: [V; 2],
    memory_id: Option<i32>,
) -> Result<()> {
    ensure!(
        (1..=253).contains(&plan.len()),
        "Invalid memory plan length"
    );
    let mut values = [V::Undef; 256];
    [values[1], values[2]] = args;
    let mut access = Access::default();
    let mut i = 1;
    while i < plan.len() {
        let id = i + 3;
        let word = plan[i];
        let [tag, a, b, c] = word.to_le_bytes().map(i32::from);
        let [x, y, z] = [a, b, c].map(|j| values[j as usize]);
        values[id] = match tag {
            160 => reg((word as u32 >> 16) as i32, a),
            161 => V::Const(word >> 8),
            162 => {
                i += 1;
                V::Const(plan[i])
            }
            163 => {
                ctx.copy(x, y);
                V::Undef
            }
            164 => {
                access = Access::new(ctx, a, b, c != 0);
                V::Undef
            }
            165 => access.emit(ctx, x, y, (c != 0).then_some(z)),
            166 => ctx.label(),
            167 => {
                ctx.write(op::MARK_LABEL, [x], []);
                V::Undef
            }
            168 => {
                if b == 0 {
                    ctx.write(op::BRANCH, [x], []);
                } else {
                    let branch = if c == 0 {
                        op::BRANCH_IF_FALSE
                    } else {
                        op::BRANCH_IF_TRUE
                    };
                    ctx.write(branch, [x], [y]);
                }
                V::Undef
            }
            169 => memory(ctx, true),
            170 => {
                i += 1;
                let variable = V::Const(plan[i]);
                if b == 0 {
                    ctx.store(storage::OUTPUT_PER_PATCH, [variable, x, z]);
                } else {
                    ctx.store(storage::OUTPUT_PER_PATCH, [variable, x, y, z]);
                }
                V::Undef
            }
            171 => ctx.load(
                storage::INPUT,
                [
                    V::Const(io::USER_DEFINED_PER_VERTEX),
                    V::Const(a),
                    V::Const(b),
                ],
            ),
            172 => {
                diagnostic(ctx, a, b);
                V::Const(0)
            }
            173 => {
                let result = ctx.local();
                let mut inst = Inst::new(op::UNPACK_HALF2X16, [result], [x]);
                inst.index = i32::from(b != 0);
                ctx.push(inst);
                result
            }
            174 => memory_id.map_or_else(|| memory(ctx, a != 0), V::Const),
            175 => {
                i += 1;
                let entry = plan[i];
                patch_case(ctx, x, y, z, entry >> 8, values[(entry & 255) as usize]);
                V::Undef
            }
            // Keep the raw register, including RZ, until address analysis.
            176 => V::Reg(a, 1),
            177 => {
                if let V::Const(slot) = x {
                    ensure!(
                        (slot as usize) < crate::resource_bindings::BANKS,
                        INDEX_ERROR
                    );
                }
                load_constant(ctx, x, y, None)
            }
            178 => {
                if ctx.defs.stage != 0 {
                    let name = match a {
                        0 => "Atoms",
                        1 => "Lds",
                        _ => "Sts",
                    };
                    let stage = match ctx.defs.stage {
                        1 => "Vertex",
                        2 => "TessellationControl",
                        3 => "TessellationEvaluation",
                        4 => "Geometry",
                        5 => "Fragment",
                        _ => "Invalid",
                    };
                    ctx.note(format!(
                        "{name} instruction is not valid on \"{stage}\" stage."
                    ));
                    return Ok(());
                }
                V::Undef
            }
            179 => bail!(
                "ATOM.CAS at 0x{:x}: only the 32-bit form with bits 50..51 clear and an even Rb ({:016x}).",
                op.pc,
                op.lo
            ),
            180..=188 => attr::step(ctx, tag, [x, y, z], b, c, &mut i, plan)?,
            5 => {
                i += 1;
                atomic(ctx, access.kind, tag, [x, y, z, values[plan[i] as usize]])
            }
            3..=12 => atomic(ctx, access.kind, tag, [x, y, z]),
            18 => {
                i += 1;
                ctx.add(op::BITFIELD_INSERT, [x, y, z, values[plan[i] as usize]])
            }
            _ => {
                let code = (tag & 127) | if tag < 128 { 0 } else { op::FP32 };
                if c != 0 {
                    ctx.add(code, [x, y, z])
                } else if b != 0 {
                    ctx.add(code, [x, y])
                } else {
                    ctx.add(code, [x])
                }
            }
        };
        i += 1;
    }
    Ok(())
}

fn ampere(ctx: &mut Ctx, op: &Op, p: &[i32]) -> Result<()> {
    match p[0] {
        -1 => Err(afail(op, format!("ULDG form {:08x}", p[1]))),
        -2 => Err(afail(op, "STG size UB128")),
        -3 => Err(afail(op, format!("ATOMG.CAS size {}", p[1]))),
        -4 => Err(afail(op, "ATOMS with a uniform register")),
        -5 => bail!("LDTRAM of a[0x{:x}], not a user attribute", p[1]),
        -6 => Err(afail(op, "ALD with an offset register and an address")),
        -7 => Err(afail(op, "AST with an offset register and an address")),
        0 => replay(ctx, op, p, [V::Undef; 2], None),
        1..=4 => {
            // Indexed AST uses the same dispatch tree once for each lane.
            let address = gpr(p[1]);
            for i in 0..p[0] {
                let lane = ctx.add(op::ADD, [address, V::Const(p[3] + i * 4)]);
                replay(ctx, op, &p[4..], [lane, gpr(p[2] + i)], None)?;
            }
            Ok(())
        }
        _ => bail!("Invalid Ampere memory plan"),
    }
}

fn stage_memory(ctx: &mut Ctx, op: &Op, p: &[i32], store: bool) -> Result<()> {
    let stage = ctx.job["stage_memory"].as_array();
    if store {
        if stage.is_none() || p[0] < 0 {
            return Err(afail(
                op,
                format!(
                    "stage output store mode {:02x} outside a task or mesh shader",
                    p[1]
                ),
            ));
        }
        if p[0] == 4 {
            return Ok(());
        }
    } else {
        if stage.is_none() {
            if p[3] < 255 {
                ctx.copy(gpr(p[3]), gpr(p[2]));
            }
            return Ok(());
        }
        if p[0] < 0 {
            return Err(afail(
                op,
                format!("ISBERD mode {:02x} in a task or mesh shader", p[1]),
            ));
        }
    }

    let words = if !store && p[0] == 1 && !ctx.job["stage_input_words"].is_null() {
        crate::cli::integer(&ctx.job["stage_input_words"])?
    } else {
        0
    };
    let (base, id) = if words > 0 {
        (0i32, Some(ctx.resources.memory(3, words)))
    } else {
        let value = stage
            .and_then(|a| a.get(p[0] as usize))
            .ok_or_else(|| anyhow!(INDEX_ERROR))?;
        (crate::cli::integer(value)?, None)
    };
    replay(
        ctx,
        op,
        &p[5..],
        [V::Const(base.wrapping_add(p[4])), V::Undef],
        id,
    )
}

pub(super) fn emit(ctx: &mut Ctx, op: &Op, plan: &[i32]) -> Result<()> {
    match op.emitter {
        "Al2p" | "Isberd" | "Ald" | "Ast" | "Atom" | "AtomCas" | "Atoms" | "Red" | "Ldc"
        | "Ldg" | "Ldl" | "Lds" | "Stg" | "Stl" | "Sts" => {
            replay(ctx, op, plan, [V::Undef; 2], None)
        }
        "Ipa" => {
            let index = if plan[0] < 0 { V::Undef } else { gpr(plan[0]) };
            replay(ctx, op, &plan[1..], [index, V::Undef], None)
        }
        "AIpa" => {
            let at = if plan[2] < 0 { V::Undef } else { gpr(plan[2]) };
            let index = if plan[0] < 0 {
                V::Undef
            } else {
                ctx.add(op::ADD, [reg(plan[0], 3), V::Const(plan[1])])
            };
            replay(ctx, op, &plan[3..], [index, at], None)
        }
        "ALepc" => replay(ctx, op, plan, [V::Const(op.pc as i32), V::Undef], None),
        "AReplayMemory" => ampere(ctx, op, plan),
        "AIsberd" | "AStageOut" => stage_memory(ctx, op, plan, op.emitter == "AStageOut"),
        "ABar" => {
            if plan[0] != 0 {
                return Err(afail(op, format!("BAR mode {}", plan[0])));
            }
            ctx.write(op::BARRIER, [], []);
            Ok(())
        }
        "AMembar" => {
            ctx.write(op::MEMORY_BARRIER, [], []);
            Ok(())
        }
        // The shader host has no pending memory-error reports to drain.
        "AErrbar" => Ok(()),
        _ => bail!("Unexpected memory emitter {}", op.emitter),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{emit_amp_mem, emit_memory};
    use serde_json::json;

    fn run(ctx: &mut Ctx, emitter: &'static str, row: u32, lo: u64, hi: u64) -> Result<()> {
        let mut plan = vec![];
        let op = Op {
            pc: 0x1_0000_0020,
            lo,
            hi,
            row: row as u16,
            emitter,
            ampere: row == 0,
            ..Op::default()
        };
        if op.ampere {
            emit_amp_mem::plan(0, lo, hi, &mut plan);
        } else {
            emit_memory::plan(row, lo, hi, &mut plan);
        }
        emit(ctx, &op, &plan)
    }

    #[test]
    fn ampere_reads_all_addresses_before_overlapping_writes() {
        for base in 0..=255u64 {
            let mut ctx = Ctx::default();
            for (size, lanes) in [(4, 1), (5, 2), (6, 4), (7, 4)] {
                let before = ctx.ops.len();
                let lo = 0x981 | (base << 16) | (base << 24) | (0xff_ffff << 40);
                let scope = [0, 7, 10, 15][(base % 4) as usize];
                let hi = 1 << 8 | size << 9 | scope << 13;
                run(&mut ctx, "AReplayMemory", 0, lo, hi).unwrap();
                let ops = &ctx.ops[before..];
                let live = lanes.min(255 - base as usize);
                let accesses: Vec<_> = ops.iter().filter(|i| i.op == op::LOAD).collect();
                assert_eq!(accesses.len(), live);
                let width = if lanes > 1 && live == lanes {
                    lanes as i32
                } else {
                    0
                };
                let writes: Vec<_> = ops
                    .iter()
                    .filter(|i| matches!(i.dst.first(), Some(V::Reg(_, _))))
                    .collect();
                assert_eq!(writes.len(), live);
                let first = ops
                    .iter()
                    .position(|i| i.op == op::LOAD)
                    .unwrap_or(ops.len());
                for (index, access) in accesses.iter().enumerate() {
                    assert_eq!(access.storage, storage::GLOBAL_MEMORY);
                    assert_eq!(access.count, width);
                    assert_eq!(access.coherent, matches!(scope, 7 | 10));
                    assert_eq!(
                        access.group,
                        if width == 0 {
                            0
                        } else {
                            ctx.global_vector_groups
                        }
                    );
                    assert_eq!(access.lane, if width == 0 { 0 } else { index as i32 });
                    for &src in &access.src {
                        assert!(
                            ops[..first]
                                .iter()
                                .any(|i| i.op == op::COPY && i.dst == [src])
                        );
                    }
                    assert_eq!(writes[index].dst, [gpr(base as i32 + index as i32)]);
                    assert_eq!(writes[index].src, access.dst);
                }
            }
        }
    }

    #[test]
    fn maxwell_preserves_raw_base_and_vector_store_zero_lanes() {
        for rd in 0..=255u64 {
            let mut ctx = Ctx::default();
            let lo = rd | (255 << 8) | ((rd * 123) << 20) | (6 << 48);
            run(&mut ctx, "Stg", 241, lo, 0).unwrap();
            assert!(
                ctx.ops
                    .iter()
                    .any(|i| i.op == op::COPY && i.src == [V::Reg(255, 1)])
            );
            let stores: Vec<_> = ctx.ops.iter().filter(|i| i.op == op::STORE).collect();
            assert_eq!(stores.len(), 4);
            for (lane, inst) in stores.iter().enumerate() {
                assert_eq!((inst.group, inst.lane, inst.count), (1, lane as i32, 4));
                let reg = rd as i32 + lane as i32;
                assert_eq!(inst.src[2], gpr(if reg >= 255 { rd as i32 } else { reg }));
            }
        }
    }

    #[test]
    fn local_and_shared_subword_stores_keep_distinct_offset_units() {
        for i in 0..256u64 {
            let rd = (i * 7) % 255;
            let size = i % 4;
            let lo = rd | (255 << 8) | (i << 20) | (size << 48);
            let mut ctx = Ctx::default();
            ctx.defs.lmem = 4096;
            ctx.defs.shared = 4096;
            run(&mut ctx, "Stl", 242, lo, 0).unwrap();
            let read = ctx.ops.iter().find(|i| i.op == op::LOAD).unwrap();
            let insert = ctx
                .ops
                .iter()
                .find(|i| i.op == op::BITFIELD_INSERT)
                .unwrap();
            let local = ctx.ops.last().unwrap();
            assert_eq!(read.storage, storage::LOCAL_MEMORY);
            assert_eq!(insert.src[0], read.dst[0]);
            assert_eq!(insert.src[3], V::Const(if size < 2 { 8 } else { 16 }));
            assert_eq!(local.op, op::STORE);
            assert_eq!(local.src, [read.src[0], read.src[1], insert.dst[0]]);
            let begin = ctx.ops.len();
            run(&mut ctx, "Sts", 244, lo, 0).unwrap();
            let shared = ctx.ops.last().unwrap();
            let address = ctx.ops[begin..].iter().find(|v| v.op == op::ADD).unwrap();
            assert_eq!(shared.op, op::STORE);
            assert_eq!(shared.src[1], address.dst[0]);
            assert_eq!(shared.src[2], gpr(rd as i32));
            assert_eq!(
                shared.storage,
                if size < 2 {
                    storage::SHARED_MEMORY8
                } else {
                    storage::SHARED_MEMORY16
                }
            );
        }
    }

    #[test]
    fn half_atomic_retry_preserves_comparison_and_both_halves() {
        for rd in 0..=255u64 {
            let lo = rd | (4 << 8) | ((rd ^ 127) << 20) | (4 << 49);
            let mut ctx = Ctx::default();
            run(&mut ctx, "Atom", 4, lo, 0).unwrap();
            let find = |code| ctx.ops.iter().find(|i| i.op == code).unwrap();
            let unpack: Vec<_> = ctx
                .ops
                .iter()
                .filter(|i| i.op == op::UNPACK_HALF2X16)
                .map(|i| i.index)
                .collect();
            assert_eq!(unpack, [0, 1, 0, 1]);
            let old = find(op::LOAD);
            let cas = find(op::ATOMIC_COMPARE_AND_SWAP);
            assert_eq!(cas.storage, storage::GLOBAL_MEMORY);
            assert_eq!(cas.src[0..2], old.src);
            assert_eq!(cas.src[2], old.dst[0]);
            assert_eq!(cas.src[3], find(op::PACK_HALF2X16).dst[0]);
            let retry = find(op::BRANCH_IF_TRUE);
            assert_eq!(retry.dst, find(op::MARK_LABEL).dst);
            let changed = find(op::COMPARE_NOT_EQUAL);
            assert_eq!(changed.src, [cas.dst[0], old.dst[0]]);
            assert_eq!(retry.src, changed.dst);
            if rd < 255 {
                let copy = ctx.ops.last().unwrap();
                assert_eq!(copy.dst, [gpr(rd as i32)]);
                assert_eq!(copy.src, cas.dst);
            } else {
                assert_eq!(ctx.ops.last().unwrap(), retry);
            }
        }
    }

    #[test]
    fn constant_bank_selection_reuses_address_and_obeys_runtime_mask() {
        for seed in 0..256u32 {
            let mut ctx = Ctx::default();
            let mask = seed.wrapping_mul(0x9e37_79b9) & 0x0001_ffff;
            let result = load_constant(&mut ctx, gpr(3), V::Const(seed as i32), Some(mask));
            let mut previous = V::Const(0);
            let mut ops = ctx.ops.iter();
            let vector = ops.next().unwrap();
            let elem = ops.next().unwrap();
            assert_eq!(vector.op, op::SHIFT_RIGHT_U32);
            assert_eq!(vector.src, [V::Const(seed as i32), V::Const(2)]);
            assert_eq!(elem.op, op::BITWISE_AND);
            assert_eq!(elem.src, [V::Const(seed as i32), V::Const(3)]);
            for bank in 0..17 {
                if mask & (1 << bank) == 0 {
                    continue;
                }
                let cmp = ops.next().unwrap();
                let read = ops.next().unwrap();
                let select = ops.next().unwrap();
                assert_eq!(cmp.src, [gpr(3), V::Const(bank)]);
                assert_eq!(read.storage, storage::CONSTANT_BUFFER);
                let binding = ctx.resources.constant_binding(bank).unwrap();
                assert_eq!(
                    read.src,
                    [V::Const(binding), V::Const(0), vector.dst[0], elem.dst[0]]
                );
                assert_eq!(select.src, [cmp.dst[0], read.dst[0], previous]);
                previous = select.dst[0];
            }
            assert_eq!(result, previous);
            assert!(ops.next().is_none());
        }
    }

    #[test]
    fn stage_input_and_primitive_store_use_separate_shared_regions() {
        for seed in 0..256u64 {
            let mut ctx = Ctx::default();
            ctx.defs.shared = 16384;
            let shared = ctx.resources.memory(1, ctx.defs.shared);
            let spill = if seed & 1 == 0 { 0 } else { 128 };
            ctx.job = json!({"stage_memory":[32,64,96,128],"stage_input_words":spill});
            let lo = 0x923 | (4 << 16) | (255 << 24) | ((4 * seed) << 40);
            run(&mut ctx, "AIsberd", 0, lo, 0x3800).unwrap();
            let reads = ctx.ops.iter().filter(|i| i.op == op::LOAD);
            let id = if spill == 0 {
                shared
            } else {
                ctx.resources.memory(3, spill)
            };
            // Mode 0x38 reads one B32 word from the task payload.
            assert_eq!(reads.map(|i| i.src[0]).collect::<Vec<_>>(), [V::Const(id)]);
            let base = if spill == 0 { 64 } else { 0 };
            assert_eq!(
                ctx.ops[0].src,
                [V::Const(0), V::Const((4 * seed) as i32 + base)]
            );
            let lo = 0x927 | (255 << 24) | (4 << 32) | ((4 * seed) << 40);
            run(&mut ctx, "AStageOut", 0, lo, 0x8800).unwrap();
            let write = ctx.ops.last().unwrap();
            assert_eq!(write.op, op::STORE);
            assert_eq!(write.src[0], V::Const(shared));
            assert_eq!(ctx.ops[ctx.ops.len() - 2].op, op::BITWISE_OR);
            assert_eq!(ctx.ops[ctx.ops.len() - 2].dst, [write.src[2]]);
        }
    }

    #[test]
    fn indexed_patch_stores_branch_to_one_constant_location_per_case() {
        for size in 0..4u64 {
            let mut ctx = Ctx::default();
            let lo = 0x322 | (3 << 24) | (12 << 32) | (0x18 << 40);
            run(&mut ctx, "AReplayMemory", 0, lo, (1 << 12) | (size << 10)).unwrap();
            let stores: Vec<_> = ctx.ops.iter().filter(|i| i.op == op::STORE).collect();
            assert_eq!(stores.len(), (size as usize + 1) * 33);
            for (lane, group) in stores.as_chunks::<33>().0.iter().enumerate() {
                let value = gpr(12 + lane as i32);
                assert_eq!(group[0].src[0], V::Const(io::TESSELLATION_LEVEL_OUTER));
                assert_eq!(group[1].src[0], V::Const(io::TESSELLATION_LEVEL_INNER));
                for (index, store) in group[2..].iter().enumerate() {
                    assert_eq!(store.storage, storage::OUTPUT_PER_PATCH);
                    assert_eq!(store.src[0], V::Const(io::USER_DEFINED));
                    assert_eq!(store.src[1], V::Const(index as i32));
                    assert_eq!(store.src[3], value);
                }
            }
        }
    }

    #[test]
    fn ldc_banks_and_width_diagnostics_match_the_offline_accessor() {
        for input in 0..256u64 {
            let bank = input >> 3;
            let size = input & 7;
            let lo = (255 << 8) | (input << 22) | (bank << 36) | (size << 48);
            let mut ctx = Ctx::default();
            let result = run(&mut ctx, "Ldc", 164, lo, 0);
            if size > 5 {
                result.unwrap();
                let reason = if size == 6 { "B128" } else { "7" };
                assert_eq!(
                    ctx.notes,
                    [format!("translator: Invalid LDC size: {reason}.")]
                );
                assert!(ctx.ops.is_empty());
            } else if bank >= 28 {
                assert_eq!(
                    result.unwrap_err().to_string(),
                    "IndexOutOfRangeException: Index was outside the bounds of the array."
                );
            } else {
                result.unwrap();
                let binding = ctx.resources.constant_binding(bank as i32).unwrap();
                let reads: Vec<_> = ctx.ops.iter().filter(|i| i.op == op::LOAD).collect();
                assert_eq!(reads.len(), if size == 5 { 2 } else { 1 });
                assert!(reads.iter().all(|i| i.src[0] == V::Const(binding)));
            }
        }
    }

    #[test]
    fn ampere_pc_writes_stop_at_rz_and_barriers_have_no_operands() {
        for rd in 0..=255u64 {
            let mut ctx = Ctx::default();
            run(&mut ctx, "ALepc", 0, 0x34e | (rd << 16), 0).unwrap();
            let count = (255 - rd).min(2) as usize;
            assert_eq!(ctx.ops.len(), count);
            for (index, write) in ctx.ops.iter().enumerate() {
                assert_eq!(write.op, op::COPY);
                assert_eq!(write.dst, [gpr(rd as i32 + index as i32)]);
                assert_eq!(write.src, [V::Const(if index == 0 { 32 } else { 0 })]);
            }
            run(&mut ctx, "AErrbar", 0, 0x9ab, 0).unwrap();
            run(&mut ctx, "AMembar", 0, 0x992, 0).unwrap();
            run(&mut ctx, "ABar", 0, 0xb1d, (rd & 1) << 15).unwrap();
            assert_eq!(
                ctx.ops[count..],
                [
                    Inst::new(op::MEMORY_BARRIER, [], []),
                    Inst::new(op::BARRIER, [], []),
                ]
            );
        }
    }

    #[test]
    fn stage_input_size_is_queried_only_for_payload_reads() {
        let mut ctx = Ctx {
            job: json!({"stage_memory":[0, 4, 8], "stage_input_words":"bad"}),
            ..Ctx::default()
        };
        run(&mut ctx, "AIsberd", 0, 0x923, 0x7800).unwrap();
        let error = run(&mut ctx, "AIsberd", 0, 0x923, 0x3800).unwrap_err();
        assert!(error.to_string().starts_with("InvalidOperationException:"));
        let error = run(&mut ctx, "AStageOut", 0, 0x927, 0x8800).unwrap_err();
        assert_eq!(error.to_string(), INDEX_ERROR);
    }

    #[test]
    fn invalid_encodings_and_non_compute_guards_have_no_memory_effect() {
        let mut ctx = Ctx::default();
        ctx.defs.stage = 5;
        for (emitter, row) in [("Atoms", 6), ("Lds", 167), ("Sts", 244)] {
            run(&mut ctx, emitter, row, 4 << 48, 0).unwrap();
            assert_eq!(
                ctx.notes.last().unwrap(),
                &format!("translator: {emitter} instruction is not valid on \"Fragment\" stage.")
            );
        }
        let cases = [
            ("AtomCas", 5, 1 << 20, 0, "ATOM.CAS"),
            ("AReplayMemory", 0, 0x386, 7 << 9, "STG size UB128"),
            ("AReplayMemory", 0, 0x3a9, 1 << 9, "ATOMG.CAS size 1"),
            ("AReplayMemory", 0, 0x3ad, 1, "LDTRAM"),
            ("ABar", 0, 0xb1d, 1 << 13, "BAR mode 1"),
            (
                "AStageOut",
                0,
                0x927,
                0x8000,
                "outside a task or mesh shader",
            ),
        ];
        for (emitter, row, lo, hi, message) in cases {
            let err = run(&mut ctx, emitter, row, lo, hi).unwrap_err();
            assert!(err.to_string().contains(message));
        }
        assert!(ctx.ops.is_empty());
    }
}
