// SPDX-License-Identifier: MIT
//! Install Rust compound emission plans after ryu_spirv_types has invoked
//! ryu_spv_dispatch. Only the disposable translator sources are modified.
use crate::pinned;
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeSet, fs, path::Path};

// Void opcodes have no result type or ID. Keep the same allocation path as
// Spv.Generator's typed wrappers for OpKill, barriers and interlocks.
const EFFECT: &str = r#"        public void EmitEffect(Specification.Op opcode, Instruction a, Instruction b, Instruction c)
        {
            Instruction effect = NewInstruction(opcode);
            if (a != null) effect.AddOperand(a);
            if (b != null) effect.AddOperand(b);
            if (c != null) effect.AddOperand(c);
            AddToFunctionDefinitions(effect);
        }

"#;

const BRIDGE: &str = r#"        // Inline arrays have the ABI of translator/src/spv_ops.rs.
        private readonly record struct Plan(byte Start, byte Count, byte Result, byte Guard);
        private readonly record struct Step(short Op, ushort Data, byte A, byte B, byte C, byte D);
        [System.Runtime.CompilerServices.InlineArray((int)Instruction.Count)]
        private struct Plans { private Plan _first; }
        [System.Runtime.CompilerServices.InlineArray(160)]
        private struct Steps { private Step _first; }
        private struct Templates { public Plans Plans; public Steps Steps; }
        private static readonly Templates Table;

        [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_spv_ops")]
        private static extern int LoadTemplates(out Templates table, int bytes);

        // Each call has its own stack slots. Get may recurse into another plan.
        [System.Runtime.CompilerServices.InlineArray(24)]
        private struct Slots { private SpvInstruction _first; }

        private static OperationResult EmitPlan(CodeGenContext context, AstOperation operation, Plan plan)
        {
            if (plan.Guard == 1 && !context.HostCapabilities.SupportsFragmentShaderInterlock)
                return OperationResult.Invalid;
            if (plan.Guard == 2 && !context.HostCapabilities.SupportsShaderBarrierDivergence &&
                (context.CurrentBlock.Type != AstBlockType.Main || context.MayHaveReturned || !context.IsMainFunction))
            {
                context.Logger.Log("Shader has barrier on potentially divergent block, the barrier will be removed.");
                return OperationResult.Invalid;
            }

            Slots values = default;
            for (int i = 0; i < plan.Count; i++)
            {
                Step s = Table.Steps[plan.Start + i];
                int dst = i + 1;
                switch (s.Op)
                {
                    case 0: break; // Comment
                    case -1: values[dst] = context.Get((AggregateType)s.Data, operation.GetSource(s.A)); break;
                    case -2: values[dst] = context.GetType((AggregateType)s.Data); break;
                    case -3: values[dst] = context.TypeFloat((int)s.Data); break;
                    case -4:
                        values[dst] = context.TypeStruct(false, context.GetType((AggregateType)s.Data),
                            context.GetType((AggregateType)s.Data));
                        break;
                    case -5: values[dst] = context.Constant(context.TypeU32(), (int)s.Data); break;
                    case -6: values[dst] = context.Constant(context.TypeFP32(), (float)unchecked((short)s.Data)); break;
                    case -7:
                        values[dst] = context.ConstantComposite(values[s.Data], values[s.A], values[s.B], values[s.C], values[s.D]);
                        break;
                    case -8:
                        values[dst] = context.CompositeExtract(values[s.Data], values[s.A],
                            (SpvLiteralInteger)(s.B == 0 ? operation.Index : s.B));
                        break;
                    case -9: values[dst] = GetScalarInput(context, IoVariable.SubgroupLaneId); break;
                    case -10: context.AddCapability((Capability)s.Data); break;
                    default:
                        if (s.Data == 0)
                            context.EmitEffect((Op)s.Op, values[s.A], values[s.B], values[s.C]);
                        else
                            values[dst] = context.EmitSelected((Op)s.Op, s.Data >> 8, values[s.Data & 255],
                                s.B == 0 ? 1 : s.C == 0 ? 2 : 3, values[s.A], values[s.B], values[s.C], null);
                        break;
                }
            }
            return new OperationResult((AggregateType)plan.Result, values[plan.Count]);
        }

"#;

const SELECT: &str = r#"            Plan plan = Table.Plans[(int)opcode];
            if (plan.Count != 0) return EmitPlan(context, operation, plan);
            return opcode switch"#;

const LOAD: &str = r#"            if (LoadTemplates(out Table, System.Runtime.CompilerServices.Unsafe.SizeOf<Templates>()) != 0)
                throw new InvalidOperationException("SPIR-V operation template ABI mismatch");
            if (LoadRules("#;

const METHOD: &str = "        private static OperationResult Generate";

fn lower(source: &str) -> Result<String> {
    let (head, body) = source
        .split_once("        private const MemorySemanticsMask DefaultMemorySemantics =")
        .context("Missing SPIR-V barrier defaults")?;
    let mut body = &body[body
        .find("        public static OperationResult Generate(")
        .context("Missing SPIR-V generator")?..];
    // Cut contiguous groups and match the exact direct dispatch arms. The
    // source pin covers this intermediate file including the scalar adapter.
    let mut retained = String::new();
    let mut removed = BTreeSet::new();
    for (first, after) in [
        ("Ballot", "private static OperationResult GenerateCall("),
        ("Comment", "// Packed native FP16"),
        ("GroupMemoryBarrier", "private static void MarkNonUniform("),
        (
            "MemoryBarrier",
            "private static OperationResult GenerateReturn(",
        ),
        ("Shuffle", "private static OperationResult GenerateStore("),
        ("SwizzleAdd", "private static bool IsFiniteNonNanConstAst("),
        (
            "UnpackDouble2x32",
            "private static OperationResult GenerateVectorExtract(",
        ),
        (
            "VoteAll",
            "private static OperationResult GenerateAtomicMemoryBinary(",
        ),
    ] {
        let start = body
            .find(&format!("{METHOD}{first}("))
            .with_context(|| format!("Missing {first} handler"))?;
        retained.push_str(&body[..start]);
        body = &body[start..];
        let end = body
            .find(&format!("        {after}"))
            .with_context(|| format!("Missing boundary after {first}"))?;
        for line in body[..end].lines() {
            if let Some(signature) = line.strip_prefix(METHOD) {
                let (name, _) = signature
                    .split_once('(')
                    .context("Invalid SPIR-V handler")?;
                ensure!(
                    removed.insert(format!(
                        "                Instruction.{name} => Generate{name}(context, operation),"
                    )),
                    "Duplicate SPIR-V handler {name}"
                );
            }
        }
        body = &body[end..];
    }
    retained.push_str(body);
    ensure!(
        removed.len() == 28,
        "Unexpected compound SPIR-V handler count"
    );
    let mut result = format!("{head}{BRIDGE}");
    for line in retained.lines() {
        if !removed.remove(line) {
            result.push_str(line);
            result.push('\n');
        }
    }
    let dispatch = "            return opcode switch";
    let load = "            if (LoadRules(";
    ensure!(
        removed.is_empty()
            && result.matches(dispatch).count() == 1
            && result.matches(load).count() == 1,
        "Unexpected SPIR-V dispatch or initializer"
    );
    Ok(result.replace(dispatch, SELECT).replace(load, LOAD))
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let root = tree.join("dm/third_party/ryujinx/src");
    for (file, digest) in [
        (
            "Ryujinx.Graphics.Shader/IntermediateRepresentation/Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "Ryujinx.Graphics.Shader/Translation/AggregateType.cs",
            "0dc4a1eca954c38efdd8c43f2db606803aa283af043f852f4c6251e047406eb7",
        ),
        (
            "Spv.Generator/spirv.cs",
            "ec579210692eca52a153e9510b715bdb46262baf607cba1dc90fe5168c96150a",
        ),
        (
            "Spv.Generator/Autogenerated/CoreGrammar.cs",
            "fc2c0a731bb99afbc6c723eb18d5fa60b5015baeb66744f7b9435c887fe64953",
        ),
        (
            "Spv.Generator/Autogenerated/GlslStd450Grammar.cs",
            "702963d4457b4d7183ef328e4dd111773c1eec3af64e57f1d9cbf9683ccfc508",
        ),
    ] {
        pinned(&root.join(file), digest)?;
    }
    let path = root.join("Ryujinx.Graphics.Shader/CodeGen/Spirv/Instructions.cs");
    let instructions = lower(&pinned(
        &path,
        "866ebcf332a7e338883cd832a00ed80af14c47c9b933afae307298c6c2b502f0",
    )?)?;
    let emitter = root.join("Spv.Generator/FeoSelected.cs");
    let mut module = pinned(
        &emitter,
        "62f1961aa329771910f48984f5d738d9ebcfb12ea1381cee2bb7b53abe97adf5",
    )?;
    let insert = module
        .find("        public Instruction EmitSelected(")
        .context("Missing SPIR-V emitter")?;
    module.insert_str(insert, EFFECT);
    fs::write(emitter, module)?;
    fs::write(path, instructions)?;
    Ok(())
}
