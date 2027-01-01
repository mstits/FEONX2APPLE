// SPDX-License-Identifier: MIT
//! Apply the per-instruction memory and attribute plans to Ryujinx IR.
//! Dynamic resource allocation, stage state and IR object identity stay in
//! the managed emitter. Maxwell and Ampere share the same plan readers.
use anyhow::{Context, Result};
use std::{fs, path::Path};

const MEMORY: &str = r#"
        public static void Atom(EmitterContext context) => EmitMemoryAtomic(context);
        public static void AtomCas(EmitterContext context) => EmitMemoryAtomic(context);
        public static void Atoms(EmitterContext context) => EmitMemoryAtomic(context);
        public static void Red(EmitterContext context) => EmitMemoryAtomic(context);
        public static void Ldg(EmitterContext context) => EmitGlobal(context);
        public static void Stg(EmitterContext context) => EmitGlobal(context);
        public static void Ldl(EmitterContext context) => EmitLocalMaxwell(context);
        public static void Lds(EmitterContext context) => EmitLocalMaxwell(context);
        public static void Stl(EmitterContext context) => EmitLocalMaxwell(context);
        public static void Sts(EmitterContext context) => EmitLocalMaxwell(context);

        private static bool CheckSharedStage(EmitterContext context, string name)
        {
            ShaderStage stage = context.TranslatorContext.Definitions.Stage;
            if (stage == ShaderStage.Compute) return true;
            context.TranslatorContext.GpuAccessor.Log($"{name} instruction is not valid on \"{stage}\" stage.");
            return false;
        }

        private static (Operand, Operand) MemoryAddress(EmitterContext context, ReadOnlySpan<int> p)
        {
            Operand offset = Const(p[1]);
            Operand low = context.IAdd(GetSrcReg(context, p[0]), offset);
            Operand high = p[2] < 0 ? Const(0) : GetSrcReg(context, p[2]);
            if (p[3] <= 0)
            {
                Operand carry = context.ICompareLessUnsigned(low, offset);
                high = context.IAdd(high, context.ConditionalSelect(carry, Const(p[3] + 1), Const(p[3])));
            }
            return (low, high);
        }

        private static void EmitMemoryAtomic(EmitterContext context)
        {
            var p = context.Plan;
            if (p[7] == -5)
                throw new NotSupportedException($"ATOM.CAS at 0x{context.CurrOp.Address:x}: only the 32-bit form with bits 50..51 clear and an even Rb ({context.CurrOp.RawOpCode:x16}).");

            StorageKind kind = (StorageKind)p[2];
            Operand a, b;
            if (kind == StorageKind.SharedMemory)
            {
                if (!CheckSharedStage(context, "Atoms")) return;
                a = Const(context.ResourceManager.SharedMemoryId);
                b = context.IAdd(context.ShiftRightU32(GetSrcReg(context, p[3]), Const(2)), Const(p[4]));
            }
            else (a, b) = MemoryAddress(context, p[3..]);

            Operand result = EmitAtomicOp(context, kind, p[7..], a, b, GetSrcReg(context, p[1]));
            if (p[0] >= 0) context.Copy(GetDest(p[0]), result);
        }

        private static Operand EmitAtomicOp(EmitterContext context, StorageKind kind, ReadOnlySpan<int> p,
                                            Operand a, Operand b, Operand value)
        {
            switch (p[0])
            {
                case -1: return EmitAtomicAddF32(context, kind, a, b, value);
                case -2: return EmitAtomicAddF16x2(context, kind, a, b, value);
                case -3:
                    context.TranslatorContext.GpuAccessor.Log($"Invalid reduction type: {(AtomSize)p[1]}.");
                    return Const(0);
                case -4:
                    context.TranslatorContext.GpuAccessor.Log($"Invalid atomic operation: {(AtomOp)p[1]}.");
                    return Const(0);
                case (int)Instruction.AtomicCompareAndSwap:
                    return context.AtomicCompareAndSwap(kind, a, b, value, GetSrcReg(context, p[1]));
                default:
                    return context.Add((Instruction)p[0], kind, Local(), a, b, value);
            }
        }

        public static void Ldc(EmitterContext context)
        {
            var p = context.Plan;
            if (p[0] < 0)
            {
                context.TranslatorContext.GpuAccessor.Log($"Invalid LDC size: {(LsSize2)p[1]}.");
                return;
            }
            Operand slot = Const(p[2]);
            Operand src = GetSrcReg(context, p[0]);
            if (p[3] != 0)
            {
                slot = context.IAdd(slot, context.BitfieldExtractU32(src, Const(16), Const(16)));
                src = context.BitwiseAnd(src, Const(0xffff));
            }
            Operand address = context.IAdd(src, Const(p[1]));
            Operand word = context.ShiftRightU32(address, Const(2));
            for (int i = 0; i < p[5]; i++)
            {
                Operand value = EmitLoadConstant(context, slot, context.IAdd(word, Const(i)));
                if (p[4] >= 0) value = ExtractSmallInt(context, (LsSize)p[4], GetBitOffset(context, address), value);
                context.Copy(GetDest(p[6] + i), value);
            }
        }

        private static void EmitGlobal(EmitterContext context)
        {
            var p = context.Plan;
            if (p[0] < 0)
            {
                context.TranslatorContext.GpuAccessor.Log($"Invalid store size: {(LsSize2)p[1]}.");
                return;
            }
            StorageKind kind = (StorageKind)p[0];
            (_, Operand high) = MemoryAddress(context, p[3..]);
            Operand src = context.Copy(new Operand(new Register(p[3], RegisterType.Gpr)));
            int group = p[2] == 0 ? 0 : ++context.GlobalVectorGroups;
            for (int i = 0; i < p[7]; i++)
            {
                Operand reg = GetDest(p[8 + i * 2]);
                Operand low = context.IAdd(src, Const(p[9 + i * 2]));
                Operation op = p[1] != 0
                    ? new(Instruction.Store, kind, null, low, high, reg)
                    : new(Instruction.Load, kind, Local(), low, high);
                if (p[2] != 0)
                {
                    op.GlobalVectorCount = p[2];
                    op.GlobalVectorWord = i;
                    op.GlobalVectorGroup = group;
                }
                context.Add(op);
                if (p[1] == 0) context.Copy(reg, op.Dest);
            }
        }

        private static void EmitLocalMaxwell(EmitterContext context)
        {
            var p = context.Plan;
            StorageKind kind = (StorageKind)p[1];
            if (kind == StorageKind.SharedMemory && !CheckSharedStage(context, p[3] != 0 ? "Sts" : "Lds")) return;
            EmitLocal(context, kind, p[2..], GetSrcReg(context, p[0]));
        }

        private static void EmitLocal(EmitterContext context, StorageKind kind, ReadOnlySpan<int> p,
                                      Operand srcA, int memoryId = -1)
        {
            if (p[0] < 0)
            {
                string name = p[1] == 0 ? "load" : "store";
                context.TranslatorContext.GpuAccessor.Log($"Invalid {name} size: {(LsSize2)p[2]}.");
                return;
            }
            int id = memoryId >= 0 ? memoryId : kind == StorageKind.LocalMemory
                ? context.ResourceManager.LocalMemoryId : context.ResourceManager.SharedMemoryId;
            Operand src = context.Copy(srcA);
            for (int i = 0; i < p[4]; i++)
            {
                Operand reg = GetDest(p[5 + 2 * i]);
                Operand address = context.IAdd(src, Const(p[6 + 2 * i]));
                Operand word = context.ShiftRightU32(address, Const(2));
                Operand bit = GetBitOffset(context, address);
                if (p[1] == 0)
                {
                    Operand value = context.Load(kind, id, word);
                    if (p[2] >= 0) value = ExtractSmallInt(context, (LsSize)p[2], bit, value);
                    context.Copy(reg, value);
                }
                else
                {
                    if (p[3] != 0)
                    {
                        Operand old = context.Load(kind, id, word);
                        Operand masked = context.BitwiseAnd(reg, Const((1 << p[3]) - 1));
                        reg = context.BitfieldInsert(old, masked, bit, Const(p[3]));
                    }
                    context.Store((StorageKind)p[0], id, p[0] == (int)kind ? word : address, reg);
                }
            }
        }

