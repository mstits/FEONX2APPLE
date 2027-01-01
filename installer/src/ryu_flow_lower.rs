// SPDX-License-Identifier: MIT
//! Replace the B28 Maxwell control-flow, condition and barrier emitters.
//! Rust supplies the IR program. Labels, reachability and stack target
//! locals come from the managed decoder graph at replay time.
use anyhow::Result;
use std::{fs, path::Path};

const BRIDGE: &str = r#"using Ryujinx.Graphics.Shader.Decoders;
using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using Ryujinx.Graphics.Shader.Translation;
using System.Linq;
using System.Runtime.CompilerServices;
using static Ryujinx.Graphics.Shader.IntermediateRepresentation.OperandHelper;

namespace Ryujinx.Graphics.Shader.Instructions
{
    static partial class InstEmit
    {
        public static void Cset(EmitterContext context) => EmitFlow(context);
        public static void Csetp(EmitterContext context) => EmitFlow(context);
        public static void Bra(EmitterContext context) => FlowBranch(context, context.CurrBlock.Successors[^1].Address);
        public static void Brk(EmitterContext context) => FlowPop(context);
        public static void Cont(EmitterContext context) => FlowPop(context);
        public static void Sync(EmitterContext context) => FlowPop(context);
        public static void Pbk(EmitterContext context) => FlowPush(context);
        public static void Pcnt(EmitterContext context) => FlowPush(context);
        public static void Ssy(EmitterContext context) => FlowPush(context);
        public static void Kil(EmitterContext context) => context.Add((Instruction)context.Plan[0]);
        public static void Membar(EmitterContext context) => context.Add((Instruction)context.Plan[0]);
        public static void Depbar(EmitterContext context) { }

        public static void Bar(EmitterContext context)
        {
            int action = context.Plan[0];
            if (action == (int)Instruction.Barrier) context.Barrier();
            else context.TranslatorContext.GpuAccessor.Log($"Invalid barrier mode: {(BarOp)action}.");
        }

        public static void Exit(EmitterContext context)
        {
            if (context.IsNonMain) context.TranslatorContext.GpuAccessor.Log("Invalid exit on non-main function.");
            else EmitFlow(context);
        }

        public static void Ret(EmitterContext context)
        {
            if (context.IsNonMain) context.Add((Instruction)context.Plan[0]);
            else context.TranslatorContext.GpuAccessor.Log("Invalid return on main function.");
        }

        public static void Cal(EmitterContext context)
        {
            var p = context.Plan;
            var fn = context.Program.GetFunctionByAddress(unchecked(context.CurrOp.Address + (ulong)(long)p[0]));
            int action = (uint)fn.Type < 4 ? p[1 + (int)fn.Type] : 0;
            if (action == (int)Instruction.Call) context.Call(fn.Id, false);
            else if (action != 0) context.Add((Instruction)action);
        }

        private static void FlowPush(EmitterContext c)
        {
            ulong address = c.CurrOp.Address;
            var push = c.CurrBlock.PushOpCodes.First(x => x.Op.Address == address);
            foreach (var (block, local) in push.Consumers)
                c.Copy(local, Const(block.SyncTargets[address].PushOpId));
        }

        private static void FlowPop(EmitterContext c)
        {
            var block = c.CurrBlock;
            foreach (var target in block.SyncTargets.Values)
            {
                var push = target.PushOpInfo;
                ulong address = push.Op.GetAbsoluteAddress();
                if (block.SyncTargets.Count == 1) FlowBranch(c, address);
                else c.BranchIfTrue(c.GetLabel(address), c.ICompareEqual(push.Consumers[block], Const(target.PushOpId)));
            }
        }

        private static void FlowBranch(EmitterContext c, ulong address)
        {
            if (address != c.CurrOp.Address + 8) EmitFlow(c, c.GetLabel(address));
        }

