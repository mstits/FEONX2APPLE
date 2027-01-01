// SPDX-License-Identifier: MIT
//! Apply packed memory operations while preserving managed IR identity,
//! resource queries, and shader-dependent attribute binding.
use anyhow::{Context, Result};
use std::{fs, path::Path};

const REPLAY: &str = r#"
        [System.Runtime.CompilerServices.InlineArray(256)]
        private struct MemoryValues { private Operand _first; }

        private static Operand ReplayMemory(EmitterContext context, ReadOnlySpan<int> p,
            Operand arg1 = null, Operand arg2 = null, Operand arg3 = null, int memoryId = -1)
        {
            MemoryValues v = default;
            v[1] = arg1;
            v[2] = arg2;
            v[3] = arg3;
            StorageKind kind = StorageKind.None;
            int width = 0, group = 0, lane = 0;
            bool coherent = false;
            var translator = context.TranslatorContext;
            for (int i = 1; i < p.Length; i++)
            {
                int word = p[i], tag = word & 255, id = i + 3;
                int a = (word >> 8) & 255, b = (word >> 16) & 255, c = word >>> 24;
                switch (tag)
                {
                    case 160: v[id] = Register(word >>> 16, (RegisterType)a); break;
                    case 161: v[id] = Const(word >> 8); break;
                    case 162: v[id] = Const(p[++i]); break;
                    case 163: context.Copy(v[a], v[b]); break;
                    case 164:
                        kind = (StorageKind)a;
                        width = b;
                        group = width == 0 ? 0 : ++context.GlobalVectorGroups;
                        lane = 0;
                        coherent = c != 0;
                        break;
                    case 165:
                        Operation access = c == 0
                            ? new(Instruction.Load, kind, Local(), v[a], v[b])
                            : new(Instruction.Store, kind, null, v[a], v[b], v[c]);
                        access.GlobalVectorCount = width;
                        access.GlobalVectorGroup = group;
                        if (width != 0) access.GlobalVectorWord = lane++;
                        access.GlobalCoherent = coherent;
                        context.Add(access);
                        v[id] = access.Dest;
                        break;
                    case 166: v[id] = Label(); break;
                    case 167: context.MarkLabel(v[a]); break;
                    case 168:
                        if (b == 0) context.Branch(v[a]);
                        else if (c == 0) context.BranchIfFalse(v[a], v[b]);
                        else context.BranchIfTrue(v[a], v[b]);
                        break;
                    case 169: v[id] = Const(context.ResourceManager.SharedMemoryId); break;
                    case 170:
                        var io = (IoVariable)p[++i];
                        if (b == 0) context.Store(StorageKind.OutputPerPatch, io, null, v[a], v[c]);
                        else context.Store(StorageKind.OutputPerPatch, io, null, v[a], v[b], v[c]);
                        break;
                    case 171: v[id] = context.Load(StorageKind.Input, IoVariable.UserDefinedPerVertex, null, Const(a), Const(b)); break;
                    case 172:
                        translator.GpuAccessor.Log(a switch
                        {
                            0 => $"Invalid reduction type: {(AtomSize)b}.",
                            1 => $"Invalid atomic operation: {(AtomOp)b}.",
                            2 => $"Invalid load size: {(LsSize2)b}.",
                            3 => $"Invalid store size: {(LsSize2)b}.",
                            _ => $"Invalid LDC size: {(LsSize2)b}.",
                        });
                        v[id] = Const(0);
                        break;
                    case 173: v[id] = b == 0 ? context.UnpackHalf2x16Low(v[a]) : context.UnpackHalf2x16High(v[a]); break;
                    case 174:
                        v[id] = Const(memoryId >= 0 ? memoryId : a == 0
                            ? context.ResourceManager.LocalMemoryId : context.ResourceManager.SharedMemoryId);
                        break;
                    case 175:
                        int entry = p[++i];
                        Operand next = Label();
                        context.BranchIfFalse(next, context.ICompareEqual(v[a], Const(entry >> 8)));
                        context.Store(StorageKind.OutputPerPatch, IoVariable.UserDefined, null, Const(entry >> 8), v[b], v[c]);
                        context.Branch(v[entry & 255]);
                        context.MarkLabel(next);
                        break;
                    case 176: v[id] = new Operand(new Register(a, RegisterType.Gpr)); break;
                    case 177: v[id] = EmitLoadConstant(context, v[a], v[b]); break;
                    case 178:
                        if (translator.Stage == ShaderStage.Compute) break;
                        string name = a == 0 ? "Atoms" : a == 1 ? "Lds" : "Sts";
                        translator.GpuAccessor.Log($"{name} instruction is not valid on \"{translator.Stage}\" stage.");
                        return null;
                    case 179:
                        throw new NotSupportedException($"ATOM.CAS at 0x{context.CurrOp.Address:x}: only the 32-bit form with bits 50..51 clear and an even Rb ({context.CurrOp.RawOpCode:x16}).");
                    case 180:
                        v[id] = translator.UsesDirectCbe ? context.Load(StorageKind.Input, IoVariable.IsbeOutput, v[a]) : v[a];
                        break;
                    case 181:
                        v[id] = AttributeMap.HasPrimitiveVertex(translator.Stage, b != 0) ? context.Copy(v[a]) : null;
                        break;
                    case 182:
                        v[id] = context.Load(StorageKind.Input, IoVariable.UserDefined, v[a], v[b], v[c]);
                        break;
                    case 183:
                        v[id] = context.Load(StorageKind.Output, IoVariable.UserDefined, v[a], v[b], v[c]);
                        break;
                    case 184:
                        Operand invocation = AttributeMap.HasInvocationId(translator.Stage, true)
                            ? context.Load(StorageKind.Input, IoVariable.InvocationId) : null;
                        context.Store(StorageKind.Output, IoVariable.UserDefined, invocation, v[a], v[b], v[c]);
                        break;
                    case 185: v[id] = ReadAttribute(context, v[a], b, (sbyte)c, p[++i]); break;
                    case 186:
                        int original = p[++i];
                        if (!translator.AttributeUsage.IsUsedOutputAttribute(original)) return null;
                        int mapped = MappedAttribute(translator, original, (sbyte)c, true);
                        AttributeMap.GenerateAttributeStore(context, mapped, b != 0, v[a]);
                        break;
                    case 187:
                        int attr = p[++i];
                        if (b != 0) attr = MappedAttribute(translator, attr, b - 1, false);
                        v[id] = AttributeMap.GenerateAttributeLoad(context, null, attr, false, false);
                        break;
                    case 188: v[id] = Interpolate(context, v[a], b, c); break;
                    case 5: v[id] = context.AtomicCompareAndSwap(kind, v[a], v[b], v[c], v[p[++i]]); break;
                    case >= 3 and <= 12: v[id] = context.Add((Instruction)tag, kind, Local(), v[a], v[b], v[c]); break;
                    case 18: v[id] = context.BitfieldInsert(v[a], v[b], v[c], v[p[++i]]); break;
                    default:
                        var op = (Instruction)(tag & 127) | (tag < 128 ? 0 : Instruction.FP32);
                        v[id] = c != 0 ? context.Add(op, Local(), v[a], v[b], v[c])
                            : b != 0 ? context.Add(op, Local(), v[a], v[b])
                            : context.Add(op, Local(), v[a]);
                        break;
                }
            }
            return v[p[0]];
        }

