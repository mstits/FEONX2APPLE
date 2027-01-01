// SPDX-License-Identifier: MIT
//! Lower the ALU helper after B28's emitters and before decoder pruning.
//! Operand references and IR list ownership stay inside the translator.
use anyhow::{Context, Result};
use std::{fs, path::Path};

const BRIDGE: &str = r#"        [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_alu_plans")]
        private static extern int AluPlans(ref int output, int capacity);

        private static readonly int[] Plans = LoadPlans();

        private static int[] LoadPlans()
        {
            int[] words = new int[8192];
            int size = AluPlans(ref words[0], words.Length);
            if (size <= 0 || size > words.Length || words[Rules - 1] != size || words[0] != Folds + 6 * 9)
                throw new InvalidOperationException("Invalid floating-point plans");
            return words;
        }

        [System.Runtime.CompilerServices.InlineArray(16)]
        private struct Slots { private Operand _first; }

        // Rust assigns temporary slots. Read every source before replacing
        // the destination, which can reuse a slot read by this instruction.
        private static Operand Replay(int id, EmitterContext context, Operand a, Operand b = null,
            Operand c = null, Operand d = null, LinkedListNode<INode> before = null)
        {
            Slots values = default;
            values[0] = a;
            values[1] = b;
            values[2] = c;
            values[3] = d;
            Operand result = null;
            int end = Plans[id + 1];
            for (int i = Plans[id]; i < end;)
            {
                int header = Plans[i++];
                Operand[] sources = new Operand[(header >> 18) & 3];
                for (int j = 0; j < sources.Length; j++)
                {
                    int src = Plans[i++];
                    sources[j] = (header & (1 << (25 + j))) != 0 ? Const(src) : values[src];
                }
                result = (header >> 28 & 3) switch { 1 => GetZF(), 2 => GetNF(), _ => Local() };
                values[(header >> 20) & 31] = result;
                var op = new Operation((Instruction)(header & 0x3ffff), result, sources);
                op.ForcePrecise = (header & (1 << 30)) != 0;
                if (before == null) context.Add(op);
                else before.List.AddBefore(before, op);
            }
            return result;
        }

        public static Operand FPAddRounded(EmitterContext context, RoundMode mode, Operand a, Operand b) =>
            Replay((int)mode, context, a, b);

        public static Operand FPFusedMultiplyAddRounded(EmitterContext context, RoundMode mode, Operand a, Operand b, Operand c) =>
            Replay(4 + (int)mode, context, a, b, c);

        public static Operand FPMultiplyRounded(EmitterContext context, RoundMode mode, Operand a, Operand b, Operand scale) =>
            Replay((scale == null ? 8 : scale.AsFloat() < 1f ? 12 : 16) + (int)mode, context, a, b, scale);

        public static void ExpandDeferredFmulRz(LinkedListNode<INode> node, Operation op, bool ftz, bool fmz) =>
            op.TurnIntoCopy(Replay(20 + (ftz ? 1 : 0) + (fmz ? 2 : 0), null, op.GetSource(0), op.GetSource(1), before: node));

        public static void ExpandDeferredFmulFmz(LinkedListNode<INode> node, Operation op) =>
            op.TurnIntoCopy(Replay(24, null, op.GetSource(0), op.GetSource(1), before: node));

        public static Operand FPFmzZeroFactor(EmitterContext context, Operand a, Operand b) =>
            Replay(25, context, a, b);

        public static Operand FPApplyFmz(EmitterContext context, bool fmz, Operand a, Operand b, Operand res, Operand zeroProduct) =>
            fmz ? Replay(26, context, a, b, res, zeroProduct) : res;

        public static Operand FPFlushSigned(EmitterContext context, Operand value, bool ftz) =>
            ftz ? Replay(27, context, value) : value;

        public static Operand FPMinMax(EmitterContext context, Operand isMin, Operand a, Operand b)
        {
            if (IsSameFloatOperand(a, b)) return a;
            int pred = Resolve(isMin, true, out int min) ? (min != 0 ? 1 : 2) : 0;
            if (b.AsgOp is Operation negB && WrapperOf(negB.Inst) == Wrapper.Neg
                && IsSameFloatOperand(a, negB.GetSource(0)))
                return Replay(28 + pred, context, a, b, isMin);
            if (a.AsgOp is Operation negA && WrapperOf(negA.Inst) == Wrapper.Neg
                && IsSameFloatOperand(negA.GetSource(0), b))
                return Replay(28 + pred, context, b, a, isMin);
            bool simple = IsNonZeroConstF32(a) || IsNonZeroConstF32(b) ||
                (CannotBeNegZeroF32(a) && CannotBeNegZeroF32(b));
            return Replay((simple ? 31 : 34) + pred, context, a, b, isMin);
        }

        public static Operand FlushDenormal(EmitterContext context, Operand v)
        {
            if (v.Type == OperandType.Constant)
                return (Facts(v.Value) & 1) == 0 ? Const(0) : v;
            return IsProvablyNonSubnormalF32(v) ? v : Replay(37, context, v);
        }

        // Table indices use the sign, biased exponent and one sticky fraction bit.
        // The first 46 words hold 45 program offsets and the end offset.
        private const int Rules = 46;
        private const int NonNegative = 2, NonZero = 8, NonNan = 16, NormalOrInf = 32;
        private const int PositiveNormalMask = NonNegative | NormalOrInf;
        private static int Facts(int bits) =>
            Plans[Rules + 3 * 512 + ((bits >>> 22) & 1022) + ((bits & 0x7fffff) == 0 ? 0 : 1)];

        private const int Wrappers = Rules + 3 * 512 + 1024;
        private const int Folds = Wrappers + 3 * 256;
        private enum Wrapper { None, Copy, Invert, Abs, Neg, WideSign, Select }

        private static Wrapper WrapperOf(Instruction op)
        {
            int inst = (int)op;
            if ((inst & ~0x300ff) != 0 || inst >= 0x30000) return Wrapper.None;
            return (Wrapper)Plans[Wrappers + (inst & 255) + ((inst >> 8) & 768)];
        }

        public static bool TryGetConstF32Bits(Operand v, out int bits) => Resolve(v, false, out bits);

        private static bool Resolve(Operand v, bool predicate, out int bits)
        {
            int state = predicate ? 4 : 0;
            for (int depth = 0; depth < 8 && v != null; depth++)
            {
                int row = Folds + state * 9;
                if (v is { Type: OperandType.LocalVariable, AsgOp: Operation op })
                {
                    Wrapper action = WrapperOf(op.Inst);
                    state = Plans[row + 2 + (int)action];
                    if (state < 0) break;
                    // FP sign wrappers start a fresh copy chain.
                    if (action is Wrapper.Abs or Wrapper.Neg) depth = -1;
                    v = op.GetSource(0);
                    continue;
                }
                int raw;
                if (v.Type == OperandType.Constant) raw = v.Value;
                else if (v.Type == OperandType.Register && v.GetRegister() is var reg &&
                    (predicate ? reg.IsPT || reg.IsUPT : reg.IsRZ)) raw = predicate ? 1 : 0;
                else break;
                if (predicate) raw = raw != 0 ? 1 : 0;
                bits = (raw & Plans[row]) ^ Plans[row + 1];
                return true;
            }
            bits = 0;
            return false;
        }

        public static bool IsNonZeroConstF32(Operand v) =>
            TryGetConstF32Bits(v, out int bits) && (Facts(bits) & NonZero) != 0;

        public static bool IsNonNanConstF32(Operand v) =>
            TryGetConstF32Bits(v, out int bits) && (Facts(bits) & NonNan) != 0;

        public static bool IsNormalNonZeroConstF32(Operand v) =>
            TryGetConstF32Bits(v, out int bits) && (Facts(bits) & NormalOrInf) != 0;

        public static bool IsProvablyNonSubnormalF32(Operand v, int depth = 0) => Prove(v, 0, depth);
        public static bool IsProvablyNonNegativeF32(Operand v, int depth = 0) => Prove(v, 1, depth);
        public static bool CannotBeNegZeroF32(Operand v, int depth = 0) => Prove(v, 2, depth);

        private static bool PositiveNormal(Operand v) =>
            TryGetConstF32Bits(v, out int bits) && (Facts(bits) & PositiveNormalMask) == PositiveNormalMask;

        // The high bits identify sufficient local conditions. Otherwise
        // bits 2..4 select children and bits 0..1 specify their proof goal.
        private const int Always = 32, Square = 64, PositiveClamp = 128, NormalClamp = 256;
        private const int Flushed = 512, GuardedMax = 1024, NormalSum = 2048;

        private static bool Prove(Operand v, int goal, int depth)
        {
            if (v == null || depth > 8) return false;
            if (TryGetConstF32Bits(v, out int bits)) return (Facts(bits) & (1 << goal)) != 0;
            if (v is not { Type: OperandType.LocalVariable, AsgOp: Operation op }) return false;
            int inst = (int)op.Inst;
            if ((inst & ~0x100ff) != 0) return false;
            int rule = Plans[Rules + goal * 512 + (inst & 255) + ((inst >> 8) & 256)];
            if ((rule & Always) != 0) return true;
            if ((rule & Square) != 0 && IsSameFloatOperand(op.GetSource(0), op.GetSource(1))) return true;
            if ((rule & (PositiveClamp | NormalClamp)) != 0 && TryGetConstF32Bits(op.GetSource(1), out int lo) &&
                TryGetConstF32Bits(op.GetSource(2), out int hi) &&
                lo >= ((rule & NormalClamp) != 0 ? 0x00800000 : 1) && hi >= lo && hi <= 0x7f800000) return true;
            if ((rule & Flushed) != 0 && TryUnwrapFlushDenormal(v, out _)) return true;
            if ((rule & GuardedMax) != 0 && ProtectedMax(op)) return true;
            if ((rule & NormalSum) != 0)
            {
                Operand a = op.GetSource(0), b = op.GetSource(1);
                return (IsProvablyNonNegativeF32(a, depth + 1) && PositiveNormal(b)) ||
                       (IsProvablyNonNegativeF32(b, depth + 1) && PositiveNormal(a));
            }

            int children = (rule >> 2) & 7;
            if (children == 0) return false;
            for (int i = 0; children != 0; i++, children >>= 1)
                if ((children & 1) != 0 && !Prove(op.GetSource(i), rule & 3, depth + 1)) return false;
            return true;
        }

        private static bool ProtectedMax(Operation op)
        {
            if (!TryGetConstF32Bits(op.GetSource(1), out int bits) || bits != 0 ||
                op.GetSource(2).AsgOp is not Operation max || max.Inst != (Instruction.FP32 | Instruction.Maximum) ||
                op.GetSource(0).AsgOp is not Operation { Inst: Instruction.CompareEqual } eq ||
                eq.GetSource(1) is not { Type: OperandType.Constant, Value: 0 } ||
                eq.GetSource(0).AsgOp is not Operation { Inst: Instruction.ShiftLeft } shift ||
                shift.GetSource(1) is not { Type: OperandType.Constant, Value: 1 }) return false;
            Operand x = shift.GetSource(0);
            return (TryGetConstF32Bits(max.GetSource(0), out bits) && bits == 0 && IsSameFloatOperand(x, max.GetSource(1))) ||
                   (TryGetConstF32Bits(max.GetSource(1), out bits) && bits == 0 && IsSameFloatOperand(x, max.GetSource(0)));
        }

        private static Operand Unwrap(Operand v, Operation op)
        {
            return WrapperOf(op.Inst) switch
            {
                Wrapper.Abs or Wrapper.Neg or Wrapper.WideSign => op.GetSource(0),
                Wrapper.Select when TryUnwrapFlushDenormal(v, out Operand inner) => inner,
                _ => null,
            };
        }

        public static bool IsSameFloatOperand(Operand a, Operand b)
        {
            while (!ReferenceEquals(a, b))
            {
                if (a.Type == b.Type && a.Type is OperandType.Register or OperandType.Constant or OperandType.ConstantBuffer)
                    return a.Value == b.Value;
                if (a.AsgOp is not Operation x || b.AsgOp is not Operation y || x.Inst != y.Inst) return false;
                a = Unwrap(a, x);
                if (a == null) return false;
                b = Unwrap(b, y);
                if (b == null) return false;
            }
            return true;
        }

        public static Operand UnwrapForIsNan(Operand v)
        {
            while (v.AsgOp is Operation op && Unwrap(v, op) is Operand inner) v = inner;
            return v;
        }

        public static void SetZnFlags(EmitterContext context, Operand dest, bool setCC, bool extended = false)
        {
            if (setCC) Replay(extended ? 39 : 38, context, dest, extended ? GetZF() : null);
        }

        public static void SetFPZnFlags(EmitterContext context, Operand dest, bool setCC, Instruction fpType = Instruction.FP32)
        {
            if (setCC) Replay(fpType == Instruction.FP64 ? 41 : 40, context, dest, ConstF(0));
        }

        public static Operand GetPredLogicalOp(EmitterContext context, BoolOp logicOp, Operand input, Operand pred) =>
            (uint)logicOp < 3 ? Replay(42 + (int)logicOp, context, input, pred) : input;

