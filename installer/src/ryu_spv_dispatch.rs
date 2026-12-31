// SPDX-License-Identifier: MIT
//! Replace the pinned scalar wrappers and their per-context delegate cache
//! with one immutable Rust instruction table in the disposable AOT sources.
use crate::pinned;
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeSet, fs, path::Path};

// Access Module's private ID allocator and append point in the same assembly.
// The arguments have already been evaluated, including any nested operations.
const EMITTER: &str = r#"namespace Spv.Generator
{
    public partial class Module
    {
        public Instruction EmitSelected(Specification.Op opcode, int glsl, Instruction type,
            int count, Instruction a, Instruction b, Instruction c, Instruction d)
        {
            Instruction import = glsl == 0 ? null : AddExtInstImport("GLSL.std.450");
            Instruction result = NewInstruction(opcode, GetNewId(), type);
            if (import != null)
            {
                result.AddOperand(import);
                result.AddOperand((LiteralInteger)glsl);
            }
            result.AddOperand(a);
            if (count >= 2) result.AddOperand(b);
            if (count >= 3) result.AddOperand(c);
            if (count >= 4) result.AddOperand(d);
            AddToFunctionDefinitions(result);
            return result;
        }
    }
}
"#;

const BRIDGE: &str = r#"        // Eight-byte rows from translator/src/spv_dispatch.rs, indexed by IR and precision.
        private readonly record struct Rule(byte Opcode, byte Glsl, byte Flags, byte Result,
                                            byte A, byte B, byte C, byte D);

        [System.Runtime.CompilerServices.InlineArray((int)Instruction.Count * 4)]
        private struct DispatchTable { private Rule _first; }
        private static readonly DispatchTable Rules;

        [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_spv_dispatch")]
        private static extern int LoadRules(out DispatchTable table, int bytes);

        static Instructions()
        {
            if (LoadRules(out Rules, System.Runtime.CompilerServices.Unsafe.SizeOf<DispatchTable>()) != 0)
                throw new InvalidOperationException("SPIR-V dispatch table size mismatch");
        }

        private static OperationResult EmitSelected(CodeGenContext context, AstOperation operation, Rule rule)
        {
            const byte Precise = 1, FirstBeforeType = 2, Atomic = 4;
            if ((rule.Flags & Atomic) != 0)
                return GenerateAtomicMemoryBinary(context, operation, (Op)rule.Opcode);

            int count = rule.B == 0 ? 1 : rule.C == 0 ? 2 : rule.D == 0 ? 3 : 4;
            if (operation.SourcesCount < count) throw new IndexOutOfRangeException();
            AggregateType result = (AggregateType)rule.Result;
            bool firstBeforeType = (rule.Flags & FirstBeforeType) != 0;
            SpvInstruction type = firstBeforeType ? null : context.GetType(result);
            SpvInstruction a = context.Get((AggregateType)rule.A, operation.GetSource(0));
            if (firstBeforeType) type = context.GetType(result);
            SpvInstruction b = count >= 2 ? context.Get((AggregateType)rule.B, operation.GetSource(1)) : null;
            SpvInstruction c = count >= 3 ? context.Get((AggregateType)rule.C, operation.GetSource(2)) : null;
            SpvInstruction d = count >= 4 ? context.Get((AggregateType)rule.D, operation.GetSource(3)) : null;
            // The original integer delegate is null for floating-point-only operations.
            if (rule.Opcode == 0) throw new NullReferenceException();
            SpvInstruction value = context.EmitSelected((Op)rule.Opcode, rule.Glsl, type, count, a, b, c, d);
            if ((rule.Flags & Precise) != 0 && (!context.HostCapabilities.ReducedPrecision || operation.ForcePrecise))
                context.Decorate(value, Decoration.NoContraction);
            return new OperationResult(result, value);
        }

"#;

const SELECT: &str = r#"            Rule rule = Rules[((int)opcode << 2) | (((int)operation.Inst >> 16) & 3)];
            if (rule.Result != 0 || rule.Opcode != 0) return EmitSelected(context, operation, rule);
            return opcode switch"#;

fn lower(source: &str) -> Result<String> {
    // ryu_spirv_types has verified both the source and the IR and generated
    // the direct-call switch. Keep all non-scalar cases in that switch.
    let (head, rest) = source
        .split_once("        private static OperationResult GenerateCompare(\n")
        .context("Missing SPIR-V comparison helpers")?;
    let (_, rest) = rest
        .split_once("SpvInstruction> emitU)\n        {\n            bool bounded = ")
        .context("Missing SPIR-V atomic emitter")?;
    let (memory, _) = rest
        .split_once("        private static OperationResult GenerateUnary(\n")
        .context("Missing SPIR-V arithmetic helpers")?;
    let (dispatch, handlers) = head.split_at(
        head.find("        private static OperationResult GenerateAbsolute(")
            .context("Missing SPIR-V scalar handlers")?,
    );
    let mut removed = BTreeSet::new();
    let mut kept = String::new();
    for block in handlers.split_inclusive("\n        }\n") {
        let Some((_, signature)) = block.split_once("private static OperationResult Generate")
        else {
            kept.push_str(block);
            continue;
        };
        let (name, _) = signature
            .split_once('(')
            .context("Invalid SPIR-V handler")?;
        if block.contains("context.Delegates.")
            || name.starts_with("Convert")
            || matches!(
                name,
                "ConditionalSelect" | "FindLSB" | "FindMSBS32" | "FindMSBU32" | "IsNan"
            )
        {
            ensure!(removed.insert(name), "Duplicate scalar handler for {name}");
        } else {
            kept.push_str(block);
        }
    }
    ensure!(
        removed.len() == 77,
        "Unexpected SPIR-V scalar handler count"
    );
    let mut result = String::new();
    for line in dispatch.lines() {
        if let Some((name, _)) = line
            .trim()
            .strip_prefix("Instruction.")
            .and_then(|s| s.split_once(" => "))
            && removed.remove(name)
        {
            continue;
        }
        if line == "            return opcode switch" {
            result.push_str(SELECT);
        } else {
            result.push_str(line);
        }
        result.push('\n');
    }
    ensure!(
        removed.is_empty() && result.contains(SELECT),
        "Missing SPIR-V dispatch entries"
    );
    result.push_str(BRIDGE);
    result.push_str(&kept);
    result.push_str("        private static OperationResult GenerateAtomicMemoryBinary(CodeGenContext context, AstOperation operation, Op opcode)\n        {\n            bool bounded = ");
    let emit = "emitU(type, ptr, one, zero, value)";
    ensure!(
        memory.matches(emit).count() == 1,
        "Unexpected SPIR-V atomic call"
    );
    result.push_str(&memory.replace(
        emit,
        "context.EmitSelected(opcode, 0, type, 4, ptr, one, zero, value)",
    ));
    result.push_str("    }\n}\n");
    ensure!(
        !result.contains("context.Delegates"),
        "Unexpected SPIR-V delegate use"
    );
    Ok(result)
}

/// Called by ryu_spirv_types after verifying Instructions.cs and creating
/// the direct dispatch switch. Only write to the disposable source tree.
pub(crate) fn apply(shader: &Path, instructions: &str) -> Result<()> {
    let codegen = shader.join("CodeGen/Spirv");
    let generator = shader.join("../Spv.Generator");
    for (name, digest) in [
        (
            "CoreGrammar.cs",
            "fc2c0a731bb99afbc6c723eb18d5fa60b5015baeb66744f7b9435c887fe64953",
        ),
        (
            "GlslStd450Grammar.cs",
            "702963d4457b4d7183ef328e4dd111773c1eec3af64e57f1d9cbf9683ccfc508",
        ),
    ] {
        pinned(&generator.join("Autogenerated").join(name), digest)?;
    }
    let delegates = codegen.join("SpirvDelegates.cs");
    pinned(
        &delegates,
        "e1fa96d2cdc891aade02a739516b19894926d4fa609aa9fe610f5da1203dfa17",
    )?;
    let context = codegen.join("CodeGenContext.cs");
    let source = pinned(
        &context,
        "febfcff058604e6eb1ae2599ca3ca73d22039877a14925dc069c4af4b5cb9cb2",
    )?;
    let source = source
        .replace("        public SpirvDelegates Delegates { get; }\n", "")
        .replace("\n            Delegates = new SpirvDelegates(this);\n", "");
    ensure!(
        !source.contains("SpirvDelegates"),
        "Unexpected SPIR-V delegate cache"
    );
    let output = lower(instructions)?;
    fs::write(generator.join("FeoSelected.cs"), EMITTER)?;
    fs::write(codegen.join("Instructions.cs"), output)?;
    fs::write(context, source)?;
    fs::remove_file(delegates)?;
    Ok(())
}
