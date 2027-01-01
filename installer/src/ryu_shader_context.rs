// SPDX-License-Identifier: MIT
//! Replace the pinned shader context planners. Object identity and resource
//! ownership remain managed. Each native call processes a complete table,
//! shader pair, passthrough function or ray-tracing library.
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const SHAPE: &str = r#"        private readonly int _indexStride, _extraVertices, _depthBase;
        private readonly short[] _feedback;

        internal int DepthRegister => _depthBase + 1;
        internal int VerticesPerPrimitive => _extraVertices + 1;

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_context_shape")]
        static extern void Shape(ref int data);

        private static (OutputTopology, int, int, int, int) Geometry(
            InputTopology input, bool passthrough, OutputTopology output, int vertices, int targets)
        {
            Span<int> data = stackalloc int[] { (int)input, passthrough ? 1 : 0, (int)output, vertices, targets };
            Shape(ref data[0]);
            return ((OutputTopology)data[0], data[1], data[2], data[3], data[4]);
        }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_context_feedback")]
        static extern int Feedback(ulong mask, int last, ref int words, int count, ref short lookup);

        private short[] BuildFeedback(ulong mask, TransformFeedbackOutput[] outputs)
        {
            if (outputs == null) return null;
            Span<int> words = stackalloc int[checked(outputs.Length * 2)];
            for (int i = 0; i < outputs.Length; i++)
            {
                int key = -1;
                if (outputs[i].Valid)
                {
                    var io = Instructions.AttributeMap.GetIoVariable(this, i * 4, out int location);
                    key = (int)io | (location << 8);
                }
                words[i * 2] = key;
                words[i * 2 + 1] = outputs[i].Offset;
            }
            short[] table = new short[256];
            if (Feedback(mask, LastInVertexPipeline ? 1 : 0, ref MemoryMarshal.GetReference(words),
                         outputs.Length, ref table[0]) != 0) throw new IndexOutOfRangeException();
            return table;
        }

"#;

const FEEDBACK_LOOKUP: &str = r#"        public bool TryGetTransformFeedbackOutput(IoVariable ioVariable, int location, int component,
                                                  out TransformFeedbackOutput transformFeedbackOutput)
        {
            transformFeedbackOutput = default;
            if (_feedback == null || !(LastInVertexPipeline || Stage == ShaderStage.Fragment)) return false;

            int slot;
            if (ioVariable == IoVariable.UserDefined && (uint)location < 32 && (uint)component < 4)
                slot = 128 + location * 4 + component;
            else if ((uint)ioVariable < 64 && location == 0 && component == 0)
                slot = 64 + (int)ioVariable;
            else return false;

            int word = _feedback[slot] - 1;
            if (word < 0) return false;
            transformFeedbackOutput = _transformFeedbackOutputs[word];
            return true;
        }

"#;

const WIDTH: &str = r#"        public int GetTransformFeedbackOutputComponents(int location, int component)
        {
            int vector = AttributeConsts.UserAttributeBase / 16 + location;
            if ((uint)vector >= _transformFeedbackOutputs.Length / 4) throw new IndexOutOfRangeException();
            int width = _feedback[vector];
            return component < width ? width : 1;
        }

"#;

const COMBINE: &str = r#"        [DllImport("feo_ryu", EntryPoint = "feo_ryu_context_link")]
        static extern int Link(ref int rows, int count, int split);

        private static FunctionCode[] Combine(FunctionCode[] a, FunctionCode[] b, int aStart)
        {
            int split = Math.Max(0, a[0].Code.Length - aStart);
            Operation[] ops = new Operation[checked(split + 1 + b[0].Code.Length)];
            if (split != 0) Array.Copy(a[0].Code, aStart, ops, 0, split);
            Operand label = Label();
            ops[split] = new Operation(Instruction.MarkLabel, label);
            b[0].Code.CopyTo(ops, split + 1);

            int[] rows = new int[checked(4 * ops.Length)];
            for (int i = 0; i < ops.Length; i++)
            {
                var op = ops[i];
                rows[4 * i] = (int)op.Inst;
                if (op.Inst != (i < split ? Instruction.Store : Instruction.Load)) continue;
                int io = op.GetSource(0).Value;
                rows[4 * i + 1] = io;
                if (io != (int)IoVariable.UserDefined) continue;
                rows[4 * i + 2] = op.GetSource(1).Value;
                rows[4 * i + 3] = op.GetSource(2).Value;
            }
            if (Link(ref rows[0], ops.Length, split) != 0) throw new IndexOutOfRangeException();

            Operand[] temps = new Operand[AttributeConsts.UserAttributesCount * 4];
            for (int i = 0; i < ops.Length; i++)
            {
                int slot = rows[4 * i];
                Operation op = ops[i];
                if (slot == -2) ops[i] = new Operation(Instruction.Branch, label);
                else if (slot >= 0 && i < split)
                {
                    op.Dest = temps[slot] ??= Local();
                    op.TurnIntoCopy(op.GetSource(op.SourcesCount - 1));
                }
                else if (slot >= 0) op.TurnIntoCopy(temps[slot]);
            }

            FunctionCode[] functions = new FunctionCode[a.Length + b.Length - 1];
            functions[0] = new FunctionCode(ops);
            Array.Copy(a, 1, functions, 1, a.Length - 1);
            Array.Copy(b, 1, functions, a.Length, b.Length - 1);
            return functions;
        }

        internal int GetDepthRegister() => Definitions.DepthRegister;