        public static void Brx(EmitterContext context)
        {
            var block = context.CurrBlock;
            var targets = block.Successors.Skip(block.HasNext() ? 1 : 0).OrderBy(b => b.Address).ToArray();
            if (targets.Length == 0)
            {
                context.TranslatorContext.GpuAccessor.Log($"Failed to find targets for BRX instruction at 0x{context.CurrOp.Address:X}.");
                return;
            }

            int packed = context.Plan[0];
            int offset = unchecked((int)context.CurrOp.Address + 8 + (packed >> 8));
            var address = context.IAdd(Register(packed & 255, RegisterType.Gpr), Const(offset));

            // All but the last block must accept a new forward check. Keep
            // duplicate addresses until after the predecessor test.
            for (int i = 0; i + 1 < targets.Length; i++)
            {
                if (targets[i].Predecessors.Count <= 1 && targets[i].Address > block.Address) continue;

                ulong last = ulong.MaxValue;
                for (int j = targets.Length - 1; j >= 0; j--)
                {
                    ulong target = targets[j].Address;
                    var label = context.GetLabel(target);
                    if (j == 0) context.Branch(label);
                    else if (target != last) context.BranchIfTrue(label, context.ICompareEqual(address, Const((int)target)));
                    last = target;
                }
                return;
            }

            for (int i = 1; i < targets.Length; i++)
            {
                ulong current = targets[i - 1].Address, next = targets[i].Address;
                if (current != next) context.SetBrxTarget(current, address, (int)current, next);
            }
            context.Branch(context.GetLabel(targets[0].Address));
        }

        [InlineArray(16)]
        private struct FlowSlots { private Operand _first; }

        private static void EmitFlow(EmitterContext c, Operand label = null)
        {
            FlowSlots v = default;
            int next = 1;
            foreach (int word in c.Plan)
            {
                int x = (word >> 8) & 255, y = (word >> 16) & 255;
                var op = (Instruction)(word & 255);
                switch (op)
                {
                    case Instruction.Copy: c.Copy(Register(y, (RegisterType)(word >>> 24)), v[x]); continue;
                    case Instruction.Branch: c.Branch(label); continue;
                    case Instruction.BranchIfTrue:
                    case Instruction.BranchIfFalse: c.Add(op, label ??= Label(), v[x]); continue;
                    case Instruction.Return:
                        if (c.PrepareForReturn()) c.Return();
                        continue;
                    case Instruction.MarkLabel: c.MarkLabel(label); continue;
                }
                v[next++] = op switch
                {
                    (Instruction)240 => Register(x, (RegisterType)y),
                    (Instruction)241 => Const(word >> 8),
                    Instruction.ConditionalSelect => c.ConditionalSelect(v[x], ConstF(1), Const(0)),
                    Instruction.BitwiseNot => c.BitwiseNot(v[x]),
                    _ => c.Add(op, Local(), v[x], v[y]),
                };
            }
        }
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (name, digest) in [
        (
            "Decoders/InstTable.cs",
            "861fd989d564f6319be98348f62b56b92398af8135f23a8e0a462e058ce4cc99",
        ),
        (
            "Decoders/InstDecoders.cs",
            "9de7e242e729b2f518edfb860a07ef772522bd59fcc96385515c3f8aaedc0d9a",
        ),
        (
            "Decoders/RegisterType.cs",
            "60cc2d9b2a29a34b91937d1be79c3f70f215a7d32c0be90523fa66c815327a4e",
        ),
        (
            "Decoders/RegisterConsts.cs",
            "b0a9ab9cbfb0e9b84d1cca8a0222115b7d203f5a1fd9ccac53d4411671a063d6",
        ),
        (
            "Decoders/FunctionType.cs",
            "c2417f5d78a5a9bfcccaf9322a73ec2cbda6c1f201860cb0f4b076460b4f73b9",
        ),
        (
            "IntermediateRepresentation/Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "IntermediateRepresentation/IrConsts.cs",
            "57dbca01e0d4e81d23d3ce398ff90c79fb1548afad5c23a5c4cac55f4d56517e",
        ),
        (
            "Instructions/InstEmitFlowControl.cs",
            "3c478ad9915da689d4a3a9aea116a6b309e3dbd7627a0e9a6029908b07f262b9",
        ),
        (
            "Instructions/InstEmitConditionCode.cs",
            "730a9c291c8230dfcb0d2f86616e1dea1d8400e249532f1b02937a6557f8b478",
        ),
        (
            "Instructions/InstEmitBarrier.cs",
            "2a2c2bfb26c1a1824e4d4cb3c71701bd0dab902234bf746830b92b014f79038c",
        ),
    ] {
        crate::pinned(&shader.join(name), digest)?;
    }
    let dir = shader.join("Instructions");
    fs::write(dir.join("InstEmitFlowControl.cs"), BRIDGE)?;
    fs::remove_file(dir.join("InstEmitConditionCode.cs"))?;
    fs::remove_file(dir.join("InstEmitBarrier.cs"))?;
    Ok(())
}