"#;
const MEMORY: &str = r#"        public static void Atom(EmitterContext context) => ReplayMemory(context, context.Plan);
        public static void AtomCas(EmitterContext context) => ReplayMemory(context, context.Plan);
        public static void Atoms(EmitterContext context) => ReplayMemory(context, context.Plan);
        public static void Red(EmitterContext context) => ReplayMemory(context, context.Plan);
        public static void Ldc(EmitterContext context) => ReplayMemory(context, context.Plan);
        public static void Ldg(EmitterContext context) => ReplayMemory(context, context.Plan);
        public static void Stg(EmitterContext context) => ReplayMemory(context, context.Plan);
        public static void Ldl(EmitterContext context) => ReplayMemory(context, context.Plan);
        public static void Lds(EmitterContext context) => ReplayMemory(context, context.Plan);
        public static void Stl(EmitterContext context) => ReplayMemory(context, context.Plan);
        public static void Sts(EmitterContext context) => ReplayMemory(context, context.Plan);
"#;

const ATTRIBUTES: &str = r#"        public static void Al2p(EmitterContext context) => ReplayMemory(context, context.Plan);
        public static void Isberd(EmitterContext context) => ReplayMemory(context, context.Plan);
        public static void Ald(EmitterContext context) => ReplayMemory(context, context.Plan);
        public static void Ast(EmitterContext context) => ReplayMemory(context, context.Plan);
        public static void OutR(EmitterContext context) => EmitOut(context, context.Plan[0] != 0, context.Plan[1] != 0);
        public static void OutI(EmitterContext context) => EmitOut(context, context.Plan[0] != 0, context.Plan[1] != 0);
        public static void OutC(EmitterContext context) => EmitOut(context, context.Plan[0] != 0, context.Plan[1] != 0);
        public static void Ipa(EmitterContext context)
        {
            var p = context.Plan;
            ReplayMemory(context, p[1..], p[0] < 0 ? null : GetSrcReg(context, p[0]));
        }

        private static Operand ReadAttribute(EmitterContext context, Operand vertex, int flags, int slot, int original)
        {
            var translator = context.TranslatorContext;
            var defs = translator.Definitions;
            int attr = MappedAttribute(translator, original, slot, (flags & 64) != 0);
            if ((flags & 24) != 0 && translator.Options.TargetApi == TargetApi.Vulkan)
                return (flags & 8) != 0 ? context.ISubtract(context.Load(StorageKind.Input, IoVariable.InstanceIndex),
                    context.Load(StorageKind.Input, IoVariable.BaseInstance)) : context.Load(StorageKind.Input, IoVariable.VertexIndex);

            Operand value = AttributeMap.GenerateAttributeLoad(context, vertex, attr, (flags & 1) != 0, (flags & 32) != 0);
            if ((flags & 2) != 0 && (!defs.SupportsScaledVertexFormats || context.VertexAsCompute) &&
                translator.Stage == ShaderStage.Vertex && attr is >= 0x80 and < 0x280)
                return defs.GetAttributeType((attr - 0x80) >> 4) switch
                {
                    AttributeType.Sscaled => context.IConvertS32ToFP32(value),
                    AttributeType.Uscaled => context.IConvertU32ToFP32(value),
                    _ => value,
                };
            return (flags & 4) != 0 && defs.HalvePrimitiveId ? context.ShiftRightS32(value, Const(1)) : value;
        }

        private static Operand Interpolate(EmitterContext context, Operand value, int adjustment, int index)
        {
            var translator = context.TranslatorContext;
            var defs = translator.Definitions;
            switch (adjustment)
            {
                case 1:
                case 2 when defs.ImapTypes[index].GetFirstUsedType() == PixelImap.Perspective:
                    return context.FPMultiply(value, context.Load(StorageKind.Input, IoVariable.FragmentCoord, null, Const(3)));
                case 3 when translator.Options.TargetApi != TargetApi.OpenGL && defs.YNegateEnabled:
                    Operand height = context.Load(StorageKind.ConstantBuffer, 0, Const((int)SupportBufferField.ViewportSize), Const(1));
                    return context.FPSubtract(height, value);
                case 4 when defs.HalvePrimitiveId:
                    return context.ShiftRightS32(value, Const(1));
                case 5 when translator.GpuAccessor.QueryHostHasFrontFacingBug():
                    Operand bit = context.ConditionalSelect(value, ConstF(1f), ConstF(0f));
                    return context.ICompareLess(context.INegate(context.FP32ConvertToS32(bit)), Const(0));
                default: return value;
            }
        }

        private static void EmitOut(EmitterContext context, bool emit, bool cut)
        {
            if (!emit && !cut) context.TranslatorContext.GpuAccessor.Log("Invalid OUT encoding.");
            if (emit)
            {
                Operand x = null, y = null, z = null;
                if (context.TranslatorContext.Definitions.LastInVertexPipeline)
                    context.PrepareForVertexReturn(out x, out y, out z);
                context.EmitVertex();
                Restore(0, x);
                Restore(1, y);
                Restore(2, z);
            }
            if (cut) context.EndPrimitive();

            void Restore(int component, Operand saved)
            {
                if (saved != null) context.Copy(context.Load(StorageKind.Input, IoVariable.Position, null, Const(component)), saved);
            }
        }

