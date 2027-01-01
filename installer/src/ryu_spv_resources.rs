// SPDX-License-Identifier: MIT
//! Bind the disposable Ryujinx emitter to the bulk Rust resource planner.
//! Run after ryu_spv_declarations. Leave type interning, instruction IDs
//! and dictionary insertion in their original emission order.
use crate::pinned;
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const SHADER: &str = "dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader";
const DECLARATIONS: &str = "56d7e8d8290107d204de25d240b2c25a35e272f1fa4eb039ac8194fc54c0e299";

const RESOURCES: &str = r#"            DeclareResources(context);
            DeclareInputsAndOutputs(context, info);
        }

        private readonly record struct ResourcePlan(
            int Set, Decoration Block, int Coherent, int Selection, int ArrayKind, int ExtendedFormats,
            AggregateType Component, Dim Dimension, int Depth, int Arrayed, int Multisample, int Sampled, ImageFormat Format);

        private readonly record struct Descriptor(
            int Kind, int Set, int Flags, SamplerType Type = default, TextureFormat Format = default,
            int Length = 0, int Separate = 0, ResourcePlan Plan = default);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_spv_resources")]
        private static extern int PlanResources(ref Descriptor first, int count, int stride, TargetApi api, int metalAtomics);

        private static void DeclareResources(CodeGenContext context)
        {
            var p = context.Properties;
            int constants = p.ConstantBuffers.Count;
            int buffers = checked(constants + p.StorageBuffers.Count);
            int count = checked(buffers + p.Textures.Count + p.Images.Count);
            Span<Descriptor> rows = count <= 32 ? stackalloc Descriptor[count] : new Descriptor[count];

            int next = 0;
            foreach (var b in p.ConstantBuffers.Values)
                rows[next++] = new(0, b.Set, 0);
            foreach (var b in p.StorageBuffers.Values)
                rows[next++] = new(1, b.Set, p.CoherentStorageBuffers.Contains(b.Binding) ? 1 : 0);
            foreach (var t in p.Textures.Values)
                rows[next++] = new(2, t.Set, (int)t.Flags, t.Type, t.Format, t.ArrayLength, t.Separate ? 1 : 0);
            foreach (var t in p.Images.Values)
                rows[next++] = new(3, t.Set, (int)t.Flags, t.Type, t.Format, t.ArrayLength);

            if (count != 0 && PlanResources(ref rows[0], count, Unsafe.SizeOf<Descriptor>(), context.TargetApi,
                                            context.HostCapabilities.MetalImageAtomics ? 1 : 0) != 0)
                throw new InvalidOperationException("Invalid SPIR-V resource plan");

            if (constants != 0)
                DeclareBuffers(context, p.ConstantBuffers.Values, rows[..constants], context.ConstantBuffers);
            if (buffers != constants)
                DeclareBuffers(context, p.StorageBuffers.Values, rows[constants..buffers], context.StorageBuffers);
            DeclareMemories(context, p.LocalMemories, context.LocalMemories, StorageClass.Private);
            DeclareMemories(context, p.SharedMemories, context.SharedMemories, StorageClass.Workgroup);
            next = buffers;
            foreach (var t in p.Textures.Values) EmitTexture(context, t, rows[next++].Plan);
            foreach (var t in p.Images.Values) EmitTexture(context, t, rows[next++].Plan);
        }

        private static void BindResource(CodeGenContext context, SpvInstruction variable,
            string name, int binding, in ResourcePlan plan)
        {
            context.Name(variable, name);
            context.Decorate(variable, Decoration.DescriptorSet, (LiteralInteger)plan.Set);
            context.Decorate(variable, Decoration.Binding, (LiteralInteger)binding);
            if (plan.Coherent != 0) context.Decorate(variable, Decoration.Coherent);
            context.AddGlobalVariable(variable);
        }

"#;

