// SPDX-License-Identifier: MIT
//! Bind buffer layout and interface planning on the disposable translator.
//! Run after ryu_spirv_types, whose pinned rewrite supplies EnumConversion.Io.
use crate::pinned;
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const SHADER: &str = "dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader";
const DECLARATIONS: &str = "718c8e8d708d4dba7ac0131211c44f34803bc04ef2b2d311532c77bb441b86eb";

const FIELDS: &str = r#"        private readonly record struct FieldLayout(AggregateType Type, int Length,
            int Layout, int Offset = 0, int Stride = 0);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_spv_fields")]
        private static extern int LayoutFields(ref FieldLayout first, int count, int stride);

        private static void DeclareBuffers(CodeGenContext context, IEnumerable<BufferDefinition> buffers, bool isBuffer)
        {
            int count = 0;
            foreach (var buffer in buffers) count = checked(count + buffer.Type.Fields.Length);
            Span<FieldLayout> layouts = count <= 64 ? stackalloc FieldLayout[count] : new FieldLayout[count];
            int next = 0;
            foreach (var buffer in buffers)
            {
                int layout = (int)buffer.Layout;
                foreach (var field in buffer.Type.Fields)
                {
                    layouts[next++] = new(field.Type, field.ArrayLength, layout);
                    layout = -1;
                }
            }
            if (count != 0 && LayoutFields(ref layouts[0], count, Unsafe.SizeOf<FieldLayout>()) != 0)
                throw new InvalidOperationException("SPIR-V field layout size mismatch");

            next = 0;
            HashSet<SpvInstruction> decoratedTypes = [];
            foreach (var buffer in buffers)
            {
                int setIndex = context.TargetApi == TargetApi.Vulkan ? buffer.Set : 0;
                var fields = layouts.Slice(next, buffer.Type.Fields.Length);
                next += fields.Length;
                SpvInstruction[] structFieldTypes = new SpvInstruction[fields.Length];
                for (int i = 0; i < fields.Length; i++)
                {
                    ref readonly var field = ref fields[i];
                    var type = structFieldTypes[i] = context.GetType(field.Type, field.Length);
                    if (field.Stride >= 0)
                    {
                        if (decoratedTypes.Add(type))
                            context.Decorate(type, Decoration.ArrayStride, (LiteralInteger)field.Stride);
                        Debug.Assert(field.Length > 0 || i == fields.Length - 1);
                    }
                }

"#;

const INTERFACE: &str = r#"        private readonly record struct Interface(int Stage, int DualSource, int Indexed, int Vertices,
            int Threads, int GpPassthrough, int SupportsPassthrough, int ReducedPrecision, int PassthroughMask);
        private readonly record struct Annotation(int Code, int Operand);
        [InlineArray(4)]
        private struct Annotations { private Annotation _first; }
        private readonly record struct Plan(int Action, AggregateType Type, int OuterLength, Annotations Decorations);
        private readonly record struct IoRow(IoDefinition Definition, EnumConversion.Io Map, AggregateType CustomType,
            PixelImap Mode, int FeedbackWidth, int PatchLocation, Plan Plan = default);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_spv_interface")]
        private static extern int PlanInterface(in Interface state, int bytes, ref IoRow first, int count, int stride);

        private static void DeclareInputsAndOutputs(CodeGenContext context, StructuredProgramInfo info)
        {
            var defs = context.Definitions;
            var host = context.HostCapabilities;
            Interface state = new((int)defs.Stage, defs.DualSourceBlend ? 1 : 0, defs.IaIndexing ? 1 : 0,
                defs.InputTopology.InputVertexCount, defs.ThreadsPerInputPrimitive, defs.GpPassthrough ? 1 : 0,
                host.SupportsGeometryShaderPassthrough ? 1 : 0, host.ReducedPrecision ? 1 : 0,
                context.AttributeUsage?.PassthroughAttributes ?? 0);

            int count = info.IoDefinitions.Count;
            Span<IoRow> rows = count <= 32 ? stackalloc IoRow[count] : new IoRow[count];
            int next = 0;
            foreach (var io in info.IoDefinitions)
            {
                var map = EnumConversion.Variable(io.IoVariable);
                bool output = io.StorageKind.IsOutput();
                int width = 0, patchLocation = 0;
                var custom = AggregateType.Invalid;
                var mode = PixelImap.Unused;
                if (io.IoVariable == IoVariable.UserDefined)
                {
                    if (defs.Stage == ShaderStage.Fragment)
                        mode = defs.ImapTypes[io.Location].GetFirstUsedType();
                    custom = defs.GetUserDefinedType(io.Location, output);
                    if (defs.HasTransformFeedbackOutputs(output))
                        width = defs.GetTransformFeedbackOutputComponents(io.Location, io.Component);
                    if (io.StorageKind.IsPerPatch())
                        patchLocation = context.AttributeUsage.GetPerPatchAttributeLocation(io.Location);
                }
                else if (io.IoVariable == IoVariable.FragmentOutputColor)
                    custom = defs.GetFragmentOutputColorType(io.Location);
                else if (io.IoVariable != IoVariable.UserDefinedPerVertex && map.Type == AggregateType.Invalid)
                    throw new InvalidOperationException($"Unknown variable {io.IoVariable}.");
                rows[next++] = new(io, map, custom, mode, width, patchLocation);
            }

            if (count != 0 && PlanInterface(in state, Unsafe.SizeOf<Interface>(), ref rows[0], count, Unsafe.SizeOf<IoRow>()) != 0)
                throw new InvalidOperationException("Invalid SPIR-V declaration plan");
            foreach (ref readonly var row in rows) EmitInterface(context, in row);
            DeclarePerVertexBlock(context);
        }

        private static void EmitInterface(CodeGenContext context, in IoRow row)
        {
            const int Skip = 0, WrapArray = 2, Split = 3, NamePerVertex = -1;
            var plan = row.Plan;
            if (plan.Action == Skip) return;
            if (plan.Action == Split)
            {
                DeclareSplitIndexedFragmentInputs(context, plan.Type);
                return;
            }
            var ioDefinition = row.Definition;
            var ioVariable = ioDefinition.IoVariable;
            bool isOutput = ioDefinition.StorageKind.IsOutput();
            bool isPerPatch = ioDefinition.StorageKind.IsPerPatch();
            var storage = isOutput ? StorageClass.Output : StorageClass.Input;
            var type = context.GetType(plan.Type, row.Map.Length);
            if (plan.Action == WrapArray)
                type = context.TypeArray(type, context.Constant(context.TypeU32(), plan.OuterLength));
            var spvVar = context.Variable(context.TypePointer(storage, type), storage);

            // Positive codes carry literals, negative flags are operand-free.
            var decorations = plan.Decorations;
            foreach (var (code, value) in decorations)
            {
                if (code == 0) break;
                if (code == NamePerVertex)
                    context.Name(spvVar, $"dm_pv{value / 3}_{value % 3}");
                else if (code < 0)
                    context.Decorate(spvVar, (Decoration)(-code));
                else
                    context.Decorate(spvVar, (Decoration)code, (LiteralInteger)value);
            }

            if (isOutput && context.Definitions.TryGetTransformFeedbackOutput("#;

fn lower(source: &str) -> Result<String> {
    let (imports, body) = source
        .split_once("using static Spv.Specification;")
        .context("Missing SPIR-V imports")?;
    let (class, rest) = body
        .split_once("        // nxnative: where LDTRAM")
        .context("Missing SPIR-V per-vertex base")?;
    let (_, rest) = rest
        .split_once("        public static void DeclareParameters")
        .context("Missing SPIR-V parameters")?;
    let (head, rest) = rest
        .split_once("        private static void DeclareBuffers(")
        .context("Missing SPIR-V buffers")?;
    let (_, rest) = rest
        .split_once("                SpvInstruction structType = ")
        .context("Missing SPIR-V structure")?;
    let (buffers, rest) = rest
        .split_once("        private static void DeclareInputsAndOutputs(")
        .context("Missing SPIR-V interface")?;
    let (_, rest) = rest
        .split_once("        private static void DeclarePerVertexBlock(")
        .context("Missing SPIR-V per-vertex block")?;
    let (vertex, rest) = rest
        .split_once("        private static void DeclareInputOrOutput(")
        .context("Missing SPIR-V variable")?;
    let (_, tail) = rest
        .split_once("            else if (context.Definitions.TryGetTransformFeedbackOutput(")
        .context("Missing SPIR-V feedback")?;
    let buffers = buffers
        .replace("structFieldOffsets.Length", "fields.Length")
        .replace(
            "structFieldOffsets[fieldIndex]",
            "fields[fieldIndex].Offset",
        );
    ensure!(
        buffers.contains("fields[fieldIndex].Offset") && !buffers.contains("structFieldOffsets"),
        "Unexpected SPIR-V member offsets"
    );
    Ok(format!(
        "{imports}using System.Runtime.CompilerServices;\nusing System.Runtime.InteropServices;\nusing static Spv.Specification;{class}        public static void DeclareParameters{head}{FIELDS}                SpvInstruction structType = {buffers}        private static void DeclarePerVertexBlock({vertex}{INTERFACE}{tail}"
    ))
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join(SHADER);
    for (name, digest) in [
        (
            "CodeGen/Spirv/EnumConversion.cs",
            "aa25a1d9462625ac3d51a3a9b8a625ff0313546e1a9218bfdd0598932d5b0535",
        ),
        (
            "StructuredIr/IoDefinition.cs",
            "f1577af6848212cf4e5497206dba1c0ca4b81f833c0174b2346e21a23a1035fd",
        ),
        (
            "StructuredIr/StructureType.cs",
            "f2951740ba3090ea47a68041daf7125fd235ec4347ff0e1f11d1aae7e998252f",
        ),
        (
            "StructuredIr/BufferLayout.cs",
            "9f8433c00b4fedf77074e04839a0c4bc81c134483ef7ff169d40c89137aa2181",
        ),
        (
            "IntermediateRepresentation/StorageKind.cs",
            "a64a5d7df5e72a0a52fca0c711a9cf50d155fae0a17a7ba15593b8eac95036e4",
        ),
    ] {
        pinned(&shader.join(name), digest)?;
    }
    let path = shader.join("CodeGen/Spirv/Declarations.cs");
    fs::write(&path, lower(&pinned(&path, DECLARATIONS)?)?)?;
    Ok(())
}
