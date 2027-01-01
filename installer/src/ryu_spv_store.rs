// SPDX-License-Identifier: MIT
//! Bind the pinned SPIR-V generator to the Rust storage lowering tables.
//! This adapter follows the scalar and compound SPIR-V passes.
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const BRIDGE: &str = r#"        // The table is immutable. Slot arrays belong to the current expression
        // because resolving an AST operand may recursively emit another load.
        private readonly record struct StorageStep(short Op, byte Type, byte A, byte B, byte C, byte D, byte E);
        [System.Runtime.CompilerServices.InlineArray(33 * 56)]
        private struct StoragePrograms { private StorageStep _first; }
        [System.Runtime.CompilerServices.InlineArray(64)]
        private struct StorageSlots { private SpvInstruction _first; }

        [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_spv_store")]
        private static extern int LoadStoragePrograms(out StoragePrograms table, int bytes);

        private static class StorageCode
        {
            internal static readonly StoragePrograms Programs;
            static StorageCode()
            {
                if (LoadStoragePrograms(out Programs, System.Runtime.CompilerServices.Unsafe.SizeOf<StoragePrograms>()) != 0)
                    throw new InvalidOperationException("SPIR-V storage table size mismatch");
            }
        }

        private static SpvInstruction EmitStorage(CodeGenContext c, int plan, ref StorageSlots v,
            AstOperation operation = null, AggregateType scalar = AggregateType.Invalid, int index = 0,
            Op atomic = default, SpvInstruction value = null, SpvInstruction compare = null, StorageClass storage = default)
        {
            int dst = 8;
            for (int pc = plan * 56; ; pc++, dst++)
            {
                StorageStep s = StorageCode.Programs[pc];
                SpvInstruction type = v[s.Type];
                switch (s.Op)
                {
                    case 0: return v[dst - 1];
                    case -1:
                        v[dst] = s.A switch
                        {
                            0 => c.GetType(scalar), 1 => c.TypeVoid(), 2 => c.TypeBool(),
                            6 => c.TypeU32(), _ => c.TypeInt(64, 0),
                        };
                        break;
                    case -2: v[dst] = c.TypeVector(type, (int)s.A); break;
                    case -3:
                        StorageClass kind = s.A switch
                        {
                            0 => StorageClass.Uniform, 1 => StorageClass.PhysicalStorageBuffer,
                            2 => StorageClass.Input, _ => storage,
                        };
                        v[dst] = c.TypePointer(kind, type);
                        break;
                    case -4: v[dst] = c.Constant(type, (uint)(s.A | s.B << 8)); break;
                    case -5: v[dst] = c.Constant(type, s.A == 0 ? 0UL : ~3UL); break;
                    case -6:
                        v[dst] = scalar switch
                        {
                            AggregateType.FP32 when s.A != 2 => c.Constant(type, 0f),
                            AggregateType.S32 => c.Constant(type, 0),
                            AggregateType.U32 => c.Constant(type, 0u),
                            _ when s.A == 1 => throw new InvalidOperationException($"A uniform slot read of type {scalar} cannot be bounded."),
                            _ => c.Constant(type, 0u),
                        };
                        break;
                    case -7:
                        int k = unchecked(index * s.A + s.B);
                        v[dst] = c.Constant(type, s.C == 0 ? k >> 2 : s.C == 1 ? k & 3 : s.C == 2 ? Constants.NxStorageLengthSlots / 2 + k : k);
                        break;
                    case -8:
                        int source = s.B == 2 ? index + s.A : s.A;
                        v[dst] = c.Get(s.B == 1 ? AggregateType.U32 : AggregateType.S32, operation.GetSource(source));
                        break;
                    case -9: v[dst] = scalar == AggregateType.U32 ? v[s.A] : c.Bitcast(type ?? c.TypeU32(), v[s.A]); break;
                    case -10:
                        v[dst] = s.A switch
                        {
                            0 => GetSparseStorageLookup(c), 1 => GetSparseStorageLoad(c), _ => GetSparseStorageStore(c),
                        };
                        break;
                    case -11: c.AddLabel(v[s.A]); break;
                    case -12:
                        v[dst] = atomic == Op.OpAtomicCompareExchange
                            ? c.AtomicCompareExchange(type, v[s.A], v[5], v[6], v[6], value, compare)
                            : c.EmitSelected(atomic, 0, type, 4, v[s.A], v[5], v[6], value);
                        break;
                    case -13:
                        v[1] = v[s.A];
                        v[2] = v[s.B];
                        v[3] = v[s.C];
                        v[4] = v[s.D];
                        return v[1];
                    case (short)Op.OpConstantComposite:
                        v[dst] = c.ConstantComposite(type, v[s.A], v[s.B], v[s.C], v[s.D]);
                        break;
                    case (short)Op.OpLabel: v[dst] = c.Label(); break;
                    case (short)Op.OpSelectionMerge: c.SelectionMerge(v[s.A], SelectionControlMask.MaskNone); break;
                    case (short)Op.OpFunctionParameter: v[dst] = c.FunctionParameter(type); break;
                    case (short)Op.OpFunctionCall:
                        v[dst] = s.E != 0 ? c.FunctionCall(type, v[s.A], v[s.B], v[s.C], v[s.D], v[s.E])
                            : s.D != 0 ? c.FunctionCall(type, v[s.A], v[s.B], v[s.C], v[s.D])
                            : c.FunctionCall(type, v[s.A], v[s.B], v[s.C]);
                        break;
                    case (short)Op.OpCompositeExtract: v[dst] = c.CompositeExtract(type, v[s.A], (SpvLiteralInteger)(int)s.B); break;
                    case (short)Op.OpLoad:
                    case (short)Op.OpStore:
                        MemoryAccessMask mask = s.C == 0 ? (MemoryAccessMask)int.MaxValue : MemoryAccessMask.Aligned;
                        v[dst] = type == null ? c.Store(v[s.A], v[s.B], mask) : c.Load(type, v[s.A], mask);
                        if (s.C != 0) v[dst].AddOperand((SpvLiteralInteger)(int)s.C);
                        break;
                    default:
                        if (type == null)
                            c.EmitEffect((Op)s.Op, v[s.A], v[s.B], v[s.C]);
                        else
                            v[dst] = c.EmitSelected((Op)s.Op, 0, type, s.B == 0 ? 1 : s.C == 0 ? 2 : s.D == 0 ? 3 : 4,
                                v[s.A], v[s.B], v[s.C], v[s.D]);
                        break;
                }
            }
        }

        private static OperationResult GenerateAtomicMemoryCas(CodeGenContext context, AstOperation operation) =>
            GenerateAtomicMemoryBinary(context, operation, Op.OpAtomicCompareExchange);

        private static OperationResult GenerateAtomicMemoryBinary(CodeGenContext context, AstOperation operation, Op opcode)
        {
            bool bounded = TryGetBoundedStoragePointer(context, operation, out StorageSlots v, out AggregateType type);
            if (!bounded) v[1] = GetStoragePointer(context, operation, out type);
            SpvInstruction compare = opcode == Op.OpAtomicCompareExchange
                ? context.Get(type, operation.GetSource(operation.SourcesCount - 2)) : null;
            SpvInstruction value = context.Get(type, operation.GetSource(operation.SourcesCount - 1));
            v[5] = context.Constant(context.TypeU32(), 1);
            v[6] = context.Constant(context.TypeU32(), 0);
            v[7] = context.GetType(type);
            int plan = !bounded ? 11 : v[3] == null ? 12 : 13;
            return new OperationResult(type, EmitStorage(context, plan, ref v, operation, type, 0, opcode, value, compare));
        }

        private static bool TryGetBoundedStoragePointer(CodeGenContext context, AstOperation operation,
            out StorageSlots v, out AggregateType varType)
        {
            v = default;
            varType = AggregateType.Invalid;
"#;

const POINTER: &str = r#"            v[4] = context.TypeU32();
            v[5] = context.TypeS32();
            v[1] = context.ConstantBuffers[context.Properties.StorageLengthsBinding];
            varType = context.Properties.StorageBuffers[bindingIndex.Value].Type.Fields[fieldIndex.Value].Type & AggregateType.ElementTypeMask;
            v[2] = context.StorageBuffers[bindingIndex.Value];
            int plan = context.Properties.SparseStorageBuffers.Contains(bindingIndex.Value) ? 4 : 3;
            EmitStorage(context, plan, ref v, operation, varType, lengthIndex);
            return true;
        }

"#;

const HELPERS: &str = r#"        internal static void EmitSparseStorageHelpers(CodeGenContext context)
        {
            if (context.SparseStorageLookup == null && context.SparseStorageLoad == null && context.SparseStorageStore == null)
                return;
            StorageSlots v = default;
            v[1] = context.TypeU32();
            v[2] = context.TypeInt(64, 0);
            v[3] = context.TypeBool();
            v[4] = context.TypeVector(v[1], 4);
            v[5] = context.Constant(v[2], 0UL);
            for (int plan = 0; plan < 3; plan++)
            {
                SpvInstruction function = plan switch
                {
                    0 => context.SparseStorageLookup, 1 => context.SparseStorageLoad, _ => context.SparseStorageStore,
                };
                if (function == null) continue;
                context.AddFunction(function);
                EmitStorage(context, plan, ref v);
            }
        }

"#;

const FRAGMENT: &str = r#"            var inputs = context.IndexedFragmentInputs;
            AggregateType scalar = context.IndexedFragmentInputScalarType;
            StorageSlots v = default;
            v[1] = context.GetType(scalar);
            v[2] = context.IndexedFragmentInputElemType;
            v[3] = context.TypeS32();
            bool hasLane = operation.SourcesCount >= 3;
            bool fixedLane = hasLane && operation.GetSource(2) is AstOperand { Type: OperandType.Constant };
            int lane = fixedLane ? ((AstOperand)operation.GetSource(2)).Value : 0;
            int load = !fixedLane ? 27 : (uint)lane < 4 ? 25 : 28;
            AggregateType type = hasLane ? scalar : AggregateType.Vector4 | scalar;

            if (operation.GetSource(1) is AstOperand { Type: OperandType.Constant } location)
            {
                if ((uint)location.Value >= (uint)inputs.Length)
                    load = hasLane ? 28 : 29;
                else
                {
                    v[4] = inputs[location.Value];
                    if (hasLane && !fixedLane) load = 26;
                }
                result = new OperationResult(type, EmitStorage(context, load, ref v, operation, scalar, lane));
                return true;
            }

            SpvInstruction locIdx = context.Get(AggregateType.S32, operation.GetSource(1));
            SpvInstruction fallback = context.Label(), merge = context.Label();
            SpvInstruction[] pairs = new SpvInstruction[(inputs.Length + 1) * 2];
            Spv.Generator.IOperand[] targets = new Spv.Generator.IOperand[inputs.Length * 2];
            for (int i = 0; i < inputs.Length; i++)
            {
                targets[2 * i] = (SpvLiteralInteger)i;
                targets[2 * i + 1] = pairs[2 * i + 1] = context.Label();
            }
            context.SelectionMerge(merge, SelectionControlMask.MaskNone);
            context.Switch(locIdx, fallback, targets);
            pairs[^1] = fallback;
            for (int i = 0; i <= inputs.Length; i++)
            {
                context.AddLabel(pairs[2 * i + 1]);
                if (i != inputs.Length) v[4] = inputs[i];
                int plan = i != inputs.Length ? load : fixedLane ? 28 : 29;
                pairs[2 * i] = EmitStorage(context, plan, ref v, operation, scalar, lane);
                context.Branch(merge);
            }
            context.AddLabel(merge);
            var selected = context.Phi(fixedLane ? v[1] : v[2], pairs);
            if (hasLane && !fixedLane)
                selected = context.VectorExtractDynamic(v[1], selected, context.Get(AggregateType.S32, operation.GetSource(2)));
            result = new OperationResult(type, selected);
            return true;
        }