"#;

const ATTRIBUTES: &str = r#"
        public static void Al2p(EmitterContext context)
        {
            var p = context.Plan;
            context.Copy(GetDest(p[0]), context.IAdd(GetSrcReg(context, p[1]), Const(p[2])));
        }

        public static void Ald(EmitterContext context) => EmitAld(context, context.Plan);
        public static void Ast(EmitterContext context) => EmitAst(context, context.Plan);
        public static void OutR(EmitterContext context) => EmitOut(context, context.Plan[0] != 0, context.Plan[1] != 0);
        public static void OutI(EmitterContext context) => EmitOut(context, context.Plan[0] != 0, context.Plan[1] != 0);
        public static void OutC(EmitterContext context) => EmitOut(context, context.Plan[0] != 0, context.Plan[1] != 0);

        public static void Isberd(EmitterContext context)
        {
            var p = context.Plan;
            Operand src = GetSrcReg(context, p[1]);
            if (p[2] != 0 && context.TranslatorContext.UsesDirectCbe)
                src = context.Load(StorageKind.Input, IoVariable.IsbeOutput, src);
            context.Copy(GetDest(p[0]), src);
        }

        private static int MappedAttribute(TranslatorContext translator, int attr, int slot, bool output)
        {
            bool layerSupported = translator.GpuAccessor.QueryHostSupportsLayerVertexTessellation();
            if (slot == -1) return attr;
            if (slot == -2 && (layerSupported || translator.Definitions.Stage == ShaderStage.Geometry)) return attr;
            int baseIndex = slot == -2 ? 0 : slot + (layerSupported ? 0 : 1);
            int index = translator.AttributeUsage.GetFreeUserAttribute(output, baseIndex);
            if ((uint)index < Constants.MaxAttributes)
                attr = AttributeConsts.UserAttributeBase + index * 16 + (attr & 15);
            else
                translator.GpuAccessor.Log($"No enough user attributes for fixed attribute offset 0x{attr:X}.");
            if (slot == -2) translator.SetLayerOutputAttribute(attr);
            return attr;
        }

        private static (Operand, Operand) PhysicalAttribute(EmitterContext context, Operand address)
        {
            Operand offset = context.ISubtract(address, Const(AttributeConsts.UserAttributeBase));
            Operand vector = context.ShiftRightU32(offset, Const(4));
            Operand element = context.BitwiseAnd(context.ShiftRightU32(offset, Const(2)), Const(3));
            return (vector, element);
        }

        internal static void EmitAld(EmitterContext context, ReadOnlySpan<int> p)
        {
            var translator = context.TranslatorContext;
            var defs = translator.Definitions;
            const int LoadOutput = 1, ScaleVertex = 2, HalvePrimitive = 4, VulkanInstance = 8, VulkanVertex = 16;
            bool output = p[6] != 0;
            Operand vertex = p[5] >= 0 && AttributeMap.HasPrimitiveVertex(defs.Stage, output)
                ? context.Copy(GetSrcReg(context, p[5])) : null;
            for (int i = 0; i < p[2]; i++)
            {
                Operand dest = GetDest(p[3] + i);
                if (p[0] >= 0)
                {
                    var (vector, element) = PhysicalAttribute(context, GetSrcReg(context, p[0]));
                    StorageKind kind = output ? StorageKind.Output : StorageKind.Input;
                    context.Copy(dest, context.Load(kind, IoVariable.UserDefined, vertex, vector, element));
                    continue;
                }
                int attr = MappedAttribute(translator, p[4] + 4 * i, p[7 + 2 * i], output);
                int flags = p[8 + 2 * i];
                Operand value;
                if ((flags & (VulkanInstance | VulkanVertex)) != 0 && translator.Options.TargetApi == TargetApi.Vulkan)
                {
                    value = (flags & VulkanInstance) != 0 ? context.ISubtract(
                        context.Load(StorageKind.Input, IoVariable.InstanceIndex),
                        context.Load(StorageKind.Input, IoVariable.BaseInstance))
                        : context.Load(StorageKind.Input, IoVariable.VertexIndex);
                }
                else
                {
                    value = AttributeMap.GenerateAttributeLoad(context, vertex, attr, (flags & LoadOutput) != 0, p[1] != 0);
                    if ((flags & ScaleVertex) != 0 && (!defs.SupportsScaledVertexFormats || context.VertexAsCompute) &&
                        translator.Stage == ShaderStage.Vertex && attr is >= 0x80 and < 0x280)
                    {
                        value = defs.GetAttributeType((attr - 0x80) >> 4) switch
                        {
                            AttributeType.Sscaled => context.IConvertS32ToFP32(value),
                            AttributeType.Uscaled => context.IConvertU32ToFP32(value),
                            _ => value,
                        };
                    }
                    else if ((flags & HalvePrimitive) != 0 && defs.HalvePrimitiveId)
                        value = context.ShiftRightS32(value, Const(1));
                }
                context.Copy(dest, value);
            }
        }

        internal static void EmitAst(EmitterContext context, ReadOnlySpan<int> p)
        {
            var translator = context.TranslatorContext;
            for (int i = 0; i < p[2]; i++)
            {
                Operand data = GetDest(p[3] + i);
                if (p[0] >= 0)
                {
                    var (vector, element) = PhysicalAttribute(context, GetSrcReg(context, p[0]));
                    Operand invocation = AttributeMap.HasInvocationId(translator.Stage, isOutput: true)
                        ? context.Load(StorageKind.Input, IoVariable.InvocationId) : null;
                    context.Store(StorageKind.Output, IoVariable.UserDefined, invocation, vector, element, data);
                }
                else
                {
                    int original = p[4] + 4 * i;
                    if (!translator.AttributeUsage.IsUsedOutputAttribute(original)) return;
                    int attr = MappedAttribute(translator, original, p[5 + i], true);
                    AttributeMap.GenerateAttributeStore(context, attr, p[1] != 0, data);
                }
            }
        }

        public static void Ipa(EmitterContext context)
        {
            var p = context.Plan;
            EmitIpa(context, p[1..], p[0] < 0 ? null : GetSrcReg(context, p[0]));
        }

        internal static void EmitIpa(EmitterContext context, ReadOnlySpan<int> p, Operand idxAddress, Operand at = null)
        {
            var translator = context.TranslatorContext;
            var defs = translator.Definitions;
            Operand res;
            if (idxAddress != null)
            {
                var (vector, element) = PhysicalAttribute(context, idxAddress);
                res = context.Load(StorageKind.Input, IoVariable.UserDefined, null, vector, element);
            }
            else if (p[2] >= 0) res = ConstF(p[2]);
            else
            {
                int attr = p[1] < 0 ? p[0] : MappedAttribute(translator, p[0], p[1], false);
                res = AttributeMap.GenerateAttributeLoad(context, null, attr, false, false);
            }
            switch (p[3])
            {
                case 1:
                case 2 when defs.ImapTypes[(p[0] - 0x80) >> 4].GetFirstUsedType() == PixelImap.Perspective:
                    res = context.FPMultiply(res, context.Load(StorageKind.Input, IoVariable.FragmentCoord, null, Const(3)));
                    break;
                case 3 when translator.Options.TargetApi != TargetApi.OpenGL && defs.YNegateEnabled:
                    Operand height = context.Load(StorageKind.ConstantBuffer, 0, Const((int)SupportBufferField.ViewportSize), Const(1));
                    res = context.FPSubtract(height, res);
                    break;
                case 4 when defs.HalvePrimitiveId:
                    res = context.ShiftRightS32(res, Const(1));
                    break;
                case 5 when translator.GpuAccessor.QueryHostHasFrontFacingBug():
                    Operand bit = context.ConditionalSelect(res, ConstF(1f), ConstF(0f));
                    res = context.ICompareLess(context.INegate(context.FP32ConvertToS32(bit)), Const(0));
                    break;
            }
            if (p[4] != 0)
"#;

const IPA_END: &str = r#"            if (p[5] >= 0) res = context.FPMultiply(res, GetSrcReg(context, p[5]));
            context.Copy(GetDest(p[7]), context.FPSaturate(res, p[6] != 0));
        }

