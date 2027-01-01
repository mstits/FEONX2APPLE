// SPDX-License-Identifier: MIT
//! Bind program validation and the two ray scheduler dispatches to Rust.
//! The decoder and instruction emitter still use their early scalar checks.
use crate::pinned;
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const VALIDATE: &str = r#"        readonly record struct Event(int Kind, int Flags, ulong Address, ulong Lo = 0, ulong Hi = 0);
        readonly record struct Effect(int Kind, int Value);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_ray_decoded")]
        static extern int CheckProgram(ref Event first, int count);
        [DllImport("feo_ryu", EntryPoint = "feo_ryu_ray_operations")]
        static extern int CheckEffects(ref Effect first, int count, int anyHit);

        public static void ValidateDecoded(DecodedProgram decoded, RayTracingProgram program)
        {
            List<Event> events = [];
            foreach (var m in program.Modules)
                events.Add(new(0, 0, m.Address, (ulong)m.Length));
            foreach (var e in program.Entries)
                events.Add(new(1, (int)e.Stage, e.Address));
            foreach (var function in decoded)
            {
                events.Add(new(2, 0, function.Address));
                foreach (var block in function.Blocks)
                {
                    events.Add(new(3, block.OpCodes.Count, block.Address, block.EndAddress));
                    foreach (var op in block.OpCodes)
                    {
                        int flags = (!op.IsAmpere || op.Name == InstName.Invalid ? 1 : 0) |
                                    ((op.Props & InstProps.Bra) != 0 ? 2 : 0);
                        events.Add(new(4, flags, op.Address, op.RawOpCode, op.RawOpCodeHi));
                    }
                    foreach (var successor in block.Successors)
                        events.Add(new(5, 0, successor.Address));
                }
            }
            int error = CheckProgram(ref MemoryMarshal.GetReference(CollectionsMarshal.AsSpan(events)), events.Count);
            if (error != 0) throw new InvalidOperationException(error switch
            {
                1 => "Every declared RT entry must be decoded exactly once.",
                2 => "An RT helper must remain inside its caller's control-flow graph.",
                3 => "An RT control-flow block escapes its native code module.",
                4 => "An RT instruction escapes its native code module.",
                5 => "Unsupported instruction in an RT native entry.",
                6 => "RT calls require direct CALL.REL.NOINC with secondary predicate PT.",
                7 => "RT returns require RET.ABS.NODEC R4:R5 with zero offset and secondary predicate PT.",
                8 => "RT returns require RET.ABS.NODEC R6:R7 with zero offset and secondary predicate PT.",
                9 => "Unsupported or overflowing RT direct branch.",
                10 => "An RT direct branch address overflows.",
                11 => "An RT direct branch target is unaligned.",
                12 => "RT entries do not support barrier/register BMOV state transfers.",
                13 => "RT entries do not support EXIT, discard or indirect transfers.",
                14 => "An RT direct transfer escapes its native code module.",
                15 => "An RT fallthrough escapes its native code module.",
                _ => "Invalid decoded RT input."
            });
        }

        public static void ValidateOperations(Operation[] operations, bool anyHit = false)
        {
            if (operations.Length == 0) return;
            List<Effect> effects = new(operations.Length);
            foreach (var op in operations)
            {
                effects.Add(new(0, (int)op.Inst));
                for (int i = 0; i < op.SourcesCount; i++)
                    if (op.GetSource(i) is { Type: OperandType.Register } src)
                        effects.Add(new(1, src.Value));
                for (int i = 0; i < op.DestsCount; i++)
                    if (op.GetDest(i) is { Type: OperandType.Register } dst)
                        effects.Add(new(2, dst.Value));
            }
            int error = CheckEffects(ref MemoryMarshal.GetReference(CollectionsMarshal.AsSpan(effects)), effects.Count, anyHit ? 1 : 0);
            int lo = anyHit ? 6 : 4;
            if (error != 0) throw new InvalidOperationException(error switch
            {
                1 => "RT native entries require proved driver returns and direct CFG transfers.",
                2 => $"An RT native entry reads driver RPC R{lo}:R{lo + 1} as data.",
                3 => $"An RT native entry overwrites driver RPC R{lo}:R{lo + 1}.",
                _ => "Invalid RT operation input."
            });
        }
    }
}
"#;

const PLAN: &str = r#"        readonly record struct Entry(int Id, int Function, int Stage);
        readonly record struct Step(int Kind, int Id, int Value);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_ray_dispatch")]
        static extern int Plan(ref Entry entries, int count, ref Step steps, int capacity);

        static Step[] Dispatch(RayTracingProgram program, DecodedProgram decoded)
        {
            Entry[] entries = new Entry[program.Entries.Count];
            int max = 0;
            for (int i = 0; i < entries.Length; i++)
            {
                var e = program.Entries[i];
                entries[i] = new(e.LogicalId, decoded.GetFunctionByAddress(e.Address).Id, (int)e.Stage);
                max = Math.Max(max, e.LogicalId);
            }
            // Header plus either a leaf per entry and three steps per split,
            // or two independent bitmaps spanning the logical IDs.
            Step[] steps = new Step[1 + Math.Max(4 * entries.Length, 2 * ((max >> 5) + 1))];
            if (Plan(ref entries[0], entries.Length, ref steps[0], steps.Length) != 0)
                throw new InvalidOperationException("Invalid ray dispatch plan.");
            return steps;
        }

"#;