"#;

const ACCESS: &str = r#"            if (TryGetBoundedStoragePointer(context, operation, out StorageSlots v, out AggregateType boundedType))
            {
                v[5] = context.GetType(boundedType);
                if (isStore) v[6] = context.Get(boundedType, operation.GetSource(operation.SourcesCount - 1));
                int plan = (isStore ? 9 : 7) + (v[3] == null ? 0 : 1);
                SpvInstruction value = EmitStorage(context, plan, ref v, operation, boundedType);
                return isStore ? OperationResult.Invalid : new OperationResult(boundedType, value);
            }

"#;

const DIRECT: &str = r#"            v[1] = GetStoragePointer(context, operation, out AggregateType varType);
            v[2] = isStore ? context.Get(varType, operation.GetSource(operation.SourcesCount - 1)) : context.GetType(varType);
            int direct = (isStore ? 23 : 21) + (operation.StorageKind == StorageKind.GlobalMemory ? 1 : 0);
            var instruction = EmitStorage(context, direct, ref v);
            return isStore ? OperationResult.Invalid : new OperationResult(varType, instruction);
        }

"#;

const VECTOR: &str = r#"            StorageSlots v = default;
            v[1] = context.TypeVector(context.TypeU32(), count);
            bool directVector = memoryOperand.Value < 0;
            int plan = (directVector ? 19 : 17) + (operation.SourcesCount >= 5 ? 1 : 0);
            SpvInstruction value = EmitStorage(context, plan, ref v, operation);