"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    crate::pinned(
        &shader.join("IntermediateRepresentation/Instruction.cs"),
        "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
    )?;
    crate::pinned(
        &shader.join("Decoders/InstDecoders.cs"),
        "9de7e242e729b2f518edfb860a07ef772522bd59fcc96385515c3f8aaedc0d9a",
    )?;
    crate::pinned(
        &shader.join("Decoders/Register.cs"),
        "1ff9671962b678dd12a83e41bd323986bf1164b493c82d2acec7ac63edd8479d",
    )?;
    crate::pinned(
        &shader.join("Decoders/RegisterConsts.cs"),
        "b0a9ab9cbfb0e9b84d1cca8a0222115b7d203f5a1fd9ccac53d4411671a063d6",
    )?;
    let path = shader.join("Instructions/InstEmitAluHelper.cs");
    let mut source = crate::pinned(
        &path,
        "94573ec2a1539b1918a74b801b3e6a75a652c51a333ddec637bbf0be4f0f5cca",
    )?;
    // Preserve the managed FTZ graph accessors. The conversion planner
    // now selects integer bounds without the original IDstFmt helpers.
    let start = source
        .find("        // Try to resolve an FP32 operand")
        .context("Missing ALU start")?;
    let ftz = source
        .find("        // Flush denormals for an FP32 comparison:")
        .context("Missing FTZ helpers")?;
    let end = source
        .find("        // True when two float operands")
        .context("Missing float comparison")?;
    source.truncate(end);
    source.replace_range(start..ftz, BRIDGE);
    source.push_str("    }\n}\n");
    fs::write(path, source)?;
    Ok(())
}