"#;

fn part<'a>(source: &'a str, start: &str, end: &str) -> Result<&'a str> {
    let tail = &source[source.find(start).context("Missing memory emitter start")?..];
    Ok(&tail[..tail.find(end).context("Missing memory emitter end")?])
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (name, pin) in [
        (
            "IntermediateRepresentation/Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "IntermediateRepresentation/IoVariable.cs",
            "1140a39f1aed25d2944196d3967418484cb89802d1928d4aeb134dba8d472bc2",
        ),
        (
            "IntermediateRepresentation/StorageKind.cs",
            "a64a5d7df5e72a0a52fca0c711a9cf50d155fae0a17a7ba15593b8eac95036e4",
        ),
        (
            "Decoders/RegisterType.cs",
            "60cc2d9b2a29a34b91937d1be79c3f70f215a7d32c0be90523fa66c815327a4e",
        ),
    ] {
        crate::pinned(&shader.join(name), pin)?;
    }
    let memory = shader.join("Instructions/InstEmitMemory.cs");
    let attribute = shader.join("Instructions/InstEmitAttribute.cs");
    let map = shader.join("Instructions/AttributeMap.cs");
    let m = crate::pinned(
        &memory,
        "78fbffb5656d3dfedc280450b9641fad7773b07e5b1efb668640106fa54dd5bd",
    )?;
    let a = crate::pinned(
        &attribute,
        "c572a8f1dcb12b33101bf096f9255189440796cd5a439cd511cf2b8f62a848a0",
    )?;
    let table = crate::pinned(
        &map,
        "ef682c778a45d3396262b28ce342d3d7e44e17611df81ece989dcb5c57d93eea",
    )?;
    let close = "    }\n}\n";
    fs::write(
        memory,
        [
            part(&m, "using ", "        public static void Atom(")?,
            MEMORY,
            REPLAY,
            part(
                &m,
                "        // banks:",
                "        // nxnative: a float atomic add",
            )?,
            close,
        ]
        .concat(),
    )?;
    fs::write(
        attribute,
        [
            part(&a, "using ", "        public static void Al2p(")?,
            ATTRIBUTES,
            part(
                &a,
                "        private static int MappedAttribute(",
                "        private static (Operand, Operand) PhysicalAttribute(",
            )?,
            close,
        ]
        .concat(),
    )?;
    fs::write(map, adapt_map(&table)?)?;
    Ok(())
}

