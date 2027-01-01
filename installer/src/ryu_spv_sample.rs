// SPDX-License-Identifier: MIT
//! The Rust sample planner owns opcode choice, source order and both image
//! operand encodings. The managed adapter consumes the plan against the
//! existing AST, coordinate cache and SPIR-V instruction pool.
use crate::{hash, pinned};
use anyhow::{Context, Result, ensure};
use std::{fs, io::Write, path::Path};

const ROOT: &str = "dm/third_party/ryujinx/src";
const FIRST: &str = "        private static bool IsFiniteNonNanConstAst(";
const AFTER: &str = "        private static OperationResult GenerateVectorExtract(";
const REGION: &str = "415f8953ac1103535ca1b6a7f2187bae37b21e1fb1f84db7b5de20d91a278f2f";

const EMITTER: &str = r#"using System;
using static Spv.Specification;

namespace Spv.Generator
{
    public partial class Module
    {
        public Instruction EmitSample(Op opcode, Instruction type, Instruction image, Instruction coordinate,
            Instruction extra, ImageOperandsMask mask, ReadOnlySpan<Instruction> operands)
        {
            Instruction result = NewInstruction(opcode, GetNewId(), type);
            result.AddOperand(image);
            result.AddOperand(coordinate);
            if (extra != null) result.AddOperand(extra);
            if (mask != (ImageOperandsMask)int.MaxValue)
            {
                result.AddOperand(mask);
                result.AddOperand(operands);
            }
            AddToFunctionDefinitions(result);
            return result;
        }
    }
}
"#;

