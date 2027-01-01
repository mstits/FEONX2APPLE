// SPDX-License-Identifier: MIT
//! Adapt the B28 Ampere reader before the dispatch table is reduced.
//! Adapted from nxnative and Ryujinx Team and Contributors (MIT).
use anyhow::{Context, Result};
use std::{fs, path::Path};

const OPERANDS: &str = r#"        // The low three bits belong to the ALU emitter. The remaining
        // header bits carry source order, modifiers, register and bank.
        private static (ASrc A, ASrc B, ASrc C) AAluSrcs(EmitterContext context, AmpereOp x, bool uniform = false, bool neg = true, bool abs = true, int? fields = null)
        {
            int header = fields ?? context.Plan[0];
            int kind = header >> 3 & 7;
            if (kind == 7) throw AFail(context, $"{(uniform ? "uniform " : "")}ALU form {x.Form}");
            AKind reg = uniform ? AKind.UReg : AKind.Reg;
            int mask = uniform ? 63 : 255;
            ASrc Source(AKind k, int value, int bank, int shift) =>
                new(k, value, bank, neg && (header >> shift & 1) != 0, abs && (header >> shift & 2) != 0);
            ASrc a = Source(reg, x.Ra & mask, 0, 7);
            ASrc c = Source(reg, x.Rc & mask, 0, 11);
            int bank = header >> 13 & 63;
            int value = (AKind)kind switch
            {
                AKind.Imm => (int)x.Imm32,
                AKind.Cbuf or AKind.BindlessCbuf => (int)(x.Imm32 >> 6) & 65535,
                _ => header >> 19 & 255
            };
            if ((AKind)kind == AKind.Cbuf) (bank, value) = AMapC0(context, bank, value);
            ASrc slot = Source((AKind)kind, value, bank, 9);
            return (header & 64) != 0 ? (a, c, slot) : (a, slot, c);
        }

        private static ASrc AOne(EmitterContext context, AmpereOp x, bool uniform = false, bool neg = true, bool abs = true)
            => AAluSrcs(context, x, uniform, neg, abs).B;

        [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_amp_layout")]
        private static extern int AmpLayout(ref int layout, int count, ref int output, int capacity);

        // The accessor materializes its layout from shader metadata. Cache
        // the converted ranges by shader context to avoid rebuilding it.
        private static readonly System.Runtime.CompilerServices.ConditionalWeakTable<TranslatorContext, int[]> AmpereRanges = new();

        private static int[] PrepareRanges(TranslatorContext translator)
        {
            int[] layout = translator.GpuAccessor.QueryAmpereComputeC0Layout();
            if (layout == null || layout.Length < 5) return [];
            int[] ranges = new int[17 * 4];
            int n = AmpLayout(ref layout[0], layout.Length, ref ranges[0], ranges.Length);
            if (n < 0 || n > ranges.Length || n % 4 != 0)
                throw new InvalidOperationException("Invalid Ampere compute descriptor ranges");
            Array.Resize(ref ranges, n);
            return ranges;
        }

        private static (int Bank, int Offset) AMapC0(EmitterContext context, int bank, int offset)
        {
            if (bank > 24)
            {
                if ((uint)offset >= 256) throw AFail(context, $"stage buffer bank c[{bank}] read at 0x{offset:x}, past its push block");
                return (24, APushBlock(bank) * 256 + offset);
            }
            if (bank != 0) return (bank, offset);
            int[] ranges = AmpereRanges.GetValue(context.TranslatorContext, PrepareRanges);
            for (int i = 0; i < ranges.Length; i += 4)
            {
                if (offset < ranges[i] || offset >= ranges[i+1]) continue;
                int adjusted = offset + ranges[i+3];
                switch (ranges[i+2])
                {
                    case -1: throw AFail(context, $"compute uniform slot {adjusted >> 4}, past the host's 16");
                    case -2: throw AFail(context, $"compute acceleration structure slot {adjusted >> 3}, past the host's 32");
                    case -3:
                        context.ResourceManager.EnsureAccelerationStructureBinding(adjusted >> 3);
                        return (0, 0x900 + adjusted);
                    default: return (ranges[i+2], adjusted);
                }
            }
            return (bank, offset);
        }

        private static int APushBlock(int bank) => bank - 24;

"#;

const BRANCH: &str = r#"        private static Operand BranchPredicate(EmitterContext context, int test)
        {
            Operand p = APredReg(test & 7, (test & 16) != 0);
            return (test & 8) != 0 ? context.BitwiseNot(p) : p;
        }

        private static ulong DirectAddress(EmitterContext context, ReadOnlySpan<int> plan)
            => unchecked(context.CurrOp.Address + ((ulong)(uint)plan[1] << 32 | (uint)plan[0]));

        public static void ABra(EmitterContext context)
        {
            var plan = context.Plan;
            if (plan[0] == Decoder.AmpereInstSize && plan[1] == 0) return;
            Operand label = context.GetLabel(DirectAddress(context, plan));
            if (plan.Length == 2) context.Branch(label);
            else
            {
                Operand test = BranchPredicate(context, plan[2]);
                if (plan.Length == 4) test = context.BitwiseAnd(test, BranchPredicate(context, plan[3]));
                context.BranchIfTrue(label, test);
            }
        }

"#;

const INDIRECT: &str = r#"            var plan = context.Plan;
            int startIndex = context.CurrBlock.HasNext() ? 1 : 0;
            if (context.CurrBlock.Successors.Count <= startIndex)
                throw AFail(context, "BRX with no target found in the c1 jump table");
            int next = unchecked((int)context.CurrOp.Address + plan[0]);
            Operand address = context.IAdd(Register(plan[1], plan[2] == 0 ? RegisterType.Gpr : RegisterType.Uniform), Const(next));
"#;

const TERMINAL: &str = r#"        public static void AExit(EmitterContext context) => AmpereTerminal(context);
        public static void AKill(EmitterContext context) => AmpereTerminal(context);

        private static void AmpereTerminal(EmitterContext context)
        {
            var plan = context.Plan;
            bool discard = plan[1] != 0;
            if (!discard && context.IsNonMain) throw AFail(context, "EXIT inside a called function");
            Operand skip = null;
            if (plan[0] >= 0)
            {
                skip = Label();
                context.BranchIfFalse(skip, BranchPredicate(context, plan[0]));
            }
            if (discard) context.Discard();
            else if (context.PrepareForReturn()) context.Return();
            if (skip != null) context.MarkLabel(skip);
        }

"#;

fn replace(text: &mut String, start: &str, end: &str, body: &str) -> Result<()> {
    let from = text
        .find(start)
        .with_context(|| format!("Missing Ampere source marker {start}"))?;
    let len = text[from..]
        .find(end)
        .with_context(|| format!("Missing Ampere source marker {end}"))?;
    text.replace_range(from..from + len, body);
    Ok(())
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let path = tree
        .join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader/Instructions/InstEmitAmpere.cs");
    let mut text = crate::pinned(
        &path,
        "34305dca31b38819ad25ac5a5dc8fc990a49e74180a3621a7a87d620920e636a",
    )?;
    replace(
        &mut text,
        "        // ---- operands ----",
        "        // The operand's 32-bit value",
        OPERANDS,
    )?;
    replace(
        &mut text,
        "        private static Operand AInt(",
        "        private static Operand ADestReg(",
        "",
    )?;
    replace(
        &mut text,
        "        // ---- control flow ----",
        "        // BRX Ra, imm:",
        BRANCH,
    )?;
    replace(
        &mut text,
        "            InstOp currOp = context.CurrOp;",
        "            Block[] targets =",
        INDIRECT,
    )?;
    replace(
        &mut text,
        "        public static void AExit(",
        "        // Ordinary shaders keep",
        TERMINAL,
    )?;
    replace(
        &mut text,
        "            if (Decoder.IsAmpereJumpCall(",
        "        public static void ARet(",
        r#"            ulong target = DirectAddress(context, context.Plan);
            DecodedFunction function = context.Program.GetFunctionByAddress(target);
            if (function == null) context.Branch(context.GetLabel(target));
            else context.Call(function.Id, false);
        }

"#,
    )?;
    fs::write(path, text)?;
    Ok(())
}
