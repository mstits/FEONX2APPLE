// SPDX-License-Identifier: MIT
//! Bind StructuredProgram to the lowering plans in the shared IR table.
use crate::pinned;
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const PLAN: &str = r#"        // Matches ir_lowering::Plan in the instruction trait table.
        internal enum Flow : byte { Statement, LeaveBlock, ByReference }
        internal enum Source : byte { Operation, Forward, Comment }
        internal enum ResultType : byte { Signature, Uses, TypedSelect, ImageFormat }
        internal enum Width : byte { Scalar, ComponentMask, GlobalWords }
        internal enum Access : byte { None, Read, Write }
        internal struct Plan
        {
            public byte Logical;
            public Flow Flow;
            public Source Source;
            public ResultType Result;
            public Width Width;
            public Access Access;
            public ushort Helpers;
        }

"#;

// Keep the managed AST object identities and insertion order, in particular
// the by-reference SPIR-V input temporaries before the call's output locals.
const INPUTS: &str = r#"            int first = 0;
            int inputCount = 0;
            if (plan.Flow == Flow.ByReference && targetLanguage == TargetLanguage.Spirv)
            {
                Operand callee = operation.GetSource(0);
                Debug.Assert(callee.Type == OperandType.Constant);
                sources[0] = new AstOperand(OperandType.Constant, callee.Value);
                inputCount = functions[callee.Value].InArgumentsCount;
                first = 1;
            }

            for (int index = first; index < sourcesCount; index++)
            {
                IAstNode source = context.GetOperandOrCbLoad(operation.GetSource(index));
                if (index - first < inputCount)
                {
                    AstOperand temp = context.NewTemp(FuncParameterType);
                    temp.AddressTaken = true;
                    context.AddNode(new AstAssignment(temp, source));
                    source = temp;
                }

                sources[index] = source;
            }

"#;

// Both paths must query the signature before overriding a texture's type.
// A multi-word load is sized by its destinations, a texture by its mask.
const VECTOR: &str = r#"            if (vectorDest && componentsCount > 1)
            {
                AggregateType destElemType = InstructionInfo.GetDestVarType(inst);
                if (operation is TextureOperation texOp)
                {
                    if (plan.Result == ResultType.ImageFormat) destElemType = texOp.Format.GetComponentType();
                }
                else if (storageKind == StorageKind.GlobalMemoryVector)
                {
                    destElemType = AggregateType.U32;
                }

                AstOperation source = BuildOperation();
                AggregateType shape = componentsCount <= 4 ? InstructionInfo.Vector(componentsCount) : 0;
                AstOperand destVec = context.NewTemp(destElemType | shape);
"#;

const SCALAR: &str = r#"                if (plan.Logical != 0 && Array.TrueForAll(sources, static node =>
                    node is AstOperand { VarType: AggregateType.Bool }))
                {
                    inst = (Instruction)plan.Logical;
                }

                if (plan.Result is ResultType.Uses or ResultType.TypedSelect)
                {
                    dest.VarType = GetVarTypeFromUses(operation.Dest);
                    if (plan.Result == ResultType.TypedSelect && dest.VarType == AggregateType.FP32)
                    {
                        inst |= Instruction.FP32;
                    }
                }
                else
                {
                    dest.VarType = InstructionInfo.GetDestVarType(inst);
                }

                if (plan.Result == ResultType.ImageFormat && operation is TextureOperation image)
                {
                    dest.VarType = image.Format.GetComponentType();
                }

                IAstNode source = plan.Source == Source.Forward && operation is not TextureOperation
                    ? sources[0]
                    : BuildOperation();
                context.AddNode(new AstAssignment(dest, source));
            }
            else if (plan.Source == Source.Comment)
            {
                context.AddNode(new AstComment(((CommentNode)operation).Comment));
            }
            else
            {
                context.AddNode(BuildOperation());
            }

            context.Info.HelperFunctionsMask |= (HelperFunctionsMask)plan.Helpers;
        }

"#;

// A forwarded value follows the first unseen local and stops scanning its
// siblings. There can only be one pending operand, so a queue isn't needed.
// Keep identity and enumeration order with the owner of the managed graph.
const USES: &str = r#"            HashSet<Operand> visited = null;
            Operand pending = dest;
            do
            {
                Operand operand = pending;
                pending = null;
                foreach (INode use in operand.UseOps)
                {
                    if (use is not Operation operation) continue;

                    if (operation.Inst.Lowering().Source == Source.Forward)
                    {
                        Operand next = operation.Dest;
                        if (next.Type != OperandType.LocalVariable)
                        {
                            return OperandInfo.GetVarType(next.Type);
                        }

                        if (next == dest) continue;
                        visited ??= [];
                        if (!visited.Add(next)) continue;
                        pending = next;
                        break;
                    }

                    for (int index = 0; index < operation.SourcesCount; index++)
                    {
                        if (operation.GetSource(index) == operand)
                        {
                            return InstructionInfo.GetSrcVarType(operation.Inst, index);
                        }
                    }
                }
            } while (pending != null);


