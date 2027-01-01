// SPDX-License-Identifier: MIT
//! Replay the Ampere ALU and constant-load plans. Adapted from
//! Ryujinx.Graphics.Shader/Instructions/{InstEmitAmpere,InstEmitAmpereAlu}.cs,
//! copyright (c) Ryujinx Team and Contributors and copyright (c) 2026 seedds.

use super::*;

// Values are part of amp_control::attach_sources' packed header.
#[derive(Clone, Copy, Default)]
enum Kind {
    #[default]
    Register,
    Uniform,
    Immediate,
    Constant,
    Bindless,
}

#[derive(Clone, Copy, Default)]
struct Source {
    kind: Kind,
    value: i32,
    bank: i32,
    neg: bool,
    abs: bool,
}

/// Decode only when the plan requests it. A ray-tracing MOV may replace
/// the entire instruction before the ordinary source form is checked.
fn sources(
    ctx: &mut Ctx,
    op: &Op,
    fields: i32,
    uniform: bool,
    neg: bool,
    abs: bool,
) -> Result<[Source; 3]> {
    let (reg, mask) = if uniform {
        (Kind::Uniform, 63)
    } else {
        (Kind::Register, 255)
    };
    let source = |kind, value, bank, shift: u32| Source {
        kind,
        value,
        bank,
        neg: neg && fields >> shift & 1 != 0,
        abs: abs && fields >> shift & 2 != 0,
    };
    let a = source(reg, (op.lo >> 24) as i32 & mask, 0, 7);
    let c = source(reg, op.hi as i32 & mask, 0, 11);
    let index = fields >> 19 & 255;
    let bank = fields >> 13 & 63;
    let offset = (op.lo >> 38) as i32 & 0xffff;
    let b = match fields >> 3 & 7 {
        0 => source(Kind::Register, index, 0, 9),
        1 => source(Kind::Uniform, index, 0, 9),
        2 => source(Kind::Immediate, (op.lo >> 32) as i32, 0, 9),
        3 => {
            let (bank, offset) = map_c0(ctx, bank, offset)?;
            source(Kind::Constant, offset, bank, 9)
        }
        4 => source(Kind::Bindless, offset, bank, 9),
        _ => {
            let prefix = if uniform { "uniform " } else { "" };
            bail!("{prefix}ALU form {}", op.lo >> 9 & 7)
        }
    };
    Ok(if fields & 64 != 0 {
        [a, c, b]
    } else {
        [a, b, c]
    })
}

#[cold]
fn alu_error(op: &Op, error: i32) -> String {
    let field = |start: u32, end: u32| {
        ((u128::from(op.lo) | (u128::from(op.hi) << 64)) >> start) as u32
            & ((1 << (end - start)) - 1)
    };
    let form = field(9, 12);
    match error {
        1 => "IMAD predicate output",
        2 => "IMAD.WIDE negation",
        3 => "IMAD.HI negation",
        4 => "IDP modifiers",
        5 => "VABSDIFF predicate field or modifiers",
        6 => return format!("I2I form {form}"),
        7 => return format!(
            "I2I with fields 60..63 = {}, 72..75 = {}, 78..90 = {}",
            if form != 4 { field(60, 64) } else { 0 }, field(72, 76), field(78, 91)
        ),
        9 => "FLO predicate output",
        10 => return format!(
            "PLOP3.SIGN with fields 16..23 = 0x{:x}, 40..63 = 0x{:x}, 80 = {}, pd1 = {}, 87..90 = 0x{:x}",
            field(16, 24), field(40, 64), field(80, 81), field(84, 87), field(87, 91)
        ),
        11 => "UP2UR with a merge source or a mask past the predicates",
        12 => "FMUL scale 0",
        13 => "MUFU.F16 RCP64H / RSQ64H",
        14 => return format!("MUFU op {}", field(74, 80)),
        15 => "FRND of a float that is not 16-bit, 32-bit or 64-bit, or to another size",
        16 => "F2F size",
        17 => "F2I 64-bit size",
        18 => "F2I from a float that is neither 16-bit nor 32-bit",
        19 => return format!("F2I to a {}-bit integer", 8 << field(75, 77)),
        20 => "I2F from 64 bits to something other than an F32 or F64",
        21 => "I2F from a 64-bit immediate",
        22 => "I2F size",
        23 => "I2F byte select of a 32-bit source",
        24 => "F2FP bit 72",
        25 => "F2IP form",
        26 => "BF16 half pair",
        27 => return format!("constant load size {}", field(73, 76)),
        28 => return format!(
            "0x582 form (bindless bit {}, size {})", field(91, 92), field(73, 76)
        ),
        29 => "LDC with a bindless bank or the .IL address mode",
        30 => "a 0x80d not of the guard band cull",
        31 => return format!(
            "0x925 form {} outside a covered pixel's or sample index read in a pixel shader",
            field(78, 81)
        ),
        32 => "BF16 .F32 source swizzle",
        41 => "HMNMX2 .F32 / .XORSIGN",
        42 => "HMNMX2 .BF16 .FTZ",
        _ => return format!("Unknown Ampere ALU error {error}"),
    }
    .to_owned()
}