"#;

const SHARDS: &str = r#"            if (rayTracing && Options.TargetLanguage == TargetLanguage.Spirv)
                return GenerateRt(funcs, functions.Length - 1, resourceManager, usedFeatures, clipDistancesWritten, asCompute);

            return Generate(funcs, AttributeUsage, GetDefinitions(asCompute), Definitions,
                resourceManager, usedFeatures, clipDistancesWritten);
        }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_context_shards")]
        static extern int Partition(ref int counts, int count, int entries);

        private ShaderProgram GenerateRt(IReadOnlyList<Function> funcs, int entries, ResourceManager resources,
                                         FeatureFlags features, byte clips, bool asCompute)
        {
            int[] ends = new int[funcs.Count];
            for (int i = 0; i < funcs.Count; i++)
                foreach (var block in funcs[i].Blocks) ends[i] += block.Operations.Count;
            int batches = Partition(ref ends[0], ends.Length, entries);
            if (batches < 0) throw new InvalidOperationException("Invalid RT function table");

            var definitions = GetDefinitions(asCompute);
            ShaderProgram Emit(IReadOnlyList<Function> program) =>
                Generate(program, AttributeUsage, definitions, Definitions, resources, features, clips);

            if (ends[0] == 0)
            {
                var single = Emit(funcs);
                if (single.BinaryCode == null || single.BinaryCode.Length < 16 ||
                    BitConverter.ToUInt32(single.BinaryCode, 12) <= 0x3fffffu) return single;
                definitions = GetDefinitions(asCompute);
            }

            // Batch zero is the driver with only stubs. Subsequent batches
            // retain their original contiguous entry IDs and all helpers.
            List<ShaderShard> shards = new(batches + 1);
            ShaderProgram driver = null;
            int first = 1;
            for (int batch = 0; batch <= batches; batch++)
            {
                int end = batch == 0 ? first : ends[batch];
                string[] names = new string[end - first];
                Function[] group = new Function[funcs.Count];
                group[0] = funcs[0];
                BasicBlock main = batch == 0 ? null : new(0);
                for (int i = 1; i <= entries; i++)
                {
                    string name = $"dmsh_rt_entry_{i}";
                    if (i >= first && i < end)
                    {
                        names[i - first] = name;
                        main.Operations.AddLast(new Operation(Instruction.Call, null, Const(i)));
                        var f = funcs[i];
                        group[i] = new(f.Blocks, name, f.ReturnsValue, f.InArgumentsCount, f.OutArgumentsCount);
                    }
                    else
                    {
                        BasicBlock stub = new(0);
                        stub.Operations.AddLast(new Operation(Instruction.Return, (Operand)null));
                        group[i] = new([stub], name, false, 0, 0);
                    }
                }
                if (main != null)
                {
                    main.Operations.AddLast(new Operation(Instruction.Return, (Operand)null));
                    group[0] = new([main], "fun0", false, 0, 0);
                }
                for (int i = entries + 1; i < funcs.Count; i++) group[i] = funcs[i];
                ShaderProgram program = Emit(group);
                driver ??= program;
                shards.Add(new ShaderShard(batch == 0 ? "driver" : $"shard{batch - 1}", names, program.BinaryCode));
                first = end;
            }
            driver.Shards = shards;
            return driver;
        }

"#;