"#;

fn part<'a>(source: &'a str, start: &str, end: &str) -> Result<&'a str> {
    let tail = &source[source.find(start).context("Missing emitter start")?..];
    Ok(&tail[..tail.find(end).context("Missing emitter end")?])
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (file, pin) in [
        (
            "Decoders/InstDecoders.cs",
            "cda2bfea0bfb6e4e76b42b9db3331ed558628d3dfab1babfe29594a4524b18a8",
        ),
        (
            "Decoders/InstTable.cs",
            "c7ce8221e232a12a1030ce75e3201e14599fbd8d831fa2a95c4929e1bf961d8e",
        ),
        (
            "IntermediateRepresentation/Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "IntermediateRepresentation/StorageKind.cs",
            "a64a5d7df5e72a0a52fca0c711a9cf50d155fae0a17a7ba15593b8eac95036e4",
        ),
        (
            "Translation/AttributeConsts.cs",
            "b791b5a5145f2868b7207b458d8680981f1ee50cf6bbd024aaa4a3e60d65c3a9",
        ),
    ] {
        crate::pinned(&shader.join(file), pin)?;
    }
    let memory = shader.join("Instructions/InstEmitMemory.cs");
    let m = crate::pinned(
        &memory,
        "eab2fa6aff040d0d23eeb9601e1fd2ae0ce978461490a70d238d27be7f5fc092",
    )?;
    let attribute = shader.join("Instructions/InstEmitAttribute.cs");
    let a = crate::pinned(
        &attribute,
        "eb3e362127df728807cecb6f402b1aa261532ed550ab299805d77680f1624c47",
    )?;
    let close = "    }\n}\n";
    fs::write(
        memory,
        [
            part(&m, "using ", "        public static void Atom(")?,
            MEMORY,
            part(
                &m,
                "        // banks:",
                "        private static Operand EmitAtomicOp(",
            )?,
            part(
                &m,
                "        private static Operand GetBitOffset(",
                "        private static Operand InsertSmallInt(",
            )?,
            close,
        ]
        .concat(),
    )?;
    fs::write(
        attribute,
        [
            "using System;\n",
            part(&a, "using ", "        public static void Al2p(")?,
            ATTRIBUTES,
            part(
                &a,
                "            {\n                // nxnative: what IPA.PASS",
                "            if (ipaOp == IpaOp.Multiply",
            )?,
            IPA_END,
            part(
                &a,
                "        private static void EmitOut(",
                "        private static bool HasPrimitiveVertex(",
            )?,
            close,
        ]
        .concat(),
    )?;
    Ok(())
}