const EMIT: &str = r#"            Step[] plan = Dispatch(program, decoded);
            bool hasAnyHit = (plan[0].Kind & 1) != 0;
            bool hasNonOpaqueOrMultiSbt = (plan[0].Kind & 2) != 0;

            void EmitCallDispatch(Operand targetId, bool anyHit, int badAux)
            {
                ReadOnlySpan<Step> steps = anyHit ? plan.AsSpan(1 + plan[0].Id, plan[0].Value) : plan.AsSpan(1, plan[0].Id);
                if (steps[0].Kind == 4)
                {
                    Operand inRange = c.ICompareLessOrEqualUnsigned(targetId, Const(steps[0].Id));
                    Operand wordIdx = c.ShiftRightU32(targetId, Const(5));
                    Operand maskWord = Const(0);
                    for (int wi = 0; wi < steps.Length; wi++)
                        maskWord = c.ConditionalSelect(Equal(wordIdx, Const(wi)), Const(steps[wi].Value), maskWord);
                    Operand valid = And(inRange, c.ICompareNotEqual(And(c.ShiftRightU32(maskWord, And(targetId, Const(31))), Const(1)), Const(0)));
                    Require(valid, 5, targetId, Const(badAux));
                    // The sharded VFT rewrite consumes and clears the logical ID in Fault.
                    c.Store(StorageKind.LocalMemory, resources.Fault, Const(0), targetId);
                    c.Call(1, false);
                }
                else
                {
                    Stack<(Operand Right, Operand Merge)> labels = new();
                    foreach (var step in steps)
                    {
                        switch (step.Kind)
                        {
                            case 0:
                                Require(Equal(targetId, Const(step.Id)), 5, targetId, Const(badAux));
                                c.Call(step.Value, false);
                                break;
                            case 1:
                                labels.Push((Label(), Label()));
                                c.BranchIfFalse(labels.Peek().Right, c.ICompareLessOrEqualUnsigned(targetId, Const(step.Id)));
                                break;
                            case 2:
                                c.Branch(labels.Peek().Merge);
                                c.MarkLabel(labels.Peek().Right);
                                break;
                            case 3:
                                c.MarkLabel(labels.Pop().Merge);
                                break;
                            default: throw new InvalidOperationException("Invalid ray dispatch step.");
                        }
                    }
                }
                Operand nativeFault = c.Load(StorageKind.LocalMemory, resources.Fault, Const(0));
                Operand noFault = Label();
                c.BranchIfFalse(noFault, nativeFault); Abort(1, nativeFault, targetId); c.MarkLabel(noFault);
            }

"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    // InstEmitAmpere already contains the pinned Ampere decoder lookup table.
    for (file, digest) in [
        (
            "Translation/RayTracingProgram.cs",
            "03d2a7c7253c7c7e7d4ba363f5d7ac3423cdd8b15181d3555943c4b0ae06925c",
        ),
        (
            "Decoders/AmpereOp.cs",
            "7c18fec6e7a7b5327a2a17ab131f66ee793327d448369b8242afe22eb5197975",
        ),
        (
            "Instructions/InstEmitAmpere.cs",
            "34305dca31b38819ad25ac5a5dc8fc990a49e74180a3621a7a87d620920e636a",
        ),
        (
            "Decoders/RegisterType.cs",
            "60cc2d9b2a29a34b91937d1be79c3f70f215a7d32c0be90523fa66c815327a4e",
        ),
        (
            "IntermediateRepresentation/Operand.cs",
            "b9a82b4d57695b7e19d85dc4a119878ceabe7e997e4d54848ad90024bf914507",
        ),
        (
            "IntermediateRepresentation/Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
    ] {
        pinned(&shader.join(file), digest)?;
    }
    let flow = shader.join("Translation/RayTracingControlFlow.cs");
    let source = pinned(
        &flow,
        "80a0c04f60fc175cc827e27442b4e5c14c4c967701255188535bde6bd4300cb4",
    )?;
    let (prefix, _) = source
        .split_once("        public static void ValidateDecoded(")
        .context("Missing ray validation")?;
    let prefix = prefix.replace(
        "using System.Linq;",
        "using System.Runtime.InteropServices;",
    );

    let driver = shader.join("Translation/RayTracingDriver.cs");
    let mut source = pinned(
        &driver,
        "776ff948e1131454ecb9b5f3cac02eb579d6e211ac7cab67142efa950f8f3df7",
    )?;
    let from = source
        .find("            bool useVftDispatch =")
        .context("Missing ray dispatch")?;
    let to = source
        .find("            for (int slot = 0; slot < NativeFunctionState.Words;")
        .context("Missing ray dispatch end")?;
    ensure!(from < to, "Unexpected ray driver layout");
    source.replace_range(from..to, EMIT);
    let emit = source
        .find("        public static Operation[] Emit(")
        .context("Missing ray emitter")?;
    source.insert_str(emit, PLAN);
    source.insert_str(0, "using System.Runtime.InteropServices;\n");
    for (target, op, hit, code) in [
        ("selected", "!=", "false", -1),
        ("candAh", "==", "true", -4),
    ] {
        let old = format!(
            "EmitCallDispatch({target}, program.Entries.Where(e => e.Stage {op} RayTracingStage.AnyHit).ToArray(), {code});"
        );
        ensure!(
            source.matches(&old).count() == 1,
            "Missing ray dispatch caller"
        );
        source = source.replace(&old, &format!("EmitCallDispatch({target}, {hit}, {code});"));
    }
    fs::write(flow, format!("{prefix}{VALIDATE}"))?;
    fs::write(driver, source)?;
    Ok(())
}