const RESOURCES: &str = r#"        enum Resource { Feedback, Info, Vertex, Index, Attribute, Remap, GeometryVertices, GeometryIndices }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_context_resources")]
        static extern int Resources(int stage, int feedback, int mask, ref int plan);

        static StructureType DataArray(AggregateType type) =>
            new([new StructureField(AggregateType.Array | type, "data", 0)]);

        private ResourceManager CreateResourceManager(bool vertexAsCompute)
        {
            ResourceManager manager = new(Stage, GpuAccessor, GetResourceReservations())
            {
                UniformBounds = Options.Flags.HasFlag(TranslationFlags.MetalUniformBounds),
                BufferImageBias = Options.Flags.HasFlag(TranslationFlags.MetalBufferImageBias),
                StorageBounds = Options.Flags.HasFlag(TranslationFlags.MetalStorageBounds)
            };
            bool feedback = IsTransformFeedbackEmulated;
            if (!feedback && !vertexAsCompute) return manager;

            var r = manager.Reservations;
            var properties = manager.Properties;
            void Storage(int binding, string name, StructureType type) =>
                properties.AddOrUpdateStorageBuffer(new(BufferLayout.Std430, 1, binding, name, type));
            void Texture(SetBindingPair slot, string name) =>
                properties.AddOrUpdateTexture(new(slot.SetIndex, slot.Binding, name, SamplerType.TextureBuffer));

            StructureType integers = feedback ? DataArray(AggregateType.U32) : null;
            StructureType floats = vertexAsCompute ? DataArray(AggregateType.FP32) : null;
            Span<int> plan = stackalloc int[39 * 2];
            int mask = vertexAsCompute && Stage == ShaderStage.Vertex ? AttributeUsage.UsedInputAttributes : 0;
            int count = Resources(vertexAsCompute ? (int)Stage : -1, feedback ? 1 : 0, mask, ref plan[0]);
            for (int i = 0; i < count; i++)
            {
                int slot = plan[2 * i + 1];
                switch ((Resource)plan[2 * i])
                {
                    case Resource.Feedback: Storage(r.GetTfeBufferStorageBufferBinding(slot), $"tfe_data{slot}", integers); break;
                    case Resource.Info:
                        properties.AddOrUpdateConstantBuffer(new(BufferLayout.Std140, 0, r.VertexInfoConstantBufferBinding,
                            "vb_info", VertexInfoBuffer.GetStructureType()));
                        break;
                    case Resource.Vertex: Storage(r.VertexOutputStorageBufferBinding, "vertex_output", floats); break;
                    case Resource.Index: Texture(r.GetIndexBufferTextureSetAndBinding(), "ib_data"); break;
                    case Resource.Attribute: Texture(r.GetVertexBufferTextureSetAndBinding(slot), $"vb_data{slot}"); break;
                    case Resource.Remap: Texture(r.GetTopologyRemapBufferTextureSetAndBinding(), "trb_data"); break;
                    case Resource.GeometryVertices: Storage(r.GeometryVertexOutputStorageBufferBinding, "geometry_vb_output", floats); break;
                    case Resource.GeometryIndices: Storage(r.GeometryIndexOutputStorageBufferBinding, "geometry_ib_output", DataArray(AggregateType.U32)); break;
                }
            }
            if (vertexAsCompute) manager.SetVertexAsComputeLocalMemories(Stage, Definitions.InputTopology);
            return manager;
        }

"#;

