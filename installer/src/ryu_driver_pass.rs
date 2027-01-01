// SPDX-License-Identifier: MIT
//! Marshal the staged Ryujinx IR for block-wide Ampere scheduling and
//! graphics output stores. Adapted from nxnative and Ryujinx (MIT).
use crate::pinned;
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const OUTPUTS: &str = r#"        [StructLayout(LayoutKind.Sequential)]
        struct OutputStore { public int Storage, Variable, Count, A, B, C, Value; }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_initial_outputs")]
        static extern int InitialOutputs(int stage, int flags, ulong low, ulong high, int passthrough,
            ref int slots, int patches, int fixedCount, ref OutputStore output, int capacity);

        private static void EmitOutputsInitialization(EmitterContext context, AttributeUsage usage,
            IGpuAccessor gpuAccessor, ShaderStage stage)
        {
            if (stage == ShaderStage.Compute) return;
            bool fragment = stage == ShaderStage.Fragment;
            if (fragment && !gpuAccessor.QueryGraphicsState().DualSourceBlendEnable) return;
            var defs = context.TranslatorContext.Definitions;
            int flags = fragment ? 1 : 0;
            if (stage == ShaderStage.Vertex && context.Program.ClipDistancesWritten != 0) flags |= 2;
            if (stage == ShaderStage.Geometry && defs.GpPassthrough && context.TranslatorContext.UsesViewportMask &&
                !gpuAccessor.QueryHostSupportsGeometryShaderPassthrough() && gpuAccessor.QueryHostSupportsViewportMask()) flags |= 4;
            if (defs.OaIndexing) flags |= 8;
            UInt128 used = usage.NextInputAttributesComponents;
            var patch = fragment ? null : usage.NextUsedInputAttributesPerPatch;
            int patches = patch?.Count ?? 0, fixedCount = 0;
            Span<int> slots = patches <= 32 ? stackalloc int[48] : new int[checked(patches + 15)];
            int next = 0;
            if (patch != null) foreach (int location in patch) slots[next++] = location;
            if (!fragment && usage.NextUsesFixedFuncAttributes)
            {
                int first = gpuAccessor.QueryHostSupportsLayerVertexTessellation() ? 0 : 1;
                for (int i = 0; i < 5 + AttributeConsts.TexCoordCount; i++)
                {
                    int location = usage.GetFreeUserAttribute(true, first + i);
                    if (location < 0) break;
                    slots[next++] = location;
                    fixedCount++;
                }
            }
            int capacity = fragment ? 4 : checked(12 + (int)UInt128.PopCount(used) + 4 * (patches + fixedCount));
            Span<OutputStore> plan = capacity <= 96 ? stackalloc OutputStore[capacity] : new OutputStore[capacity];
            int count = InitialOutputs((int)stage, flags, (ulong)used, (ulong)(used >> 64),
                usage.PassthroughAttributes, ref slots[0], patches, fixedCount, ref plan[0], capacity);
            if ((uint)count > (uint)capacity) throw new InvalidOperationException("Invalid output store plan");
            Operand Index(int index) => index == int.MinValue ?
                context.Load(StorageKind.Input, IoVariable.InvocationId) : Const(index);
            foreach (OutputStore store in plan[..count])
            {
                Operand[] sources = new Operand[store.Count + 2];
                sources[0] = Const(store.Variable);
                sources[1] = Index(store.A);
                if (store.Count > 1) sources[2] = Index(store.B);
                if (store.Count > 2) sources[3] = Index(store.C);
                sources[^1] = Const(store.Value);
                context.Add(Instruction.Store, (StorageKind)store.Storage, null, sources);
            }
        }

"#;