"#;

const GLOBAL: &str = r#"                    bool offset = operation.Inst == Instruction.Load && operation.SourcesCount >= 3;
                    bool align = offset && operation.SourcesCount >= 4 &&
                        operation.GetSource(3) is AstOperand { Type: OperandType.Constant, Value: not 0 };
                    varType = AggregateType.U32;
                    StorageSlots slots = default;
                    return EmitStorage(context, !offset ? 14 : align ? 16 : 15, ref slots, operation);

"#;

const UNIFORM: &str = r#"            StorageSlots v = default;
            v[3] = context.GetType(varType);
            v[4] = context.TypeU32();
            v[5] = context.TypeS32();
            v[1] = context.ConstantBuffers[context.Properties.UniformSizesBinding];
            v[2] = context.ConstantBuffers[bindingIndex.Value];
            int plan = UniformElementInRow(elemNode) ? 6 : 5;
            result = new OperationResult(varType, EmitStorage(context, plan, ref v, operation, varType, sizeIndex));
            return true;
        }

"#;

const CHAIN: &str = r#"            if (inputsCount == 0) return baseObj;
            if (inputsCount is >= 1 and <= 3)
            {
                StorageSlots chain = default;
                chain[1] = baseObj;
                return EmitStorage(context, 29 + inputsCount, ref chain, operation, varType, srcIndex, storage: storageClass);
            }

            SpvInstruction[] remaining = new SpvInstruction[inputsCount];
            for (int i = 0; i < remaining.Length; i++)
                remaining[i] = context.Get(AggregateType.S32, operation.GetSource(srcIndex++));
            return context.AccessChain(context.TypePointer(storageClass, context.GetType(varType)), baseObj, remaining);