"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let dir = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    let path = dir.join("StructuredIr/StructuredProgram.cs");
    // ryu_scopes adapts block entry before this pass; ryu_ir_traits consumes
    // the original Instruction enum only after all its consumers are pinned.
    let mut program = pinned(
        &path,
        "8035aeca06bf97f057e1da583a28184eb06540975d1baa1ece62f3ea1df12236",
    )?;
    pinned(
        &dir.join("IntermediateRepresentation/Instruction.cs"),
        "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
    )?;
    pinned(
        &dir.join("StructuredIr/HelperFunctionsMask.cs"),
        "fc96b24ca138122f38e1cd6bedfaca8f2036833f7f51d55c48b858061d8d8eb6",
    )?;

    let end = program
        .find("        private static bool AreAllSourceTypesEqual")
        .context("Missing managed opcode predicates")?;
    program.truncate(end);
    program.push_str("    }\n}\n");
    let class = program
        .find("        // TODO: Eventually")
        .context("Missing structured class")?;
    program.insert_str(class, PLAN);
    for (start, stop, replacement) in [
        (
            "                for (int i = 0; i < inArguments",
            "                context.EnterFunction",
            "                Array.Fill(inArguments, FuncParameterType);\n                Array.Fill(outArguments, FuncParameterType);\n\n",
        ),
        (
            "            if (inst == Instruction.Call &&",
            "            for (int index = 0; index < outDestsCount",
            INPUTS,
        ),
        (
            "            AstTextureOperation GetAstTextureOperation",
            "                if ((texOp.Type",
            r#"            AstOperation BuildOperation()
            {
                if (operation is not TextureOperation texOp)
                {
                    return new AstOperation(inst, storageKind, operation.ForcePrecise,
                        operation.Index, sources, sourcesCount);
                }

"#,
        ),
        (
            "            if (vectorDest && componentsCount > 1)",
            "            context.AddNode(new AstAssignment(destVec",
            VECTOR,
        ),
        (
            "                // If all the sources are bool",
            "        private static AggregateType GetVarTypeFromUses",
            SCALAR,
        ),
        (
            "            HashSet<Operand> visited",
            "            return AggregateType.S32;",
            USES,
        ),
    ] {
        let begin = program.find(start).context("Missing lowering boundary")?;
        let end = program.find(stop).context("Missing lowering boundary")?;
        ensure!(begin < end, "Unexpected lowering layout");
        program.replace_range(begin..end, replacement);
    }

    for (from, to) in [
        (
            "if (IsBranchInst(operation.Inst))",
            "Plan plan = operation.Inst.Lowering();\n                        if (plan.Flow == Flow.LeaveBlock)",
        ),
        (
            "AddOperation(context, operation, targetLanguage, functions);",
            "AddOperation(context, operation, targetLanguage, functions, plan);",
        ),
        (
            "IReadOnlyList<Function> functions)",
            "IReadOnlyList<Function> functions, Plan plan)",
        ),
        (
            "inst is Instruction.Load or Instruction.Store",
            "plan.Access != Access.None",
        ),
        (
            "inst == Instruction.Load && operation.SourcesCount",
            "plan.Access == Access.Read && operation.SourcesCount",
        ),
        (
            "inst == Instruction.Load",
            "plan.Width == Width.GlobalWords",
        ),
        (
            "IsVectorDestInst(inst)",
            "plan.Width == Width.ComponentMask",
        ),
        ("inst == Instruction.Call", "plan.Flow == Flow.ByReference"),
    ] {
        ensure!(program.contains(from), "Missing lowering call site {from}");
        program = program.replace(from, to);
    }
    fs::write(path, program)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires pinned Ryujinx shader IR"]
    fn lowering_follows_scopes_and_checks_inputs() -> Result<()> {
        let root = "dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader";
        let pin = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../engine")
            .join(root);
        let stage = tempfile::tempdir()?;
        let dir = stage.path().join(root);
        fs::create_dir_all(dir.join("StructuredIr"))?;
        fs::create_dir_all(dir.join("IntermediateRepresentation"))?;
        let program = "StructuredIr/StructuredProgram.cs";
        let helpers = "StructuredIr/HelperFunctionsMask.cs";
        let opcodes = "IntermediateRepresentation/Instruction.cs";
        for file in [
            program,
            helpers,
            opcodes,
            "StructuredIr/StructuredProgramContext.cs",
        ] {
            fs::copy(pin.join(file), dir.join(file))?;
        }
        assert!(apply(stage.path()).is_err());
        crate::ryu_scopes::apply(stage.path())?;
        let original = fs::read(dir.join(program))?;
        for file in [program, helpers, opcodes] {
            let path = dir.join(file);
            let bytes = fs::read(&path)?;
            fs::write(&path, "unexpected revision")?;
            assert!(apply(stage.path()).is_err());
            fs::write(path, bytes)?;
            assert_eq!(fs::read(dir.join(program))?, original);
        }
        apply(stage.path())?;
        let lowered = fs::read_to_string(dir.join(program))?;
        assert!(lowered.contains("Plan plan = operation.Inst.Lowering();"));
        assert!(lowered.contains("context.PrepareBlocks(blocks);"));
        assert!(lowered.contains("context.ResourceManager.NoteUniformRead("));
        assert!(lowered.contains("context.ResourceManager.NoteBufferResource("));
        assert!(!lowered.contains("IsBranchInst("));
        assert!(!lowered.contains("GetLogicalFromBitwiseInst("));
        Ok(())
    }
}
