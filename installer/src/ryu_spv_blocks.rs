// SPDX-License-Identifier: MIT
//! Run after ryu_spv_resources and ryu_spv_modes and before SPIR-V grammar
//! selection. The managed side keeps the live compiler objects and labels.
use crate::{hash, pinned};
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const SHADER: &str = "dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader";
const DECLARATIONS: &str = "fd325d87b5017ba6756bea2f4b45f3ab9d287f24fec10feb5821593a864585a3";
const GENERATOR: &str = "9e087a8aa048126868d110533caf9336f5748e891ad636db54e193ca8ecd0270";

const VERTEX: &str = r#"        private readonly record struct VertexMember(int BuiltIn, IoVariable Feedback);
        [InlineArray(4)]
        private struct VertexMembers { private VertexMember _first; }
        private readonly record struct VertexBlock(StorageClass Storage, int Array, int Length,
            int Invariant, int Passthrough, VertexMembers Members);
        private static readonly string[] VertexNames = ["gl_Position", "gl_PointSize", "gl_ClipDistance", "gl_CullDistance"];

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_spv_vertices")]
        private static extern int PlanVertices(in Interface state, int bytes, ref VertexBlock first, int stride);

        private static void DeclarePerVertexBlock(CodeGenContext context, in Interface state)
        {
            Span<VertexBlock> blocks = stackalloc VertexBlock[2];
            int count = PlanVertices(in state, Unsafe.SizeOf<Interface>(), ref blocks[0], Unsafe.SizeOf<VertexBlock>());
            if ((uint)count > 2) throw new InvalidOperationException("Invalid SPIR-V vertex block ABI");
            foreach (var block in blocks[..count])
            {
                var members = block.Members;
                var type = context.TypeStruct(true, context.TypeVector(context.TypeFP32(), 4), context.TypeFP32(),
                    context.TypeArray(context.TypeFP32(), context.Constant(context.TypeU32(), 8)),
                    context.TypeArray(context.TypeFP32(), context.Constant(context.TypeU32(), 1)));
                context.Name(type, "gl_PerVertex");
                for (int i = 0; i < 4; i++) context.MemberName(type, i, VertexNames[i]);
                context.Decorate(type, Decoration.Block);
                if (block.Invariant != 0) context.MemberDecorate(type, 0, Decoration.Invariant);
                for (int i = 0; i < 4; i++) context.MemberDecorate(type, i, Decoration.BuiltIn, (LiteralInteger)members[i].BuiltIn);

                for (int i = 0; i < 4; i++)
                {
                    var io = members[i].Feedback;
                    if (io == IoVariable.Invalid || !context.Definitions.TryGetTransformFeedbackOutput(io, 0, 0, out var xfb)) continue;
                    context.MemberDecorate(type, i, Decoration.XfbBuffer, (LiteralInteger)xfb.Buffer);
                    context.MemberDecorate(type, i, Decoration.XfbStride, (LiteralInteger)xfb.Stride);
                    context.MemberDecorate(type, i, Decoration.Offset, (LiteralInteger)xfb.Offset);
                }

                var data = block.Array == 0 ? type : context.TypeArray(type, context.Constant(context.TypeU32(), block.Length));
                var variable = context.Variable(context.TypePointer(block.Storage, data), block.Storage);
                bool input = block.Storage == StorageClass.Input;
                if (input) context.Name(variable, "gl_in");
                context.AddGlobalVariable(variable);
                var key = new IoDefinition(input ? StorageKind.Input : StorageKind.Output, IoVariable.Position);
                (input ? context.Inputs : context.Outputs).Add(key, variable);
                if (block.Passthrough != 0)
                    for (int i = 0; i < 4; i++) context.MemberDecorate(type, i, Decoration.PassthroughNV);
            }
        }

"#;