/// A stage may use several 256-byte push blocks, encoded as banks 24..31.
/// Compute C0 reads instead follow the job's ordered NVN2 descriptor ranges.
pub(super) fn map_c0(ctx: &mut Ctx, bank: i32, offset: i32) -> Result<(i32, i32)> {
    if bank > 24 {
        ensure!(
            (offset as u32) < 256,
            "stage buffer bank c[{bank}] read at 0x{offset:x}, past its push block"
        );
        return Ok((24, (bank - 24) * 256 + offset));
    }
    if bank != 0 {
        return Ok((bank, offset));
    }

    if ctx.amp_ranges.is_none() {
        let rows = match ctx.job["nvn2_cs"].as_array() {
            Some(raw) => {
                let layout = raw
                    .iter()
                    .map(crate::cli::integer)
                    .collect::<Result<Vec<_>>>()?;
                crate::amp_control::ranges(&layout)
            }
            _ => Vec::new(),
        };
        ctx.amp_ranges = Some(rows);
    }
    for row in ctx
        .amp_ranges
        .as_deref()
        .unwrap_or_default()
        .as_chunks::<4>()
        .0
    {
        if (row[0]..row[1]).contains(&offset) {
            let adjusted = offset.wrapping_add(row[3]);
            return Ok(match row[2] {
                -1 => bail!("compute uniform slot {}, past the host's 16", adjusted >> 4),
                -2 => bail!(
                    "compute acceleration structure slot {}, past the host's 32",
                    adjusted >> 3
                ),
                -3 => {
                    ctx.resources.acceleration(adjusted >> 3);
                    (0, 0x900 + adjusted)
                }
                mapped => (mapped, adjusted),
            });
        }
    }
    Ok((bank, offset))
}

/// LDC.IS and .ISL can index only a bank used by the shader or its own
/// constant segment. The host does not populate dynamically addressed C0.
/// Scan once per program. Other shaders must not acquire extra bindings or
/// fail a descriptor check for an instruction suppressed by an inverted PT.
pub(super) fn prepare(ctx: &mut Ctx, decoded: &crate::decode_native::Decoded) -> Result<()> {
    let ops = || {
        decoded
            .functions
            .iter()
            .flat_map(|function| &function.blocks)
            .flat_map(|block| &block.ops)
    };
    ctx.amp_bank_refs.clear();
    ctx.amp_banks = None;
    if ops().any(|op| op.lo & 0xfff == 0xb82 && op.hi & (1 << 27 | 1 << 15) == 1 << 15) {
        ctx.amp_bank_refs.extend(ops().filter_map(|op| {
            (op.reads_constant_bank() && op.hi & (1 << 27) == 0)
                .then_some(((op.lo >> 54) as i32 & 31, i32::from((op.lo >> 38) as i16)))
        }));
    }
    Ok(())
}

// Resolve on first use: mapping a C0 reference can allocate an acceleration
// structure. Doing that before preceding instructions changes binding IDs.
fn runtime_banks(ctx: &mut Ctx, bank: i32) -> Result<u32> {
    let base = if let Some(mask) = ctx.amp_banks {
        mask
    } else {
        let mut mask = 1u32 << 1;
        for (slot, offset) in std::mem::take(&mut ctx.amp_bank_refs) {
            let (mapped, _) = map_c0(ctx, slot, offset)?;
            mask |= 1u32 << mapped;
        }
        ctx.amp_banks = Some(mask & !1);
        mask
    };
    Ok((base | 1 << bank) & !1)
}