const PASSTHROUGH: &str = r#"        [DllImport("feo_ryu", EntryPoint = "feo_ryu_context_passthrough")]
        static extern int Passthrough(ref int data, int words, ref int rows, int capacity);

        public ShaderProgram GenerateVertexPassthroughForCompute() => GeneratePassthrough(false);
        public ShaderProgram GenerateGeometryPassthrough() => GeneratePassthrough(true);

        private ShaderProgram GeneratePassthrough(bool geometry)
        {
            AttributeUsage usage = new(GpuAccessor);
            ResourceManager manager = new(geometry ? ShaderStage.Geometry : ShaderStage.Vertex, GpuAccessor);
            Span<int> data = stackalloc int[5 + 4 * 144];
            int words = 5;
            int capacity;
            if (geometry)
            {
                data[0] = -1;
                data[1] = (int)Definitions.InputTopology;
                data[2] = AttributeUsage.UsedOutputAttributes;
                data[3] = LayerOutputWritten ? 1 : 0;
                data[4] = LayerOutputAttribute;
                // Three vertices, 32 attributes plus position, emit and end.
                capacity = 3 * (33 * 4 * 2 + 1) + 1;
            }
            else
            {
                var r = GetResourceReservations();
                data[0] = Stage == ShaderStage.Vertex ? 1 : 0;
                data[1] = Options.TargetApi == TargetApi.OpenGL ? 1 : 0;
                data[2] = r.VertexInfoConstantBufferBinding;
                data[3] = r.VertexOutputStorageBufferBinding;
                data[4] = r.OutputSizePerInvocation;
                if (Stage == ShaderStage.Vertex)
                    manager.Properties.AddOrUpdateConstantBuffer(new(BufferLayout.Std140, 0, data[2],
                        "vb_info", VertexInfoBuffer.GetStructureType()));
                manager.Properties.AddOrUpdateStorageBuffer(new(BufferLayout.Std430, 1, data[3],
                    "vb_input", DataArray(AggregateType.FP32)));
                foreach (var (io, offset) in r.Offsets)
                {
                    if (io.StorageKind != StorageKind.Output) continue;
                    data[words++] = (int)io.IoVariable;
                    data[words++] = io.Location;
                    data[words++] = io.Component;
                    data[words++] = offset;
                    if (io.IoVariable == IoVariable.UserDefined) usage.SetOutputUserAttribute(io.Location);
                }
                capacity = 6 + 3 * ((words - 5) / 4);
            }

            int[] rows = new int[capacity * 7];
            int count = Passthrough(ref data[0], words, ref rows[0], capacity);
            if ((uint)count > (uint)capacity) throw new InvalidOperationException("Invalid passthrough plan");
            Operation[] ops = new Operation[count];
            for (int i = 0; i < count; i++)
            {
                int p = 7 * i;
                int tags = rows[p + 2];
                Operand[] sources = new Operand[tags & 7];
                for (int j = 0; j < sources.Length; j++)
                {
                    int value = rows[p + 3 + j];
                    sources[j] = (tags & (16 << j)) == 0 ? Const(value) : ops[value].Dest;
                }
                ops[i] = new Operation((Instruction)rows[p], (StorageKind)rows[p + 1],
                    (tags & 8) == 0 ? null : Local(), sources);
            }

            Function function = new(ControlFlowGraph.Create(ops).Blocks, "main", false, 0, 0);
            ShaderDefinitions definitions;
            if (geometry)
            {
                definitions = new(ShaderStage.Geometry, GpuAccessor.QueryGraphicsState(), false, 1,
                                  (OutputTopology)data[0], data[1]);
            }
            else
            {
                var outputs = GetTransformFeedbackOutputs(GpuAccessor, out ulong mask);
                definitions = new(ShaderStage.Vertex, mask, outputs) { LastInVertexPipeline = true };
            }
            return Generate([function], usage, definitions, definitions, manager,
                            geometry ? FeatureFlags.RtLayer : FeatureFlags.None, 0);
        }
    }
}
"#;

fn section(source: &mut String, first: &str, next: &str, replacement: &str) -> Result<()> {
    let start = source
        .find(first)
        .with_context(|| format!("Missing shader context section {first}"))?;
    let len = source[start..]
        .find(next)
        .with_context(|| format!("Missing shader context boundary {next}"))?;
    source.replace_range(start..start + len, replacement);
    Ok(())
}