const SCOREBOARD: &str = r#"        [StructLayout(LayoutKind.Sequential)]
        struct Edit { public int At, RegisterKey, Value, Guard, Issue; }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_scoreboard")]
        static extern int Schedule(ref int stream, int words, ref Edit plan, int capacity);

        // Emit once, keeping the original operation and operand identities.
        // The scheduler edits register occurrences and places ordered copies
        // at instruction boundaries. Empty blocks need no interop call.
        private static void EmitOpsAmpere(EmitterContext context, Block block)
        {
            List<Operation> ops = context.PendingOps;
            int first = ops.Count, destinations = 0;
            List<int> stream = new();
            List<(Operation Op, int Slot, int Word)> registers = new();
            Operation lastJump = null;

            void Record(Operation op, int slot, Operand operand)
            {
                if (operand?.Type != OperandType.Register) return;
                Register reg = operand.GetRegister();
                int key = ((int)reg.Type << 16) | reg.Index;
                registers.Add((op, slot, stream.Count));
                stream.Add(slot >= 0 ? key : ~key);
                if (slot >= 0) destinations++;
            }

            for (int index = 0; index < block.OpCodes.Count; index++)
            {
                InstOp op = block.OpCodes[index];
                context.AdvancePlan();
                AmpereOp a = new(op);
                bool branch = op.Props.HasFlag(InstProps.Bra);
                int wait = a.Bits(116, 122) | (branch || a.Opcode == 0x91a ? 1024 : 0);
                int barrier = a.Bits(110, 113);
                int before = ops.Count - first;
                if (context.TranslatorContext.Options.Flags.HasFlag(TranslationFlags.DebugMode))
                    context.Add(new CommentNode($"0x{op.Address:X6}: 0x{op.RawOpCodeHi:X16}{op.RawOpCode:X16} {op.Name}"));
                int issue = ops.Count - first;
                bool skip = a.Pred == RegisterConsts.PredicateTrueIndex && a.PredInv;
                bool guarded = a.Pred != RegisterConsts.PredicateTrueIndex && a.Opcode != Instructions.AmpereOpcodes.Bra;
                if (!skip)
                {
                    Operand label = null;
                    if (guarded)
                    {
                        label = Label();
                        Operand pred = Register(a.Pred, Instructions.AmpereTable.HasUniformGuard(a.Opcode) ?
                            RegisterType.UniformPredicate : RegisterType.Predicate);
                        if (a.PredInv) context.BranchIfTrue(label, pred);
                        else context.BranchIfFalse(label, pred);
                        if (index == block.OpCodes.Count - 1 && block.HasNext() && barrier >= 6)
                            lastJump = ops[^1];
                    }
                    context.CurrOp = op;
                    op.Emitter?.Invoke(context);
                    if (label != null && lastJump == null) context.MarkLabel(label);
                }
                if (skip || branch) barrier = 7;
                if (barrier >= 6 && (wait == 0 || destinations == 0)) continue;
                stream.Add(before);
                stream.Add(issue);
                stream.Add(wait | (barrier << 6) | (guarded ? 512 : 0));
                int countAt = stream.Count;
                stream.Add(0);
                if (barrier < 6)
                {
                    for (int i = first + issue; i < ops.Count; i++)
                    {
                        var instruction = ops[i];
                        for (int d = 0; d < instruction.DestsCount; d++) Record(instruction, d, instruction.GetDest(d));
                        for (int s = 0; s < instruction.SourcesCount; s++) Record(instruction, ~s, instruction.GetSource(s));
                    }
                    stream[countAt] = stream.Count - countAt - 1;
                }
            }
            if (destinations == 0)
            {
                if (lastJump != null) lastJump.Dest = context.GetLabel(block.Successors[0].Address);
                return;
            }
            int capacity = checked(2 * destinations);
            Span<Edit> plan = capacity <= 96 ? stackalloc Edit[capacity] : new Edit[capacity];
            var words = CollectionsMarshal.AsSpan(stream);
            int count = Schedule(ref words[0], words.Length, ref plan[0], capacity);
            if (count <= 0 || count > capacity) throw new InvalidOperationException("Invalid Ampere scoreboard");
            if (lastJump != null)
            {
                if (plan[count - 1].At == int.MaxValue) context.MarkLabel(lastJump.Dest);
                else lastJump.Dest = context.GetLabel(block.Successors[0].Address);
            }

            var original = ops.GetRange(first, ops.Count - first);
            ops.RemoveRange(first, original.Count);
            var issued = new (Operand Value, Operand Guard)[count];
            int cursor = 0;
            for (int i = 0; i < count; i++)
            {
                Edit edit = plan[i];
                while (cursor < edit.At && cursor < original.Count) ops.Add(original[cursor++]);
                Operand reg = Register(edit.RegisterKey & 65535, (RegisterType)(edit.RegisterKey >> 16));
                if (edit.Issue < 0)
                {
                    Operand value = Register(edit.Value, RegisterType.Shadow), guard = null;
                    context.Copy(value, reg);
                    if (edit.Guard >= 0)
                    {
                        Operation jump = original[edit.At];
                        guard = Register(edit.Guard, RegisterType.Shadow);
                        bool invert = jump.Inst == Instruction.BranchIfTrue;
                        context.Add(Instruction.ConditionalSelect, guard, jump.GetSource(0),
                            ConstF(invert ? 0 : 1), ConstF(invert ? 1 : 0));
                    }
                    issued[i] = (value, guard);
                }
                else
                {
                    var (value, guard) = issued[edit.Issue];
                    Operand skip = guard != null ? Label() : null;
                    if (skip != null) context.BranchIfFalse(skip, context.ICompareNotEqual(guard, Const(0)));
                    context.Copy(reg, value);
                    if (skip != null) context.MarkLabel(skip);
                }
            }
            while (cursor < original.Count) ops.Add(original[cursor++]);
            foreach (var (op, slot, word) in registers)
            {
                int id = words[word];
                if (id < 0) continue;
                if (slot >= 0) op.SetDest(slot, issued[id].Value);
                else op.SetSource(~slot, issued[id].Value);
            }
        }

"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let root = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader/Translation");
    let translator = root.join("Translator.cs");
    let mut text = pinned(
        &translator,
        "82a6bf5f648df117bc8c78f55fd3693a7a663a042a9bcb56d7f35aae1f7d93d2",
    )?;
    let start = text
        .find("        private static void EmitOutputsInitialization(")
        .context("Missing shader outputs")?;
    let end = text
        .find("        private static void EmitOps(")
        .context("Missing shader emitter")?;
    text.replace_range(start..end, &format!("{OUTPUTS}{SCOREBOARD}"));
    text.insert_str(0, "using System.Runtime.InteropServices;\n");
    let context = root.join("EmitterContext.cs");
    let source = fs::read_to_string(&context)?;
    let old = "        internal void InsertOperation(int index, Operation operation) => _operations.Insert(index, operation);";
    ensure!(
        source.matches(old).count() == 1,
        "Unexpected Ampere operation insertion API"
    );
    fs::write(
        context,
        source.replacen(
            old,
            "        internal List<Operation> PendingOps => _operations;",
            1,
        ),
    )?;
    fs::write(translator, text)?;
    Ok(())
}