const SOURCES: &str = r#"                // Rust precomputes the fixed argument count, invocation and
                // primitive-vertex rules. Runtime indexing swaps vertex and location.
                int count = (Shape >> 1) & 3;
                bool array = count == 3 && definitions.GetUserDefinedType(Location, output).HasFlag(AggregateType.Array);
                int extra = vertex == null ? 0 : 1;
                Operand[] args = new Operand[count + extra + (store ? 1 : 0)];
                args[0] = Const(Variable);
                if (count == 3) args[array ? 1 + extra : 1] = Const(Location);
                if (vertex != null) args[count == 3 && !array ? 2 : 1] = vertex;
                if (count >= 2) args[count + extra - 1] = Const(Index);
                if (store) args[^1] = value;
                return args;
"#;

const STAGE: &str = r#"        public static bool HasPrimitiveVertex(ShaderStage stage, bool isOutput)
            => (Lookup(stage, 0x80, isOutput, false).Shape & 8) != 0;

        public static bool HasInvocationId(ShaderStage stage, bool isOutput)
            => (Lookup(stage, 0x80, isOutput, false).Shape & 1) != 0;
    }
}
"#;

fn adapt_map(s: &str) -> Result<String> {
    Ok([
        &part(s, "using ", "                bool located =")?
            .replace("HostCheck, Invocation,", "HostCheck, Shape,"),
        SOURCES,
        &part(
            s,
            "            }\n        }\n\n        const int Words",
            "        public static bool HasPrimitiveVertex(",
        )?
        .replace("entry.Invocation != 0", "(entry.Shape & 1) != 0"),
        STAGE,
    ]
    .concat())
}
