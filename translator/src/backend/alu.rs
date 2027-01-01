// SPDX-License-Identifier: MIT
//! Replay SPIR-V ALU, subgroup and synchronization plans into the module.
//! Adapted from Ryujinx.Graphics.Shader/CodeGen/Spirv/Instructions.cs,
//! copyright (c) Ryujinx Team and Contributors and copyright (c) 2026 seedds.

use super::*;
use crate::{spv_dispatch as dispatch, spv_half as half, spv_ops as ops};
use std::mem::MaybeUninit;

const NO_CONTRACTION: u32 = 42;

impl Backend<'_> {
    pub(super) fn alu(&mut self, inst: &Inst) -> Result<()> {
        let op = inst.base();
        let flags = ((inst.op >> 16) & 3) as usize;
        let rows = dispatch::TABLE
            .get(op as usize)
            .context("Unknown SPIR-V ALU instruction")?;
        let rule = rows[flags];
        if rule.result != 0 {
            return self.scalar(inst, rule);
        }
        match op {
            op::HALF2_ADD..=op::HALF2_MIN_MAX => self.half2(inst, (op - op::HALF2_ADD) as u32),
            op::SHUFFLE..=op::SHUFFLE_XOR if inst.src.len() == 3 => self.shuffle_segment(inst, op),
            op::VECTOR_EXTRACT => self.vector_extract(inst),
            _ => {
                let plan = ops::TABLE.plans[op as usize];
                ensure!(plan.count != 0, "No SPIR-V ALU lowering for IR opcode {op}");
                self.alu_plan(inst, plan)
            }
        }
    }

    // The type argument is an SPIR-V ID here, since half vectors and
    // extended multiplication pairs have no corresponding aggregate type.
    fn selected(&mut self, opcode: u32, glsl: u32, ty: u32, args: &[u32]) -> u32 {
        if glsl == 0 {
            self.m.result(opcode, ty, args)
        } else {
            let mut operands = [0; 6];
            operands[0] = self.m.glsl();
            operands[1] = glsl;
            operands[2..2 + args.len()].copy_from_slice(args);
            self.m.result(opcode, ty, &operands[..2 + args.len()])
        }
    }

    fn scalar(&mut self, inst: &Inst, rule: dispatch::Rule) -> Result<()> {
        ensure!(
            rule.opcode != 0,
            "Missing floating-point format on IR opcode {}",
            inst.op
        );
        let result = i32::from(rule.result);
        let count = rule.inputs.iter().take_while(|&&ty| ty != 0).count();
        ensure!(
            inst.src.len() >= count,
            "Short ALU input for IR opcode {}",
            inst.op
        );
        if matches!(inst.op, op::BITWISE_AND..=op::BITWISE_OR)
            && inst.src[..count]
                .iter()
                .all(|v| matches!(v, V::Reg(..) | V::Local(_)))
        {
            return self.bitwise(inst, rule, count);
        }
        let mut ids = [0; 4];
        // The predicate of a select and the operand of a bit scan are
        // evaluated before interning the result type in the original IR.
        let start = usize::from(rule.flags & dispatch::FIRST_BEFORE_TYPE != 0);
        if start != 0 {
            ids[0] = self.get(inst.src[0], i32::from(rule.inputs[0]))?;
        }
        let ty = self.m.ty(result);
        for (i, id) in ids.iter_mut().enumerate().take(count).skip(start) {
            *id = self.get(inst.src[i], i32::from(rule.inputs[i]))?;
        }
        let id = self.selected(rule.opcode.into(), rule.glsl.into(), ty, &ids[..count]);
        if rule.flags & dispatch::PRECISE != 0 && (inst.force_precise || !self.reduced) {
            self.m.decorate(id, NO_CONTRACTION, &[]);
        }
        self.store_result(inst, result, id)
    }

    // Direct predicate operands already carry OpTypeBool. Keep them in
    // that representation rather than widening to all-ones masks before
    // every logical operation. A mixed expression still needs raw bits.
    fn bitwise(&mut self, inst: &Inst, mut rule: dispatch::Rule, count: usize) -> Result<()> {
        let mut values = [(0, 0); 2];
        for (value, &v) in values.iter_mut().zip(&inst.src).take(count) {
            *value = self.get_typed(v)?;
        }
        if values[..count].iter().all(|&(_, ty)| ty == BOOL) {
            let logical = crate::ir_lowering::plan(inst.op as usize).logical;
            rule = dispatch::TABLE[usize::from(logical)][0];
        }
        let ty = i32::from(rule.result);
        let mut args = [0; 2];
        for (arg, &(value, from)) in args.iter_mut().zip(&values).take(count) {
            *arg = self.cast(from, ty, value);
        }
        let id = self.op(rule.opcode.into(), ty, &args[..count]);
        self.store_result(inst, ty, id)
    }

    fn vector_extract(&mut self, inst: &Inst) -> Result<()> {
        ensure!(
            inst.src.len() == 2,
            "Vector extract requires a vector and an index"
        );
        let (vector, ty) = self.get_typed(inst.src[0])?;
        let scalar = ty & !V4;
        let lanes = 1 + ((ty & V4) >> 8);
        ensure!(lanes > 1, "Vector extract on a scalar");
        let id = if let V::Const(index) = inst.src[1] {
            ensure!((0..lanes).contains(&index), "Vector lane out of bounds");
            self.op(81, scalar, &[vector, index as u32])
        } else {
            let index = self.get(inst.src[1], S32)?;
            self.op(77, scalar, &[vector, index])
        };
        self.store_result(inst, scalar, id)
    }

    fn alu_plan(&mut self, inst: &Inst, plan: ops::Plan) -> Result<()> {
        // The offline GPU accessor advertises interlocks and accepts
        // barriers in divergent blocks. Both guarded plans are emitted.
        let mut values = [0; 24];
        let start = usize::from(plan.start);
        let count = usize::from(plan.count);
        for (i, step) in ops::TABLE.steps[start..start + count].iter().enumerate() {
            let [a, b, _, _] = step.args.map(usize::from);
            let data = usize::from(step.data);
            values[i + 1] = match step.op {
                0 => 0, // Comment
                -1 => self.get(*inst.src.get(a).context("Missing ALU source")?, data as i32)?,
                -2 => self.m.ty(data as i32),
                -3 => self.m.decl(22, &[data as u32]),
                -4 => {
                    let scalar = self.m.ty(data as i32);
                    self.m.decl(30, &[scalar, scalar])
                }
                -5 => self.m.constant(U32, data as u32),
                -6 => self.m.constant(F32, f32::from(step.data as i16).to_bits()),
                -7 => self
                    .m
                    .composite(values[data], &step.args.map(|j| values[usize::from(j)])),
                -8 => {
                    let lane = if b == 0 {
                        let width = if inst.base() == op::BALLOT { 4 } else { 2 };
                        ensure!(
                            (0..width).contains(&inst.index),
                            "Invalid component on IR opcode {}",
                            inst.op
                        );
                        inst.index as u32
                    } else {
                        b as u32
                    };
                    self.m.result(81, values[data], &[values[a], lane])
                }
                -9 => self.lane()?,
                -10 => {
                    self.m.cap(data as u32);
                    0
                }
                opcode => self.planned_operation(opcode, step.data, step.args, &values),
            };
        }
        if plan.result != 0 {
            self.store_result(inst, i32::from(plan.result), values[count])?;
        }
        Ok(())
    }

    fn planned_operation(&mut self, opcode: i16, data: u16, args: [u8; 4], values: &[u32]) -> u32 {
        let n = args.iter().take_while(|&&x| x != 0).count();
        let ids = args.map(|x| values[usize::from(x)]);
        let operands = &ids[..n];
        if data == 0 {
            self.m.emit(opcode as u32, operands);
            return 0;
        }
        if matches!(opcode, 347 | 348) {
            self.m.cap(66); // GroupNonUniformShuffleRelative
        }
        let ty = values[usize::from(data & 255)];
        self.selected(opcode as u32, u32::from(data >> 8), ty, operands)
    }

    fn half2(&mut self, inst: &Inst, kind: u32) -> Result<()> {
        let n = if kind < 2 { 2 } else { 3 };
        ensure!(
            inst.src.len() == n + 1,
            "Wrong number of packed half operands"
        );
        let flags = inst.src[n]
            .constant()
            .context("Missing packed half flags")? as u32;
        let mut tags = if inst.src[0] == inst.src[1] {
            half::SAME_NODE
        } else {
            0
        };
        if inst.force_precise {
            tags |= half::FORCE_PRECISE;
        }
        if self.reduced {
            tags |= half::REDUCED_PRECISION;
        }
        let mut raw = [0; 3];
        for (i, &source) in inst.src[..n].iter().enumerate() {
            match source {
                V::Const(bits) => {
                    tags |= 1 << i;
                    raw[i] = bits as u32;
                }
                V::Cbuf(slot, word) => {
                    tags |= 8 << i;
                    raw[i] = (slot as u32) << 27 | word as u32;
                }
                _ => {}
            }
        }
        let mut scratch = [MaybeUninit::uninit(); half::CAPACITY];
        let (steps, result) = half::plan_half(kind, flags, tags, raw, &mut scratch)
            .context("Oversized packed half SPIR-V program")?;
        self.m.cap(9); // Float16
        let mut values = [0; half::CAPACITY + 3];
        values[1] = self.m.decl(22, &[16]);
        values[2] = self.m.decl(23, &[values[1], 2]);
        for (i, step) in steps.iter().enumerate() {
            let [x, y, c, d] = step.args;
            let a = values[usize::from(x)];
            let b = values[usize::from(y)];
            values[i + 3] = match step.op {
                -1 => self.get(inst.src[usize::from(x)], U32)?,
                -2 => self.get(inst.src[2], BOOL)?,
                -3 => self.m.ty(V2 | BOOL),
                -4 => {
                    self.m.cap(22); // Int16
                    self.m.decl(21, &[16, 0])
                }
                -5 => self.m.decl(23, &[a, 2]),
                -6 => {
                    let lo = self.m.literal(b, u32::from(step.data));
                    let hi = self.m.literal(b, u16::from_le_bytes([c, d]).into());
                    self.m.composite(a, &[lo, hi])
                }
                -7 => {
                    // Preserve subnormal values, signed zeroes and NaN payloads.
                    let bits = u32::from(step.data) | (u32::from(c) << 16) | (u32::from(d) << 24);
                    let packed = self.m.constant(U32, bits);
                    self.m.result(124, values[2], &[packed])
                }
                -8 => self.m.result(79, values[2], &[a, b, c.into(), d.into()]),
                -9 => {
                    self.m.decorate(a, NO_CONTRACTION, &[]);
                    0
                }
                opcode => self.planned_operation(opcode, step.data, step.args, &values),
            };
        }
        let packed = self.op(124, U32, &[values[usize::from(result)]]);
        self.store_result(inst, U32, packed)
    }

    // Native three-operand SHFL has a segment mask and a validity result.
    // The two-source IR form used inside shader helpers is a plain subgroup
    // shuffle and takes the template path above.
    fn shuffle_segment(&mut self, inst: &Inst, op: i32) -> Result<()> {
        ensure!((1..=2).contains(&inst.dst.len()), "Missing shuffle output");
        let value = self.get(inst.src[0], F32)?;
        let index = self.get(inst.src[1], U32)?;
        let control = self.get(inst.src[2], U32)?;
        let mask5 = self.m.constant(U32, 31);
        let eight = self.m.constant(U32, 8);
        let index = self.op(199, U32, &[index, mask5]);
        let shifted = self.op(194, U32, &[control, eight]);
        let mask = self.op(199, U32, &[shifted, mask5]);
        let lane = self.lane()?;
        let base = self.op(199, U32, &[lane, mask]);
        let (source, valid) = if op == op::SHUFFLE_UP {
            // Upward shuffles use the lower bound. A subtraction which
            // underflows must also fail the check, hence the signed compare.
            let src = self.op(130, U32, &[lane, index]);
            let signed_src = self.cast(U32, S32, src);
            let signed_base = self.cast(U32, S32, base);
            let valid = self.op(175, BOOL, &[signed_src, signed_base]);
            (src, valid)
        } else {
            let low = self.op(198, U32, &[mask, mask5]);
            let clamp = self.op(199, U32, &[control, low]);
            let limit = self.op(197, U32, &[base, clamp]);
            let src = match op {
                op::SHUFFLE => {
                    let offset = self.op(199, U32, &[index, low]);
                    self.op(197, U32, &[base, offset])
                }
                op::SHUFFLE_DOWN => self.op(128, U32, &[lane, index]),
                _ => self.op(198, U32, &[lane, index]),
            };
            (src, self.op(178, BOOL, &[src, limit]))
        };
        // An invalid lane returns its own value. Keep the subgroup
        // instruction converged even where the source misses the segment.
        let source = self.op(169, U32, &[valid, source, lane]);
        let subgroup = self.m.constant(U32, 3);
        let result = self.op(345, F32, &[subgroup, value, source]);
        self.put(inst.dst[0], F32, result)?;
        if let Some(&predicate) = inst.dst.get(1) {
            self.put(predicate, BOOL, valid)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use V::{Const as C, Local as L};

    fn compute(ops: Vec<Inst>, reduced: bool) -> Result<Vec<u32>> {
        let mut ctx = Context {
            job: serde_json::json!({"reduced": reduced, "debug": false}),
            functions: vec![Function {
                ops,
                ..Function::default()
            }],
            ..Context::default()
        };
        ctx.defs.local = [32, 1, 1];
        emit(&ctx)
    }

    // Parse actual instructions instead of looking for opcodes in arbitrary
    // words. The literals in this test include valid instruction headers.
    fn instructions(words: &[u32]) -> impl Iterator<Item = (u32, &[u32])> {
        let mut rest = &words[5..];
        std::iter::from_fn(move || {
            let &tag = rest.first()?;
            let size = (tag >> 16) as usize;
            assert!((1..=rest.len()).contains(&size));
            let (op, tail) = rest.split_at(size);
            rest = tail;
            Some((tag & 0xffff, &op[1..]))
        })
    }

    #[test]
    fn half_minmax_predicate_nan_and_signed_zero() {
        for i in 0..256 {
            // Cover all four predicate cases, .NAN, lane replication and
            // independent absolute/negative modifiers on each packed input.
            let swizzle = |n: i32| [0, 2, 3][(n % 3) as usize];
            let flags = swizzle(i / 8)
                | ((i >> 5) & 1) << 3
                | ((i >> 6) & 1) << 2
                | swizzle(i / 24) << 4
                | ((i >> 6) & 3) << 6
                | ((i >> 2) & 1) << 15;
            let p = match i & 3 {
                0 => C(-1),
                1 => C(0),
                _ => L(3),
            };
            let words = compute(
                vec![
                    Inst::new(op::COPY, [L(1)], [C(i << 16)]),
                    Inst::new(op::COPY, [L(2)], [C(i | i32::MIN)]),
                    Inst::new(op::COMPARE_EQUAL, [L(3)], [L(1), L(2)]),
                    Inst::new(op::HALF2_MIN_MAX, [L(4)], [L(1), L(2), p, C(flags)]),
                ],
                i % 3 != 0,
            )
            .unwrap();
            let mut min = false;
            let mut max = false;
            let mut nan = 0;
            let mut zero = false;
            for (opcode, args) in instructions(&words) {
                match opcode {
                    12 if args[3] == 79 => min = true,
                    12 if args[3] == 80 => max = true,
                    156 => nan += 1,    // IsNan
                    196 => zero = true, // Compare normalized signless zero bits
                    _ => {}
                }
            }
            assert_eq!((min, max), (i & 3 != 1, i & 3 != 0));
            assert_eq!(nan, if i & 4 == 0 { 0 } else { 2 });
            assert!(zero);
        }
    }

    #[test]
    fn bitwise_predicates_remain_boolean_but_mixed_sources_keep_all_bits() {
        for i in 0..256 {
            let ir = op::BITWISE_AND + (i & 3);
            let mixed = i & 4 != 0;
            let mut ops = vec![
                Inst::new(op::COMPARE_EQUAL, [L(1)], [C(i), C(0)]),
                Inst::new(op::COMPARE_LESS, [L(2)], [C(i), C(128)]),
                Inst::new(op::COPY, [L(3)], [C(i | 0x4000)]),
            ];
            let mut sources = vec![if mixed { L(3) } else { L(1) }];
            if ir != op::BITWISE_NOT {
                sources.push(L(2));
            }
            ops.push(Inst::new(ir, [L(4)], sources));
            let words = compute(ops, false).unwrap();
            let logical = [167, 165, 168, 166][(i & 3) as usize];
            let bitwise = [199, 198, 200, 197][(i & 3) as usize];
            assert_eq!(instructions(&words).any(|(op, _)| op == logical), !mixed);
            assert_eq!(instructions(&words).any(|(op, _)| op == bitwise), mixed);
            assert_eq!(
                instructions(&words).any(|(op, _)| op == 169),
                mixed && ir != op::BITWISE_NOT
            );
        }
    }

    #[test]
    fn scalar_rounding_and_no_contraction() {
        for i in 0..256 {
            let (ir, code) = [
                (op::ADD, 129),
                (op::SUBTRACT, 131),
                (op::MULTIPLY, 133),
                (op::DIVIDE, 136),
            ][(i & 3) as usize];
            let reduced = i & 4 != 0;
            let force = i & 8 != 0;
            let mut inst = Inst::new(
                ir | op::FP32,
                [L(1)],
                [C(0x3f80_0000 | i), C(0x4000_0000 - i)],
            );
            inst.force_precise = force;
            let words = compute(vec![inst], reduced).unwrap();
            let result = instructions(&words).find(|&(op, _)| op == code).unwrap().1[1];
            let decorated =
                instructions(&words).any(|(op, args)| op == 71 && args == [result, NO_CONTRACTION]);
            assert_eq!(decorated, !reduced || force);
        }
    }

    // Execute the integer portion of the emitted shader, stopping at the
    // actual subgroup operations. This checks SPIR-V argument order, mask
    // bits, signedness on underflow and the value returned on a miss.
    fn shuffle_inputs(words: &[u32], lane: u32) -> (u32, bool) {
        let mut values = vec![0u32; words[3] as usize];
        let mut source = None;
        for (op, args) in instructions(words) {
            let read = |n: usize| values[args[n] as usize];
            let result = match op {
                43 => args[2],
                // The only Input is SubgroupLocalInvocationId. The other
                // pointers are Function temporaries for shuffle outputs.
                59 if args[2] == 1 => lane,
                61 => read(2),
                62 => {
                    values[args[0] as usize] = read(1);
                    continue;
                }
                124 => read(2),
                128 => read(2).wrapping_add(read(3)),
                130 => read(2).wrapping_sub(read(3)),
                169 => {
                    if read(2) != 0 {
                        read(3)
                    } else {
                        read(4)
                    }
                }
                175 => u32::from(read(2) as i32 >= read(3) as i32),
                178 => u32::from(read(2) <= read(3)),
                194 => read(2) >> read(3),
                197 => read(2) | read(3),
                198 => read(2) ^ read(3),
                199 => read(2) & read(3),
                345 => {
                    source = Some(read(4));
                    continue;
                }
                339 => return (source.unwrap(), read(3) != 0),
                _ => continue,
            };
            values[args[1] as usize] = result;
        }
        panic!("missing ballot");
    }

    #[test]
    fn shuffle_control_and_ballot_lanes() {
        for i in 0..256 {
            let kind = op::SHUFFLE + (i & 3);
            let mut ballot = Inst::new(op::BALLOT, [L(3)], [L(2)]);
            ballot.index = (i >> 2) & 3;
            let words = compute(
                vec![
                    Inst::new(kind, [L(1), L(2)], [C(1), C(i >> 3), C((i * 31) & 0x1f1f)]),
                    ballot,
                    Inst::new(op::SUBGROUP_BARRIER, [], []),
                ],
                false,
            )
            .unwrap();
            let index = i >> 3;
            let control = (i * 31) & 0x1f1f;
            let mask = control >> 8;
            for lane in 0..32 {
                let base = lane & mask;
                let bound = base | (control & !mask & 31);
                let src = match kind {
                    op::SHUFFLE => base | (index & !mask),
                    op::SHUFFLE_DOWN => lane + index,
                    op::SHUFFLE_UP => lane - index,
                    _ => lane ^ index,
                };
                let valid = if kind == op::SHUFFLE_UP {
                    src >= base
                } else {
                    src <= bound
                };
                let expected = if valid { src } else { lane };
                assert_eq!(
                    shuffle_inputs(&words, lane as u32),
                    (expected as u32, valid)
                );
            }
            assert!(instructions(&words).any(|(op, _)| op == 224));
            let mask = instructions(&words).find(|&(op, _)| op == 339).unwrap().1[1];
            assert!(
                instructions(&words)
                    .any(|(op, args)| op == 81 && args[2..] == [mask, ((i >> 2) & 3) as u32])
            );
        }
    }

    #[test]
    fn reject_missing_operands_and_invalid_components() {
        for op in [op::ADD, op::HALF2_FMA, op::BALLOT, op::VECTOR_EXTRACT] {
            assert!(compute(vec![Inst::new(op, [L(1)], [])], false).is_err());
        }
        let mut unpack = Inst::new(op::UNPACK_HALF2X16, [L(1)], [C(0)]);
        unpack.index = 2;
        assert!(compute(vec![unpack], false).is_err());
    }
}