"#;

fn lower(section: &str) -> Result<String> {
    ensure!(
        crate::hash(section.as_bytes())
            == "90b36ad41cf45a605a0d1e337c2ea516466076ef250641c585f47ae9c82ce08c",
        "Unexpected SPIR-V storage section"
    );
    let mut result = String::new();
    let mut tail = section;
    for (begin, end, bridge) in [
        (
            "        private static OperationResult GenerateAtomicMemoryBinary(",
            "\n            if (operation.StorageKind != StorageKind.StorageBuffer ||",
            BRIDGE,
        ),
        (
            "            SpvInstruction u32 = context.TypeU32();",
            "        private static SpvInstruction GetSparseStorageLookup(",
            POINTER,
        ),
        (
            "        private static (SpvInstruction Page, SpvInstruction ByteOffset) EmitSparsePageLookup(",
            "        // nxnative: read indexed fragment inputs",
            HELPERS,
        ),
        (
            "            SpvInstruction[] inputs = context.IndexedFragmentInputs;",
            "        private static OperationResult GenerateLoadOrStore(",
            FRAGMENT,
        ),
        (
            "            if (TryGetBoundedStoragePointer(",
            "            SpvInstruction pointer = GetStoragePointer(",
            ACCESS,
        ),
        (
            "            SpvInstruction pointer = GetStoragePointer(",
            "        // nxnative: a raw vector load",
            DIRECT,
        ),
        (
            "            SpvInstruction vectorType = context.TypeVector(context.TypeU32(), count);",
            "            if (directVector)",
            VECTOR,
        ),
        (
            "            SpvInstruction type = context.GetType(varType);\n            SpvInstruction u32 = context.TypeU32();",
            "        private static bool UniformElementInRow(",
            UNIFORM,
        ),
        (
            "                    SpvInstruction u64 = context.TypeInt(64, 0);",
            "                case StorageKind.ConstantBuffer:",
            GLOBAL,
        ),
        (
            "            SpvInstruction e0, e1, e2;",
            "
        }
",
            CHAIN,
        ),
    ] {
        let (keep, rest) = tail
            .split_once(begin)
            .with_context(|| format!("Missing SPIR-V storage start {begin}"))?;
        result.push_str(keep);
        result.push_str(bridge);
        tail = &rest[rest
            .find(end)
            .with_context(|| format!("Missing SPIR-V storage end {end}"))?..];
    }
    result.push_str(tail);
    Ok(result)
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let path = tree
        .join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader/CodeGen/Spirv/Instructions.cs");
    ensure!(
        path.symlink_metadata()?.is_file(),
        "Expected a regular SPIR-V instruction source"
    );
    let mut source = fs::read_to_string(&path)?;
    let start = source
        .find("        private static OperationResult GenerateAtomicMemoryBinary(")
        .context("Missing SPIR-V atomic entry")?;
    let end = source[start..]
        .find("        private static SpvInstruction GetScalarInput(")
        .context("Missing SPIR-V storage boundary")?
        + start;
    let lowered = lower(&source[start..end])?;
    source.replace_range(start..end, &lowered);
    fs::write(path, source)?;
    Ok(())
}