const EMIT: &str = r#"                BindResource(context, variable, buffer.Name, buffer.Binding, plan);
                destination.Add(buffer.Binding, variable);
            }
        }

        private static void EmitTexture(CodeGenContext context, in TextureDefinition t, in ResourcePlan plan)
        {
            const int InvalidSampler = -1, InvalidImage = -2, InvalidFormat = -3;
            const int Sampler = 1, Combined = 2, StorageImage = 4;

            if (plan.Selection == InvalidSampler)
                throw new InvalidOperationException($"Invalid sampler type \"{t.Type & SamplerType.Mask}\".");
            if (plan.Selection == InvalidImage)
                throw new ArgumentException($"Invalid sampler type \"{t.Type & SamplerType.Mask}\".");
            if (plan.ExtendedFormats != 0)
                context.AddCapability(Capability.StorageImageExtendedFormats);

            SpvInstruction image, sampled;
            if (plan.Selection == Sampler)
                image = sampled = context.TypeSampler();
            else
            {
                var component = context.GetType(plan.Component);
                if (plan.Selection == InvalidFormat)
                    throw new ArgumentException($"Invalid texture format \"{t.Format}\".");
                image = context.TypeImage(component, plan.Dimension, plan.Depth, plan.Arrayed,
                    plan.Multisample, plan.Sampled, plan.Format);
                sampled = plan.Selection == StorageImage ? null : context.TypeSampledImage(image);
            }

            const StorageClass storage = StorageClass.UniformConstant;
            var element = plan.Selection == Combined ? sampled : image;
            var pointer = context.TypePointer(storage, element);
            var variableType = plan.ArrayKind switch
            {
                0 => pointer,
                1 => context.TypePointer(storage, context.TypeRuntimeArray(element)),
                _ => context.TypePointer(storage, context.TypeArray(element, context.Constant(context.TypeU32(), t.ArrayLength))),
            };
            var variable = context.Variable(variableType, storage);
            SetBindingPair key = new(t.Set, t.Binding);
            bool indexed = plan.ArrayKind != 0;
            if (plan.Selection == StorageImage)
                context.Images.Add(key, new ImageDeclaration(image, pointer, variable, indexed));
            else
            {
                context.Samplers.Add(key, new SamplerDeclaration(image, sampled, pointer, variable, indexed));
                context.SamplersTypes.Add(key, t.Type);
            }
            BindResource(context, variable, t.Name, t.Binding, plan);
        }

"#;

fn lower(source: &str) -> Result<String> {
    let (head, rest) = source
        .split_once("            DeclareConstantBuffers(context,")
        .context("Missing SPIR-V resource declarations")?;
    let (_, rest) = rest
        .split_once("        private static void DeclareMemories(")
        .context("Missing SPIR-V memories")?;
    let (memory, rest) = rest
        .split_once("        private static void DeclareConstantBuffers(")
        .context("Missing SPIR-V constant buffers")?;
    let (_, rest) = rest
        .split_once("        private readonly record struct FieldLayout(")
        .context("Missing SPIR-V field layout bridge")?;
    let (buffers, rest) = rest
        .split_once("                context.Name(variable, buffer.Name);")
        .context("Missing SPIR-V descriptor binding")?;
    let (_, tail) = rest
        .split_once("        private static void DeclarePerVertexBlock(")
        .context("Missing SPIR-V per-vertex block")?;
    // Retain the existing field-layout pass and type deduplication. Both
    // buffer dictionaries are enumerated in the order used to pack the rows.
    let mut buffers = buffers.to_owned();
    for (before, after) in [
        (
            "IEnumerable<BufferDefinition> buffers, bool isBuffer)",
            "IEnumerable<BufferDefinition> buffers,\n            ReadOnlySpan<Descriptor> rows, Dictionary<int, SpvInstruction> destination)",
        ),
        (
            "            HashSet<SpvInstruction> decoratedTypes",
            "            int descriptor = 0;\n            HashSet<SpvInstruction> decoratedTypes",
        ),
        (
            "int setIndex = context.TargetApi == TargetApi.Vulkan ? buffer.Set : 0;",
            "var plan = rows[descriptor++].Plan;",
        ),
        (
            "isBuffer ? Decoration.BufferBlock : Decoration.Block",
            "plan.Block",
        ),
    ] {
        ensure!(
            buffers.matches(before).count() == 1,
            "Unexpected SPIR-V buffer declaration at {before}"
        );
        buffers = buffers.replacen(before, after, 1);
    }
    Ok(format!(
        "{head}{RESOURCES}        private static void DeclareMemories({memory}        private readonly record struct FieldLayout({buffers}{EMIT}        private static void DeclarePerVertexBlock({tail}"
    ))
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join(SHADER);
    for (file, digest) in [
        (
            "StructuredIr/TextureDefinition.cs",
            "1ff93237e99ba7dbe282d1974858dadbc09dd211d9b3730a5d58ca444e82fa3b",
        ),
        (
            "StructuredIr/BufferDefinition.cs",
            "77daf4a3eb287167f49ec38320260049883d2b92fa5d36f6c95d3a403ce285dd",
        ),
        (
            "SamplerType.cs",
            "37ea0446fac9f1d8bc500f7e06e2b71bbd643969535330e0fb98104d179f962b",
        ),
        (
            "TextureFormat.cs",
            "e6d140246e688190c335f2c0603de4ff3f47f7c16a1fb510bdd036ac1641e155",
        ),
        (
            "TextureUsageFlags.cs",
            "4526e5f4fa048afdc1b7c3da31d4c4c89f32b52f75858a5676842774b1340c1d",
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
    let path = shader.join("CodeGen/Spirv/Declarations.cs");
    fs::write(&path, lower(&pinned(&path, DECLARATIONS)?)?)?;
    Ok(())
}