fn definitions(mut text: String) -> Result<String> {
    text = text.replace(
        "using System.Collections.Generic;\nusing System.Numerics;",
        "using System.Runtime.InteropServices;",
    );
    section(
        &mut text,
        "        readonly struct TransformFeedbackVariable",
        "        public ShaderDefinitions(ShaderStage stage, ulong",
        SHAPE,
    )?;
    let initialization = "            _transformFeedbackDefinitions = new();\n\n            PopulateTransformFeedbackDefinitions(transformFeedbackVecMap, transformFeedbackOutputs);";
    ensure!(
        text.matches(initialization).count() == 2,
        "Unexpected feedback constructors"
    );
    text = text.replace(
        initialization,
        "            _feedback = BuildFeedback(transformFeedbackVecMap, transformFeedbackOutputs);",
    );
    section(
        &mut text,
        "            OutputTopology = outputTopology;",
        "        }",
        r#"            (OutputTopology, MaxOutputVertices, _indexStride, _extraVertices, _depthBase) =
                Geometry(graphicsState.Topology, false, outputTopology, maxOutputVertices, 0);
"#,
    )?;
    section(
        &mut text,
        "            // Native geometry passthrough",
        "            ImapTypes = imapTypes;",
        r#"            (OutputTopology, MaxOutputVertices, _indexStride, _extraVertices, _depthBase) =
                Geometry(graphicsState.Topology, gpPassthrough, outputTopology, maxOutputVertices, omapTargets);
"#,
    )?;
    section(
        &mut text,
        "        private void PopulateTransformFeedbackDefinitions(",
        "        public void EnableInputIndexing()",
        "",
    )?;
    section(
        &mut text,
        "        public bool TryGetTransformFeedbackOutput(",
        "        public bool HasTransformFeedbackOutputs(bool",
        FEEDBACK_LOOKUP,
    )?;
    section(
        &mut text,
        "        public int GetTransformFeedbackOutputComponents(",
        "        public AggregateType GetFragmentOutputColorType(",
        WIDTH,
    )?;
    section(
        &mut text,
        "        public int GetGeometryOutputIndexBufferStridePerInstance(",
        "        public int GetGeometryOutputIndexBufferStride(",
        r#"        public int GetGeometryOutputIndexBufferStridePerInstance(bool fixedInput = false) =>
            fixedInput ? MaxOutputVertices * 2 : _indexStride;

"#,
    )?;
    Ok(text)
}

fn context(mut text: String) -> Result<String> {
    text = text.replace(
        "using System.Numerics;",
        "using System.Runtime.InteropServices;",
    );
    section(
        &mut text,
        "        private static bool IsLoadUserDefined(",
        "        public void SetLayerOutputAttribute(",
        COMBINE,
    )?;
    section(
        &mut text,
        "            // Large RT libraries",
        "        private ShaderProgram Generate(",
        SHARDS,
    )?;
    section(
        &mut text,
        "            int geometryVerticesPerPrimitive =",
        "            BufferDescriptor[] cBuffers =",
        "            int geometryVerticesPerPrimitive = Definitions.VerticesPerPrimitive;\n\n",
    )?;
    section(
        &mut text,
        "        private ResourceManager CreateResourceManager(",
        "        private ShaderDefinitions GetDefinitions(",
        RESOURCES,
    )?;
    let offset = text
        .find("        public ShaderProgram GenerateVertexPassthroughForCompute(")
        .context("Missing passthrough functions")?;
    text.truncate(offset);
    text.push_str(PASSTHROUGH);
    Ok(text)
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (file, digest) in [
        (
            "IntermediateRepresentation/Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "IntermediateRepresentation/IoVariable.cs",
            "1140a39f1aed25d2944196d3967418484cb89802d1928d4aeb134dba8d472bc2",
        ),
        (
            "IntermediateRepresentation/StorageKind.cs",
            "a64a5d7df5e72a0a52fca0c711a9cf50d155fae0a17a7ba15593b8eac95036e4",
        ),
        (
            "ShaderStage.cs",
            "638b5c4b3c28b3ac4268ac4f2fb067d82eef662866b81f56bd83d062363709ed",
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
            "VertexInfoBuffer.cs",
            "aae42b60a56790648bdf40298e50afa7bed40da05ce296fbf0748d8c4648bd28",
        ),
        (
            "Translation/AttributeConsts.cs",
            "b791b5a5145f2868b7207b458d8680981f1ee50cf6bbd024aaa4a3e60d65c3a9",
        ),
        (
            "Translation/ResourceReservations.cs",
            "2c68d3656fd2862444283de87db5fd1cb7210f9420fd9af574fd558111f447b5",
        ),
    ] {
        crate::pinned(&shader.join(file), digest)?;
    }
    let defs = shader.join("Translation/ShaderDefinitions.cs");
    let ctx = shader.join("Translation/TranslatorContext.cs");
    let new_defs = definitions(crate::pinned(
        &defs,
        "51f1211b671014454543e28b6076f038c82c95ae4a31941844f86ba68b9ee3a2",
    )?)?;
    let new_ctx = context(crate::pinned(
        &ctx,
        "e8c22b62cc198afe2ed075a4cf93e7154db1bbdc10e026093ce036c1b620f805",
    )?)?;
    fs::write(defs, new_defs)?;
    fs::write(ctx, new_ctx)?;
    Ok(())
}