const SPLIT: &str = r#"        private readonly record struct Interpolation(int Decoration, int Mixed);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_spv_interpolation")]
        private static extern int PlanInterpolation(ref ImapPixelType input, ref Interpolation output, int count, int stride);

        private static void DeclareSplitIndexedFragmentInputs(CodeGenContext context, AggregateType varType)
        {
            int count = IoMap.GetSpirvBuiltInArrayLength(IoVariable.UserDefined);
            var elemType = context.GetType(varType & ~AggregateType.Array);
            var elemPtrType = context.TypePointer(StorageClass.Input, elemType);
            var splitInputs = new SpvInstruction[count];
            var inputs = context.Definitions.ImapTypes;
            Span<Interpolation> plan = stackalloc Interpolation[count];
            if (inputs.Length < count) throw new IndexOutOfRangeException();
            if (PlanInterpolation(ref inputs[0], ref plan[0], count, Unsafe.SizeOf<ImapPixelType>()) != 0)
                throw new InvalidOperationException("Invalid SPIR-V interpolation ABI");
            for (int i = 0; i < count; i++)
            {
                var imap = inputs[i];
                if (plan[i].Mixed != 0)
                    context.Logger.Log($"Indexed fragment input location {i} has mixed component interpolation modes ({imap.X}, {imap.Y}, {imap.Z}, {imap.W}); using {imap.GetFirstUsedType()}.");
                var elemVar = context.Variable(elemPtrType, StorageClass.Input);
                context.Decorate(elemVar, Decoration.Location, (LiteralInteger)i);
                if (plan[i].Decoration != 0) context.Decorate(elemVar, (Decoration)plan[i].Decoration);
                context.AddGlobalVariable(elemVar);
                splitInputs[i] = elemVar;
            }
"#;

const FLOW: &str = r#"        private const int SelectParent = 1, SelectElse = 2, Reject = 3, LoopStart = 4,
            LoopBack = 5, Merge = 6, ReturnVoid = 7, Reenter = 8;

        [System.Runtime.InteropServices.SuppressGCTransition]
        [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_spv_flow")]
        private static extern int Flow(int phase, AstBlockType kind, AstBlockType next, Instruction tail);

        private static Instruction Tail(AstBlock b) => b.Last is AstOperation op ? op.Inst : 0;

        private static void Generate(CodeGenContext context, AstBlock block)
        {
            AstBlockVisitor visitor = new(block);
            context.LoopTargets = new();
            visitor.BlockEntered += (_, e) =>
            {
                var b = e.Block;
                var next = AstHelper.Next(b) as AstBlock;
                int step = Flow(0, b.Type, next?.Type ?? AstBlockType.Main, 0);
                if (step == Reject)
                    throw new InvalidOperationException("SPIR-V code generation expects nested Else/If blocks, not ElseIf.");
                if (step is SelectParent or SelectElse)
                {
                    var condition = context.Get(AggregateType.Bool, b.Condition);
                    context.SelectionMerge(context.GetNextLabel(b.Parent), SelectionControlMask.MaskNone);
                    context.BranchConditional(condition, context.GetNextLabel(b),
                        context.GetNextLabel(step == SelectElse ? next : b.Parent));
                }
                else if (step == LoopStart)
                {
                    var target = context.Label();
                    context.LoopTargets.Add(b, (context.NewBlock(), target));
                    context.LoopMerge(context.GetNextLabel(b.Parent), target, LoopControlMask.MaskNone);
                    context.Branch(context.GetFirstLabel(b));
                }
                context.EnterBlock(b);
            };
            visitor.BlockLeft += (_, e) =>
            {
                var b = e.Block;
                if (b.Parent == null) return;
                var next = AstHelper.Next(b) as AstBlock;
                int step = Flow(1, b.Type, next?.Type ?? AstBlockType.Main, Tail(b));
                if ((step & ~Reenter) == LoopBack)
                {
                    var (header, target) = context.LoopTargets[b];
                    context.Branch(target);
                    context.AddLabel(target);
                    var condition = context.Get(AggregateType.Bool, b.Condition);
                    context.BranchConditional(condition, header, context.GetNextLabel(b.Parent));
                }
                else if ((step & ~Reenter) == Merge) context.Branch(context.GetNextLabel(b.Parent));
                if ((step & Reenter) != 0) context.EnterBlock(b.Parent);
            };

"#;

fn declarations(src: &str) -> Result<String> {
    let (start, src) = src
        .split_once("        private static void DeclarePerVertexBlock(")
        .context("Missing per-vertex block")?;
    let (_, src) = src
        .split_once("        private readonly record struct Interface(")
        .context("Missing per-vertex input record")?;
    let (interface, src) = src
        .split_once("        private static void DeclareSplitIndexedFragmentInputs(")
        .context("Missing indexed fragment inputs")?;
    let (_, tail) = src
        .split_once("            context.IndexedFragmentInputs = splitInputs;")
        .context("Missing indexed fragment result")?;
    let call = "DeclarePerVertexBlock(context);";
    ensure!(
        interface.matches(call).count() == 1,
        "Unexpected vertex interface"
    );
    let interface = interface.replace(call, "DeclarePerVertexBlock(context, in state);");
    Ok(format!(
        "{start}{VERTEX}        private readonly record struct Interface({interface}{SPLIT}\n            context.IndexedFragmentInputs = splitInputs;{tail}"
    ))
}

fn generator(src: &str) -> Result<String> {
    let (head, src) = src
        .split_once("            // Functions must always end with a return.")
        .context("Missing final SPIR-V return")?;
    let (_, src) = src
        .split_once("            context.FunctionEnd();")
        .context("Missing SPIR-V function end")?;
    let (entry, src) = src
        .split_once("        private static void Generate(CodeGenContext context, AstBlock block)")
        .context("Missing block emission")?;
    let (_, tail) = src
        .split_once("            foreach (IAstNode node in visitor.Visit())")
        .context("Missing block traversal")?;
    Ok(format!(
        "{head}            if (Flow(2, AstBlockType.Main, AstBlockType.Main, Tail(function.MainBlock)) == ReturnVoid) context.Return();\n            context.FunctionEnd();{entry}{FLOW}            foreach (IAstNode node in visitor.Visit()){tail}"
    ))
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join(SHADER);
    // Other passes can rewrite methods in these files. Only the enum
    // declarations and explicit ImapPixelType layout are part of this ABI.
    for (file, marker, digest) in [
        (
            "StructuredIr/AstBlockType.cs",
            "enum AstBlockType",
            "c78eeaa65b5b4940959598187343c816ecf3fd5601f9c9ec817aed6cd7ca60a3",
        ),
        (
            "IntermediateRepresentation/Instruction.cs",
            "enum Instruction",
            "5cd5c07dd804b2e28d2691d4a1cc8ab876ae87827664797472bf58acb695e6a2",
        ),
        (
            "IntermediateRepresentation/IoVariable.cs",
            "enum IoVariable",
            "e6f1e8436dd87de8ef1188a91a987efc848eaea48f19a2a2aa3f7fac3cb18a8f",
        ),
        (
            "Translation/ShaderHeader.cs",
            "enum PixelImap",
            "4ca1ad63e11730c6ef25f5b8c2485b1e57ba2b5a02c872d0ad45594dcf81e05f",
        ),
        (
            "Translation/ShaderHeader.cs",
            "[StructLayout(LayoutKind.Explicit, Size = 8)]\n    readonly struct ImapPixelType",
            "74f222f9776cfb3bdbd7f77bc71c6e6b710748c4fa4c94af1b90425bd67e6be3",
        ),
    ] {
        let path = shader.join(file);
        ensure!(
            path.symlink_metadata()?.is_file(),
            "Expected regular SPIR-V input {file}"
        );
        let source = fs::read_to_string(path)?;
        let body = source
            .split_once(marker)
            .and_then(|(_, body)| body.split_once("\n    }"))
            .with_context(|| format!("Missing {marker} in {file}"))?
            .0;
        ensure!(
            hash(body.as_bytes()) == digest,
            "Unexpected {marker} in {file}"
        );
    }
    let dir = shader.join("CodeGen/Spirv");
    let decl = dir.join("Declarations.cs");
    let code = dir.join("SpirvGenerator.cs");
    let adapted = declarations(&pinned(&decl, DECLARATIONS)?)?;
    let generated = generator(&pinned(&code, GENERATOR)?)?;
    fs::write(&decl, adapted)?;
    fs::write(&code, generated)?;
    Ok(())
}