const BRIDGE: &str = r#"        private readonly record struct SamplePlan(ulong Sources, uint ConstantOrder, uint DynamicOrder,
            byte Opcode, byte Dimensions, byte Width, byte Scalar, byte Actions, byte Extra,
            byte ConstantMask, byte DynamicMask, byte CacheTag);

        [System.Runtime.InteropServices.DllImport("feo_ryu"), System.Runtime.InteropServices.SuppressGCTransition]
        private static extern int feo_ryu_spv_sample(SamplerType sampler, TextureFlags flags,
            int fragment, out SamplePlan plan, int bytes);
        [System.Runtime.InteropServices.DllImport("feo_ryu"), System.Runtime.InteropServices.SuppressGCTransition]
        private static extern int feo_ryu_spv_query(SamplerType sampler, int index, int samples);
        [System.Runtime.InteropServices.DllImport("feo_ryu"), System.Runtime.InteropServices.SuppressGCTransition]
        private static extern int feo_ryu_spv_proof(Instruction inst, int lo, int hi);

        public static bool IsProvablyNonNanAst(CodeGenContext context, IAstNode node, int depth = 0)
        {
            if (depth > 8) return false;
            if (node is AstOperand leaf)
            {
                if (leaf.Type == OperandType.Constant)
                    return !float.IsNaN(BitConverter.Int32BitsToSingle(leaf.Value));
                return leaf.Type == OperandType.LocalVariable && leaf.VarType == AggregateType.FP32 &&
                    context.IsNonNanLocal(leaf);
            }
            if (node is not AstOperation op) return false;
            int lo = 0x7fc00000, hi = 0x7fc00000;
            if (op.Inst == (Instruction.FP32 | Instruction.Clamp) &&
                op.GetSource(1) is AstOperand { Type: OperandType.Constant } lower &&
                float.IsFinite(BitConverter.Int32BitsToSingle(lower.Value)) &&
                op.GetSource(2) is AstOperand { Type: OperandType.Constant } upper)
            {
                lo = lower.Value;
                hi = upper.Value;
            }
            int mask = feo_ryu_spv_proof(op.Inst, lo, hi);
            if (mask < 0) return false;
            for (int i = 0; mask != 0; i++, mask >>= 1)
                if ((mask & 1) != 0 && !IsProvablyNonNanAst(context, op.GetSource(i), depth + 1))
                    return false;
            return true;
        }

        [System.Runtime.CompilerServices.InlineArray(4)]
        private struct SampleKey { private object _first; }
        [System.Runtime.CompilerServices.InlineArray(4)]
        private struct SampleVector { private SpvInstruction _first; }
        [System.Runtime.CompilerServices.InlineArray(14)]
        private struct SampleSlots { private SpvInstruction _first; }

        private static OperationResult GenerateTextureSample(CodeGenContext context, AstOperation operation)
        {
            const int Vector = 1, BiasBuffer = 2, Wrap = 4, SplitGather = 8, ConflictingOffsets = 16;
            var texOp = (AstTextureOperation)operation;
            int srcIndex = 0;
            SpvInstruction Src(AggregateType type) => context.Get(type, texOp.GetSource(srcIndex++));
            var declaration = context.Samplers[texOp.GetTextureSetAndBinding()];
            var image = GenerateSampledImageLoad(context, texOp, declaration, ref srcIndex);
            int status = feo_ryu_spv_sample(texOp.Type, texOp.Flags,
                context.Definitions.Stage == ShaderStage.Fragment ? 1 : 0, out SamplePlan p,
                System.Runtime.CompilerServices.Unsafe.SizeOf<SamplePlan>());
            if (status < 0) throw new InvalidOperationException("Invalid native texture sample ABI");
            if (status == 0) throw new ArgumentException($"Invalid sampler type \"{texOp.Type}\".");
            int dim = p.Dimensions, count = p.Width;
            var scalar = (AggregateType)p.Scalar;

            SpvInstruction Coordinates()
            {
                bool clean = false;
                if (scalar == AggregateType.FP32)
                    for (int i = 0; i < dim && !clean; i++)
                        clean = !IsProvablyNonNanAst(context, texOp.GetSource(srcIndex + i));

                SampleKey parts = default;
                bool cache = clean && p.CacheTag != 0;
                for (int i = 0; cache && i < count; i++)
                {
                    parts[i] = texOp.GetSource(srcIndex + i) switch
                    {
                        AstOperand { Type: OperandType.LocalVariable } local => local,
                        AstOperand { Type: OperandType.Constant } literal => literal.Value,
                        _ => null,
                    };
                    cache = parts[i] != null;
                }
                var key = ((int)p.CacheTag, parts[0], parts[1], parts[2], parts[3]);
                if (cache && context.TryGetSanitizedTexCoords(key, out var cached))
                {
                    srcIndex += count;
                    return cached;
                }

                int epoch = context.SpvBlockEpoch;
                SampleVector elems = default;
                for (int i = 0; i < dim; i++) elems[i] = Src(scalar);
                if (dim != count)
                {
                    // Preserve the relative order of type and source allocations.
                    if (clean) elems[dim] = context.ConvertSToF(context.TypeFP32(), Src(AggregateType.S32));
                    else
                    {
                        var layer = Src(AggregateType.S32);
                        elems[dim] = scalar == AggregateType.FP32 ? context.ConvertSToF(context.TypeFP32(), layer) : layer;
                    }
                }
                int lanes = clean ? dim : count;
                var fp = clean ? context.TypeFP32() : null;
                var type = lanes > 1
                    ? context.TypeVector(scalar == AggregateType.S32 ? context.TypeS32() : fp ?? context.TypeFP32(), lanes)
                    : fp;
                var value = lanes > 1 ? context.CompositeConstruct(type, elems[..lanes]) : elems[0];
                if (!clean) return value;

                var zero = context.Constant(fp, 0f);
                if (lanes > 1)
                {
                    SampleVector zeros = default;
                    for (int i = 0; i < lanes; i++) zeros[i] = zero;
                    zero = context.ConstantComposite(type, zeros[..lanes]);
                }
                var mask = lanes > 1 ? context.TypeVector(context.TypeBool(), lanes) : context.TypeBool();
                value = context.Select(type, context.IsNan(mask, value), zero, value);
                if (dim != count)
                {
                    // The converted integer layer cannot be NaN.
                    for (int i = 0; i < dim; i++) elems[i] = dim > 1 ? context.CompositeExtract(fp, value, i) : value;
                    value = context.CompositeConstruct(context.TypeVector(fp, count), elems[..count]);
                }
                if (cache && context.SpvBlockEpoch == epoch) context.SetSanitizedTexCoords(key, value);
                return value;
            }

            SpvInstruction pCoords = Coordinates();
            if ((p.Actions & BiasBuffer) != 0) pCoords = BiasBufferImageCoordinate(context, texOp, pCoords);
            if ((p.Actions & Wrap) != 0)
            {
"#;

const OPERANDS: &str = r#"            }

            const int Dref = 1, Dx = 2, Dy = 3, Sample = 4, Level = 5, Offset0 = 6,
                Bias = 10, Component = 11, Zero = 12, Quad = 13;
            SampleSlots slots = default;
            bool constant = true;
            for (ulong order = p.Sources; order != 0; order >>= 4)
            {
                int slot = (int)(order & 15);
                switch (slot)
                {
                    case Dref: case Bias: slots[slot] = Src(AggregateType.FP32); break;
                    case Sample: case Component: slots[slot] = Src(AggregateType.S32); break;
                    case Level: slots[slot] = Src(scalar); break;
                    case Zero: slots[slot] = context.Constant(context.TypeFP32(), 0f); break;
                    default:
                        bool grad = slot == Dx || slot == Dy;
                        bool literal = !grad;
                        SampleVector v = default;
                        for (int i = 0; i < dim; i++)
                        {
                            v[i] = Src(grad ? AggregateType.FP32 : AggregateType.S32);
                            literal &= v[i].Opcode == Op.OpConstant;
                        }
                        if (!grad) constant &= literal;
                        if (dim == 1) slots[slot] = v[0];
                        else
                        {
                            var t = context.TypeVector(grad ? context.TypeFP32() : context.TypeS32(), dim);
                            slots[slot] = literal ? context.ConstantComposite(t, v[..dim]) : context.CompositeConstruct(t, v[..dim]);
                        }
                        break;
                }
            }

            var operandMask = (ImageOperandsMask)(constant ? p.ConstantMask : p.DynamicMask);
            SampleSlots operands = default;
            int used = 0;
            for (uint order = constant ? p.ConstantOrder : p.DynamicOrder; order != 0; order >>= 4)
            {
                int slot = (int)(order & 15);
                if (slot == Quad)
                {
                    var array = context.TypeArray(context.TypeVector(context.TypeS32(), 2), context.Constant(context.TypeU32(), 4));
                    slots[Quad] = context.ConstantComposite(array, slots[Offset0..Bias]);
                }
                operands[used++] = slots[slot];
            }
            bool vector = (p.Actions & Vector) != 0;
            var resultType = vector ? context.TypeVector(context.TypeFP32(), 4) : context.TypeFP32();
            if (scalar == AggregateType.S32) image = context.Image(declaration.ImageType, image);

            bool split = !constant && (p.Actions & SplitGather) != 0;
            SampleVector texels = default;
            SpvInstruction result = null;
            for (int i = 0; i < (split ? 4 : 1); i++)
            {
                if (split)
                {
                    if (i != 0 && (p.Actions & ConflictingOffsets) != 0) throw new IndexOutOfRangeException();
                    operands[used] = slots[Offset0 + i];
                }
                result = context.EmitSample((Op)p.Opcode, resultType, image, pCoords, slots[p.Extra],
                    operandMask, operands[..(used + (split ? 1 : 0))]);
                if (split) texels[i] = context.CompositeExtract(context.TypeFP32(), result, 3);
            }
            if (split) result = context.CompositeConstruct(resultType, texels[..]);
            var color = vector ? texOp.GetVectorType(AggregateType.FP32) : AggregateType.FP32;
            return new OperationResult(color, vector ? GetSwizzledResult(context, result, color, texOp.Index) : result);
        }

"#;

const SIZE: &str = r#"        private static OperationResult GenerateTextureQuerySamples(CodeGenContext context, AstOperation operation)
            => GenerateImageQuery(context, (AstTextureOperation)operation, true);

        private static OperationResult GenerateTextureQuerySize(CodeGenContext context, AstOperation operation)
            => GenerateImageQuery(context, (AstTextureOperation)operation, false);

        private static OperationResult GenerateImageQuery(CodeGenContext context, AstTextureOperation texOp, bool samples)
        {
            int srcIndex = 0;
            var key = texOp.GetTextureSetAndBinding();
            var image = GenerateQueryImageLoad(context, texOp, context.Samplers[key], ref srcIndex);
            var sampler = samples || texOp.Index == 3 ? default : context.SamplersTypes[key];
            int plan = feo_ryu_spv_query(sampler, texOp.Index, samples ? 1 : 0);
            if (plan == 0) throw new ArgumentException($"Invalid sampler type \"{sampler}\".");
            int dimensions = plan & 255;
            var type = dimensions == 1 ? context.TypeS32() : context.TypeVector(context.TypeS32(), dimensions);
            bool lod = (plan & 256) != 0;
            var result = context.EmitSelected((Op)(plan >> 16), 0, type, lod ? 2 : 1,
                image, lod ? context.GetS32(texOp.GetSource(srcIndex)) : null, null, null);
            if ((plan & 512) != 0 && BufferBias(context, texOp) is SpvInstruction bias)
                result = context.ISub(context.TypeS32(), result, context.Bitcast(context.TypeS32(), bias));
            if (dimensions != 1) result = context.CompositeExtract(context.TypeS32(), result, texOp.Index);
            if ((plan & 1024) != 0 && BufferBias(context, texOp, true) is SpvInstruction logicalWidth)
            {
"#;

fn lower(source: &str) -> Result<String> {
    ensure!(
        source.matches(FIRST).count() == 1 && source.matches(AFTER).count() == 1,
        "Unexpected texture lowering boundaries"
    );
    let (head, rest) = source.split_once(FIRST).context("Missing texture entry")?;
    let (original, tail) = rest.split_once(AFTER).context("Missing texture end")?;
    ensure!(
        hash(format!("{FIRST}{original}").as_bytes()) == REGION,
        "Unexpected texture lowering revision"
    );
    // Keep the managed buffer and descriptor-table accesses in their original
    // form. All sampling choices are supplied by the native plan.
    let (_, wrap) = original
        .split_once("if (texOp.Flags.HasFlag(TextureFlags.RowWrap))\n                {\n")
        .context("Missing row wrap")?;
    let (wrap, _) = wrap.split_once("\n                }\n            }\n\n            SpvInstruction AssembleDerivativesVector").context("Missing row wrap end")?;
    let query = &original[original
        .find("        private static SpvInstruction GenerateQueryImageLoad(")
        .context("Missing query load")?..];
    let (query, _) = query
        .split_once("        private static OperationResult GenerateTextureQuerySamples(")
        .context("Missing size query")?;
    let width = &original[original
        .find("                    // Zero marks an ordinary 1D texture")
        .context("Missing logical width")?..];
    let width = width
        .strip_suffix("        }\n\n")
        .context("Missing query boundary")?;
    let align = |text: &str| {
        text.lines()
            .map(|line| format!("{}\n", line.strip_prefix("    ").unwrap_or(line)))
            .collect::<String>()
    };
    Ok(format!(
        "{head}{BRIDGE}{}{OPERANDS}{query}{SIZE}{}\n{AFTER}{tail}",
        align(wrap),
        align(width)
    ))
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let src = tree.join(ROOT);
    let shader = src.join("Ryujinx.Graphics.Shader");
    pinned(
        &shader.join("IntermediateRepresentation/TextureFlags.cs"),
        "aa22b565cb2057812569c102ece2fcf9658c8f936ae6beb4d46d0feb4f3a5427",
    )?;
    let path = shader.join("CodeGen/Spirv/Instructions.cs");
    ensure!(
        path.symlink_metadata()?.is_file(),
        "Expected a regular texture source"
    );
    let instructions = lower(&fs::read_to_string(&path)?)?;
    let emitter = src.join("Spv.Generator/FeoImage.cs");
    fs::File::create_new(&emitter)?.write_all(EMITTER.as_bytes())?;
    fs::write(path, instructions)?;
    Ok(())
}
