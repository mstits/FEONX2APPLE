// SPDX-License-Identifier: MIT
//! Replace the requirement and entry mode switches in the verified disposable
//! Ryujinx generator. The native call runs once per module, before declarations.
use crate::pinned;
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const SHADER: &str = "dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader";
const GENERATOR: &str = "CodeGen/Spirv/SpirvGenerator.cs";
const SOURCE: &str = "de2bf78bff007649744330ffa55134583651fa137314c20f6a753167f0766a66";

const BRIDGE: &str = r#"        // All fields have 32-bit storage. See translator/src/spv_modes.rs.
        private readonly record struct Inputs(
            int Stage, int Api, int Helpers, int Patch, int Spacing, int InputTopology, int OutputTopology,
            int Threads, int MaxVertices, int LocalX, int LocalY, int LocalZ, int SparseBuffers,
            int PhysicalPointers, int Float64, int Feedback, int LastVertexStage, int Interlock,
            int Passthrough, int HostPassthrough, int Clockwise, int UpperLeft, int EarlyZ,
            int InputLayer, int PrimitiveId, int SampleId, int Barycentric, int BarycentricNoPersp,
            int OutputLayer, int ViewportIndex, int ViewportMask, int Depth);

        private readonly record struct Mode(int Code, int Count, int X, int Y, int Z);

        [System.Runtime.CompilerServices.InlineArray(17)]
        private struct Capabilities { private Capability _first; }
        [System.Runtime.CompilerServices.InlineArray(4)]
        private struct Extensions { private int _first; }
        [System.Runtime.CompilerServices.InlineArray(5)]
        private struct Modes { private Mode _first; }

        private struct Plan
        {
            public AddressingModel Addressing;
            public int SubgroupLane, CapabilityCount, ExtensionCount, ModeCount;
            public Capabilities Capabilities;
            public Extensions Extensions;
            public Modes Modes;
        }

        private static readonly string[] ExtensionNames = [
            "SPV_KHR_physical_storage_buffer", "SPV_KHR_fragment_shader_barycentric",
            "SPV_EXT_fragment_shader_interlock", "SPV_NV_geometry_shader_passthrough",
            "SPV_EXT_shader_viewport_index_layer", "SPV_NV_viewport_array2"
        ];

        [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_spv_modes")]
        private static extern int PlanModule(in Inputs inputs, int inputSize, out Plan plan, int planSize);

        private static void Configure(CodeGenContext context, out Plan plan)
        {
            var d = context.Definitions;
            var h = context.HostCapabilities;
            var io = context.Info.IoDefinitions;
            static int Flag(bool value) => value ? 1 : 0;
            int Input(IoVariable variable) => Flag(io.Contains(new IoDefinition(StorageKind.Input, variable)));
            int Output(IoVariable variable) => Flag(io.Contains(new IoDefinition(StorageKind.Output, variable)));

            Inputs inputs = new((int)d.Stage, (int)context.TargetApi, (int)context.Info.HelperFunctionsMask,
                (int)d.TessPatchType, (int)d.TessSpacing, (int)d.InputTopology, (int)d.OutputTopology,
                d.ThreadsPerInputPrimitive, d.MaxOutputVertices, d.ComputeLocalSizeX, d.ComputeLocalSizeY,
                d.ComputeLocalSizeZ, context.Properties.SparseStorageBuffers.Count,
                Flag(context.Properties.UsesPhysicalPointers), Flag(h.SupportsShaderFloat64),
                Flag(d.TransformFeedbackEnabled), Flag(d.LastInVertexPipeline),
                Flag(h.SupportsFragmentShaderInterlock), Flag(d.GpPassthrough),
                Flag(h.SupportsGeometryShaderPassthrough), Flag(d.TessCw), Flag(d.OriginUpperLeft), Flag(d.EarlyZForce),
                Input(IoVariable.Layer), Input(IoVariable.PrimitiveId), Input(IoVariable.SampleId),
                Input(IoVariable.BaryCoord), Input(IoVariable.BaryCoordNoPersp),
                Output(IoVariable.Layer), Output(IoVariable.ViewportIndex), Output(IoVariable.ViewportMask),
                Output(IoVariable.FragmentOutputDepth));
            if (PlanModule(in inputs, System.Runtime.CompilerServices.Unsafe.SizeOf<Inputs>(),
                           out plan, System.Runtime.CompilerServices.Unsafe.SizeOf<Plan>()) != 0)
                throw new InvalidOperationException("SPIR-V module plan ABI mismatch");

            for (int i = 0; i < plan.CapabilityCount; i++) context.AddCapability(plan.Capabilities[i]);
            for (int i = 0; i < plan.ExtensionCount; i++) context.AddExtension(ExtensionNames[plan.Extensions[i]]);
            context.SetMemoryModel(plan.Addressing, MemoryModel.GLSL450);
            if (plan.SubgroupLane != 0) io.Add(new IoDefinition(StorageKind.Input, IoVariable.SubgroupLaneId));
        }"#;

const MODES: &str = r#"                for (int i = 0; i < plan.ModeCount; i++)
                {
                    Mode mode = plan.Modes[i];
                    if (mode.Code == -1)
                        throw new InvalidOperationException($"Invalid input topology \"{context.Definitions.InputTopology}\".");
                    if (mode.Code == -2)
                        throw new InvalidOperationException($"Invalid output topology \"{context.Definitions.OutputTopology}\".");
                    ExecutionMode code = (ExecutionMode)mode.Code;
                    switch (mode.Count)
                    {
                        case 0: context.AddExecutionMode(spvFunc, code); break;
                        case 1: context.AddExecutionMode(spvFunc, code, (SpvLiteralInteger)mode.X); break;
                        case 3: context.AddExecutionMode(spvFunc, code,
                            (SpvLiteralInteger)mode.X, (SpvLiteralInteger)mode.Y, (SpvLiteralInteger)mode.Z); break;
                        default: throw new InvalidOperationException("Invalid SPIR-V mode arity");
                    }
                }
"#;

fn lower(source: &str) -> Result<String> {
    let (head, source) = source
        .split_once("        private const HelperFunctionsMask NeedsInvocationIdMask = HelperFunctionsMask.SwizzleAdd;")
        .context("Missing SPIR-V invocation helper")?;
    let (setup, source) = source
        .split_once("            context.AddCapability(Capability.Shader);")
        .context("Missing SPIR-V requirements")?;
    let (_, functions) = source
        .split_once("            Declarations.DeclareAll(context, info);")
        .context("Missing SPIR-V declarations")?;
    let (functions, source) = functions
        .split_once(
            "                if (context.Definitions.Stage == ShaderStage.TessellationControl)",
        )
        .context("Missing SPIR-V entry modes")?;
    let end = source
        .find("            }\n        }\n\n        private static void Generate(CodeGenContext context, AstBlock block)")
        .context("Missing SPIR-V block generator")?;
    let tail = &source[end..];
    let call = "Generate(context, info, funcIndex);";
    let signature = "Generate(CodeGenContext context, StructuredProgramInfo info, int funcIndex)";
    ensure!(
        functions.matches(call).count() == 1 && functions.matches(signature).count() == 1,
        "Unexpected SPIR-V generator structure"
    );
    let functions = functions
        .replace(call, "Generate(context, in plan, funcIndex);")
        .replace(
            signature,
            "Generate(CodeGenContext context, in Plan plan, int funcIndex)",
        );
    Ok(format!(
        "{head}{BRIDGE}{setup}            Configure(context, out Plan plan);\n            Declarations.DeclareAll(context, info);{functions}{MODES}{tail}"
    ))
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join(SHADER);
    for (file, digest) in [
        (
            "ShaderStage.cs",
            "638b5c4b3c28b3ac4268ac4f2fb067d82eef662866b81f56bd83d062363709ed",
        ),
        (
            "StructuredIr/HelperFunctionsMask.cs",
            "fc96b24ca138122f38e1cd6bedfaca8f2036833f7f51d55c48b858061d8d8eb6",
        ),
        (
            "TessPatchType.cs",
            "e9ad3b354df7a60f3c4e77d68e7651d4e86f1cc5c92c8bc5dbb67da6b2c29751",
        ),
        (
            "TessSpacing.cs",
            "e76d96ecf795a69dae3d4e802f74e0c74e2f94e09cbc16e5b96fe499b843f201",
        ),
        (
            "InputTopology.cs",
            "452ece086269573775a590793c066e0ac0992f4ab2195507344f4042aeb9e17b",
        ),
        (
            "OutputTopology.cs",
            "a288af1c23a7b9c52749778e27245b8fd2d10d34036c2008645289ab23aabe49",
        ),
        (
            "Translation/TargetApi.cs",
            "8ddb174b07322d80c411469b3930096f49f501c96ac9dce10f9fb96f6216665a",
        ),
        (
            "../Spv.Generator/spirv.cs",
            "ec579210692eca52a153e9510b715bdb46262baf607cba1dc90fe5168c96150a",
        ),
    ] {
        pinned(&shader.join(file), digest)?;
    }
    let path = shader.join(GENERATOR);
    let source = pinned(&path, SOURCE)?;
    fs::write(path, lower(&source)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires the pinned Ryujinx sources"]
    fn module_plan_precedes_declarations_and_modes_follow_entry() -> Result<()> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../engine")
            .join(SHADER)
            .join(GENERATOR);
        let source = pinned(&path, SOURCE)?;
        let generated = lower(&source)?;
        let mut rest = generated.as_str();
        for part in [
            "Configure(context, out Plan plan);",
            "Declarations.DeclareAll(context, info);",
            "Generate(context, in plan, funcIndex);",
            "if (funcIndex == 0)",
            "context.AddEntryPoint(",
            MODES,
        ] {
            assert_eq!(generated.matches(part).count(), 1);
            rest = rest.split_once(part).expect("SPIR-V emission order").1;
        }
        assert!(source.ends_with(rest));
        assert!(!generated.contains("ExecutionMode."));
        assert!(!generated.contains("Capability."));
        assert!(lower(&generated).is_err());
        Ok(())
    }
}