// NVN2 bindless constants use a 45-bit handle address in units of 16
// bytes. Keep the carry and mask explicit so the storage pass can trace
// the address back to the two uniform registers or their defining loads.
fn bindless(ctx: &mut Ctx, ur: i32, index: V, offset: i32) -> V {
    if ur == 63 {
        return V::Const(0);
    }
    let lo = reg(ur, 3);
    let hi = reg(ur + 1, 3);
    let base_lo = ctx.add(op::SHIFT_LEFT, [lo, V::Const(4)]);
    let upper = ctx.add(op::SHIFT_LEFT, [hi, V::Const(4)]);
    let lower = ctx.add(op::SHIFT_RIGHT_U32, [lo, V::Const(28)]);
    let combined = ctx.add(op::BITWISE_OR, [upper, lower]);
    let base_hi = ctx.add(op::BITWISE_AND, [combined, V::Const(0x1ffff)]);
    let add = ctx.add(op::ADD, [index, V::Const(offset)]);
    let sum = ctx.add(op::ADD, [base_lo, add]);
    let overflow = ctx.add(op::COMPARE_LESS_U32, [sum, base_lo]);
    let carry = ctx.add(op::CONDITIONAL_SELECT, [overflow, V::Const(1), V::Const(0)]);
    let high = ctx.add(op::ADD, [base_hi, carry]);
    ctx.load(storage::GLOBAL_MEMORY, [sum, high])
}

impl Source {
    fn read(self, ctx: &mut Ctx) -> Result<V> {
        Ok(match self.kind {
            Kind::Register => gpr(self.value),
            Kind::Uniform => reg(self.value, 3),
            Kind::Immediate => V::Const(self.value),
            Kind::Bindless => bindless(ctx, self.bank, V::Const(0), self.value),
            Kind::Constant => {
                ensure!(self.value & 3 == 0, "unaligned constant buffer operand");
                V::Cbuf(self.bank, self.value >> 2)
            }
        })
    }

    fn high(self, ctx: &mut Ctx) -> V {
        match self.kind {
            Kind::Register if self.value == 255 => V::Const(0),
            Kind::Uniform if self.value == 63 => V::Const(0),
            Kind::Register => gpr(self.value + 1),
            Kind::Uniform => reg(self.value + 1, 3),
            Kind::Immediate => V::Const(self.value >> 31),
            Kind::Bindless => bindless(ctx, self.bank, V::Const(0), self.value + 4),
            Kind::Constant => V::Cbuf(self.bank, (self.value >> 2) + 1),
        }
    }

    fn float(self, ctx: &mut Ctx, fp: i32) -> Result<V> {
        let value = if fp == op::FP64 {
            // Only the high word of a double immediate is encoded.
            let (lo, hi) = match self.kind {
                Kind::Immediate => (V::Const(0), V::Const(self.value)),
                _ => (self.read(ctx)?, self.high(ctx)),
            };
            ctx.add(op::PACK_DOUBLE2X32, [lo, hi])
        } else {
            self.read(ctx)?
        };
        Ok(fp::abs_neg(ctx, value, self.abs, self.neg, fp))
    }
}

pub(super) fn prmt_sources(ctx: &mut Ctx, op: &Op, uniform: bool, fields: i32) -> Result<[V; 3]> {
    let [a, b, c] = sources(ctx, op, fields, uniform, true, true).map_err(|e| afail(op, e))?;
    if op.hi >> 8 & 7 == 7 {
        return Err(afail(op, "PRMT mode 7"));
    }
    Ok([
        a.read(ctx).map_err(|e| afail(op, e))?,
        b.read(ctx).map_err(|e| afail(op, e))?,
        c.read(ctx).map_err(|e| afail(op, e))?,
    ])
}

pub(super) fn emit(ctx: &mut Ctx, op: &Op, plan: &[i32]) -> Result<()> {
    match op.emitter {
        "ANop" => return Ok(()),
        "AUnsupported" => bail!(
            "Ampere instruction {:03x} at 0x{:x} ({:016x}{:016x}) is not implemented",
            op.lo & 0xfff,
            op.pc,
            op.hi,
            op.lo
        ),
        "EmitAmpereAlu" => (),
        other => bail!("Invalid Ampere ALU emitter {other}"),
    }
    let Some((&header, rest)) = plan.split_first() else {
        bail!("Empty Ampere ALU plan");
    };
    let (steps, tail) = rest.as_chunks::<2>();
    ensure!(
        tail.is_empty() && steps.len() < 160,
        "Invalid Ampere ALU plan"
    );
    // Most ALU operations only use a handful of slots. Avoid clearing the
    // full scratch array for the long packed-half and permutation plans.
    if steps.len() < 16 {
        replay(ctx, op, header, steps, &mut [V::Undef; 16])
    } else {
        replay(ctx, op, header, steps, &mut [V::Undef; 160])
    }
    .map_err(|e| afail(op, e))
}

/// The ALU planner serializes positive IR opcodes and negative replay
/// actions as one pair per output slot. Slot zero means "no input".
fn replay(ctx: &mut Ctx, op: &Op, header: i32, steps: &[[i32; 2]], v: &mut [V]) -> Result<()> {
    let uniform = header & 1 != 0;
    let dst = |rd| reg(rd, if uniform { 3 } else { 1 });
    let mut src = if header & 2 != 0 {
        sources(ctx, op, header, uniform, true, header & 4 == 0)?
    } else {
        [Source::default(); 3]
    };
    let mut second = V::Undef;
    let mut banks = None;
    for (i, &[step, arg]) in steps.iter().enumerate() {
        let [a, b, c, d] = arg.to_le_bytes().map(usize::from);
        v[i + 1] = match step {
            -1 => V::Const(arg),
            -2 => src[a].read(ctx)?,
            -3 => src[a].high(ctx),
            -4 => src[a].float(ctx, op::FP32)?,
            -5 => src[a].float(ctx, op::FP64)?,
            -6 => gpr(arg),
            -7 => reg(arg & 7, if arg & 8 != 0 { 4 } else { 2 }),
            -8 => {
                ctx.copy(dst(b as i32), v[a]);
                continue;
            }
            -9 => {
                if b != 7 {
                    ctx.copy(reg(b as i32, if uniform { 4 } else { 2 }), v[a]);
                }
                continue;
            }
            -10 => bail!("{}", alu_error(op, arg)),
            -12 | -13 => {
                let lut = d as i32 | (i32::from(step == -13) << 8);
                int::lop3(ctx, lut, v[a], v[b], v[c])
            }
            -14 => fp::flush_signed(ctx, v[a]),
            -15 => fp::saturate(ctx, v[a], op::FP32),
            -16 => fp::apply_fmz(ctx, v[a], v[b], v[c], v[d]),
            -17 => fp::add_rounded(ctx, c as i32, v[a], v[b]),
            -18 => fp::deferred(ctx, v[a], 1 | (b as i32) << 1 | (c as i32) << 2),
            -19 => fp::multiply_rounded(ctx, d as i32, v[a], v[b], (c != 0).then_some(v[c])),
            -20 => fp::fma_rounded(ctx, d as i32, v[a], v[b], v[c]),
            -21 => {
                fp::set_dest(ctx, v[a], (op.lo >> 16) as u8 as i32, true);
                continue;
            }
            -22 => fp::minmax(ctx, v[a], v[b], v[c]),
            -23 => {
                let (first, other) = fp::flush_compare(ctx, v[a], v[b]);
                second = other;
                first
            }
            -24 => second,
            -25 => fp::compare(
                ctx,
                c as i32,
                v[a],
                v[b],
                if d == 0 { op::FP32 } else { op::FP64 },
            ),
            -27 => fp::indexed(ctx, op::UNPACK_DOUBLE2X32, 1, [v[a]]),
            -28 => fp::indexed(ctx, op::UNPACK_HALF2X16, i32::from(b != 0), [v[a]]),
            -29 => fp::abs_neg(ctx, v[a], src[1].abs, src[1].neg, op::FP32),
            -35 => {
                ctx.copy(v[a], v[b]);
                continue;
            }
            -36 => {
                if let Some(value) = crate::ray::relocate(ctx, op)? {
                    ctx.copy(dst(arg), value);
                    return Ok(());
                }
                continue;
            }
            -37 => {
                if ctx.defs.stage != if arg == 30 { 1 } else { 5 } {
                    bail!("{}", alu_error(op, arg));
                }
                continue;
            }
            -38 => {
                let input = if arg == 3 {
                    io::SAMPLE_ID
                } else {
                    io::HELPER_INVOCATION
                };
                ctx.load(storage::INPUT, [V::Const(input)])
            }
            -39 => reg(arg, 3),
            -40 => {
                let (bank, offset) = map_c0(ctx, arg >> 16, arg & 65535)?;
                second = V::Const(offset);
                V::Const(bank)
            }
            -41 => {
                banks = Some(runtime_banks(ctx, arg)?);
                continue;
            }
            -42 => mem::load_constant(ctx, v[a], v[b], banks),
            -43 => bindless(ctx, b as i32 & 63, v[a], arg >> 14),
            -51 => {
                src = sources(ctx, op, header, false, false, false)?;
                continue;
            }
            ..=0 => bail!("Invalid Ampere ALU action {step}"),
            _ if d != 0 => ctx.add(step, [v[a], v[b], v[c], v[d]]),
            _ if c != 0 => ctx.add(step, [v[a], v[b], v[c]]),
            _ if b != 0 => ctx.add(step, [v[a], v[b]]),
            _ => ctx.add(step, [v[a]]),
        };
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode_native::{Block, Function};

    fn ampere(lo: u64, hi: u64) -> Op {
        Op {
            ampere: true,
            emitter: "EmitAmpereAlu",
            lo: lo | 7 << 12,
            hi: hi | 0x000f_ea00_0000_0000,
            ..Op::default()
        }
    }

    fn apply(ctx: &mut Ctx, op: Op) -> Result<()> {
        let packet = crate::emit_batch::build(&[op.plan_input()]).unwrap();
        super::super::emit(ctx, &op, &packet[2..])
    }

    fn mix(hash: &mut u64, value: i32) {
        *hash = (*hash ^ u64::from(value as u32)).wrapping_mul(1_099_511_628_211);
    }

    fn random(state: &mut u64) -> u64 {
        *state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        *state
    }

    // Exercise the same reference captures as amp_control on the production
    // decoder and mapper, including flags, delayed reads and error classes.
    #[test]
    fn source_and_layout_reference() {
        let mut ctx = Ctx::default();
        let (mut seed, mut hash) = (91, 0);
        for i in 0..8192 {
            let uniform = i & 8 != 0;
            let op = Op {
                lo: (random(&mut seed) & !4095)
                    | ((i & 7) << 9)
                    | if uniform { 0x090 } else { 0x020 },
                hi: random(&mut seed),
                ..Op::default()
            };
            let mut fields = [2 | i32::from(uniform)];
            crate::amp_control::attach_sources(op.lo, op.hi, &mut fields);
            match sources(&mut ctx, &op, fields[0], uniform, i & 16 != 0, i & 32 != 0) {
                Ok(triple) => {
                    for s in triple {
                        for item in [
                            s.kind as i32,
                            s.value,
                            s.bank,
                            i32::from(s.neg),
                            i32::from(s.abs),
                        ] {
                            mix(&mut hash, item);
                        }
                    }
                }
                Err(e) => mix(
                    &mut hash,
                    if e.to_string().contains("ALU form") {
                        -1
                    } else {
                        -2
                    },
                ),
            }
        }
        assert_eq!(hash, 2_603_566_707_458_488_964);
        seed = 37;
        hash = 0;
        for i in 0..512 {
            let layout: Vec<_> = (0..i % 16)
                .map(|j| {
                    let limit = match j {
                        3 => 3500,
                        4 | 7..=13 => 256,
                        _ => 30,
                    };
                    (random(&mut seed) >> 32) % limit
                })
                .collect();
            ctx.job = serde_json::json!({"nvn2_cs": layout});
            ctx.amp_ranges = None;
            for offset in (-1..3600).step_by(7) {
                match map_c0(&mut ctx, 0, offset) {
                    Ok((bank, value)) => {
                        mix(&mut hash, bank);
                        mix(&mut hash, value);
                    }
                    Err(e) => mix(
                        &mut hash,
                        if e.to_string().contains("uniform") {
                            -1
                        } else {
                            -2
                        },
                    ),
                }
            }
        }
        assert_eq!(hash, 13_879_368_520_434_007_127);
    }

    #[test]
    fn dynamic_bank_masks_cover_all_functions_and_exclude_driver_bank() {
        let fun = |ops| Function {
            blocks: vec![Block {
                ops,
                ..Block::default()
            }],
            ..Function::default()
        };
        for i in 0..512 {
            let bank = i % 32;
            let other = (i / 4 + 9) % 32;
            let ldc = ampere(0xb82 | bank << 54, 2 << 14 | 4 << 9);
            let cb = ampere(0xa02 | other << 54, 0);
            let indirect = ampere(0xa02 | 4 << 54, 1 << 27);
            let mut decoded = Decoded {
                functions: vec![fun(vec![ldc]), fun(vec![cb, indirect])],
                ..Decoded::default()
            };
            let mut ctx = Ctx::default();
            prepare(&mut ctx, &decoded).unwrap();
            let expected = (2u32 | (1 << bank.min(24)) | (1 << other.min(24))) & !1;
            assert!(ctx.amp_banks.is_none());
            apply(&mut ctx, ldc).unwrap();
            assert_eq!(ctx.amp_banks, Some(expected));
            let loads = ctx
                .ops
                .iter()
                .filter(|i| i.op == op::LOAD && i.storage == storage::CONSTANT_BUFFER)
                .count();
            assert_eq!(loads, (expected | (1 << bank & !1)).count_ones() as usize);

            decoded.functions[0].blocks[0].ops[0].lo |= 1 << 15;
            let mut skipped = Ctx::default();
            prepare(&mut skipped, &decoded).unwrap();
            assert!(skipped.amp_banks.is_none());
        }
    }

    #[test]
    fn dynamic_ldc_defers_binding_until_the_first_read() {
        for i in 0..256 {
            let slot = i % 32;
            let ldc = ampere(0xb82 | (1 << 54), (2 << 14) | (4 << 9));
            let acceleration = ampere(0xa02 | ((16 + 8 * slot) << 38), 0);
            let decoded = Decoded {
                functions: vec![Function {
                    blocks: vec![Block {
                        ops: vec![ldc, acceleration],
                        ..Block::default()
                    }],
                    ..Function::default()
                }],
                ..Decoded::default()
            };
            let mut ctx = Ctx {
                job: serde_json::json!({ "nvn2_cs": [0, 0, 0, 272, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0] }),
                ..Ctx::default()
            };
            prepare(&mut ctx, &decoded).unwrap();
            assert!(ctx.resources.acceleration_structures.is_empty());
            let preceding = 1 + (i / 32) as i32;
            for index in 0..preceding {
                ctx.resources.constant(2 + index);
            }
            apply(&mut ctx, ldc).unwrap();
            assert_eq!(
                ctx.resources.acceleration_structures[&(slot as i32)].0,
                preceding + 1
            );
            assert!(ctx.amp_bank_refs.is_empty());
            assert_eq!(runtime_banks(&mut ctx, 0).unwrap(), 2);
        }
    }

    #[test]
    fn only_driver_bank_reads_validate_the_descriptor_layout() {
        for i in 0..256u64 {
            let mut ctx = Ctx {
                job: serde_json::json!({ "nvn2_cs": [i, "3"] }),
                ..Ctx::default()
            };
            let offset = (4 * i) << 38;
            apply(&mut ctx, ampere(0xa02 | offset | (3 << 54), 0xf00)).unwrap();
            assert!(ctx.amp_ranges.is_none());
            let err = apply(&mut ctx, ampere(0xa02 | offset, 0xf00)).unwrap_err();
            assert_eq!(
                err.to_string(),
                "InvalidOperationException: An element of type 'String' cannot be converted to a 'System.Int32'."
            );
        }
    }

    fn scalar(ops: &[Inst], values: &mut std::collections::HashMap<V, i32>) {
        for inst in ops {
            let mut args = [0; 4];
            for (arg, src) in args.iter_mut().zip(&inst.src) {
                *arg = src.constant().unwrap_or_else(|| values[src]);
            }
            let result = match inst.base() {
                op::COPY => args[0],
                op::CONDITIONAL_SELECT => {
                    if args[0] != 0 {
                        args[1]
                    } else {
                        args[2]
                    }
                }
                op::ABSOLUTE => args[0] & i32::MAX,
                op::FUSED_MULTIPLY_ADD => {
                    let [a, b, c, _] = args.map(|x| f32::from_bits(x as u32));
                    a.mul_add(b, c).to_bits() as i32
                }
                _ => crate::folding::evaluate(inst.op, args).unwrap(),
            };
            values.insert(inst.dst[0], result);
        }
    }

    #[test]
    fn bindless_constant_addresses_keep_the_carry_and_drop_the_size_bits() {
        let mut seed = 53;
        for i in 0..512 {
            let ur = i & 63;
            let handle = random(&mut seed);
            let index = random(&mut seed) as i32;
            let offset = i * 2049 - 524288;
            let mut ctx = Ctx::default();
            let value = bindless(&mut ctx, ur, gpr(0), offset);
            if ur == 63 {
                assert_eq!(value, V::Const(0));
                assert!(ctx.ops.is_empty());
                continue;
            }
            let high = if ur == 62 { 0 } else { (handle >> 32) as i32 };
            let mut values = std::collections::HashMap::from([
                (V::Reg(ur, 3), handle as i32),
                (V::Reg(ur + 1, 3), high),
                (gpr(0), index),
            ]);
            let (load, arithmetic) = ctx.ops.split_last().unwrap();
            scalar(arithmetic, &mut values);
            assert_eq!((load.op, load.storage), (op::LOAD, storage::GLOBAL_MEMORY));
            assert_eq!(load.dst, [value]);
            let lo = values[&load.src[0]] as u32;
            let hi = values[&load.src[1]] as u32;
            let base = ((handle & u64::from(u32::MAX)) | ((high as u64) << 32)) & ((1 << 45) - 1);
            assert_eq!(
                u64::from(lo) | u64::from(hi) << 32,
                (base << 4) + u64::from(index.wrapping_add(offset) as u32)
            );
        }
    }

    // The pinned translator wrote R4 to workgroup memory after each of
    // these MOV / IADD3 / IMAD / FADD / FMUL / FFMA sequences. Evaluate
    // just the emitted scalar IR so the test is independent of SPIR-V IDs.
    #[test]
    fn scalar_stores_match_pinned_shaders() {
        let mut hash = 0;
        for i in 0..64 {
            let (a, b, c) = (0x4012_3456 + i, 0x3f16_1718 - i, 0xc000_ff00 + i);
            let flags = (63 << 17) | 3 | ((i & 3) << 8);
            for (lo, hi) in [
                (0x210 | (1 << 24) | (2 << 32), flags),
                (0x810 | (1 << 24) | (b << 32), flags),
                (0x224 | (1 << 24) | (2 << 32), flags),
                (0x824 | (1 << 24) | (b << 32), flags),
                (0x221 | (1 << 24) | (2 << 32), flags),
                (0x820 | (1 << 24) | (b << 32), 4 << 20),
                (0x223 | (1 << 24) | (2 << 32), flags),
                (0x802 | (c << 32), 0xf00),
            ] {
                let mut ctx = Ctx::default();
                for (rd, value) in [(1, a), (2, b), (3, c)] {
                    apply(&mut ctx, ampere(0x802 | rd << 16 | value << 32, 0xf00)).unwrap();
                }
                apply(&mut ctx, ampere(lo | (4 << 16), hi)).unwrap();
                let mut values = std::collections::HashMap::new();
                scalar(&ctx.ops, &mut values);
                mix(&mut hash, values[&gpr(4)]);
            }
        }
        assert_eq!(hash, 8_229_743_996_483_484_787);
    }

    // Match the complete Ampere diagnostic from each failed synthetic job,
    // including instruction address, raw words and error precedence.
    #[test]
    fn rejected_forms_match_pinned_diagnostics() {
        let mut hash = 0;
        for i in 0..256 {
            let (lo, hi) = match i % 7 {
                0 => (0x20, 0),
                1 => (0x220, 0),
                2 => (0x224, 0),
                3 => (0x216, 7 << 8),
                4 => (0x90, 0),
                5 => (0x925, 3 << 14),
                _ => (0xa02 | (25 << 54) | ((256 + i) << 38), 0xf00),
            };
            let mut op = ampere(lo | i << 16, hi);
            if i % 7 == 3 {
                op.emitter = "EmitLongMove";
            }
            let error = apply(&mut Ctx::default(), op).unwrap_err();
            for byte in error.to_string().bytes() {
                mix(&mut hash, i32::from(byte));
            }
        }
        assert_eq!(hash, 11_237_983_586_127_364_639);
    }
}
