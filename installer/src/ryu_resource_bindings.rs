// SPDX-License-Identifier: MIT
//! Apply Rust binding and allocation plans to Ryujinx's managed shader IR.
//! Adapted from Ryujinx Team and Contributors and nxnative contributors (MIT).
use anyhow::{Context, Result};
use std::{fs, path::Path};

const TYPES: &str = r#"    static class BindingRules
    {
        private const int Kinds = 6, Variants = 8, NamesPerType = 6;
        private const int Formats = Kinds * Variants * NamesPerType, Memories = Formats + 40;
        private const int Opcodes = (int)Instruction.TextureQuerySize + 1;
        private const int Banks = Kinds + 16 + Opcodes * Variants;
        private const int Vectors = Banks + 28, Compute = Vectors + 28;
        private static readonly byte[] Rules = new byte[Compute + 193];
        private static readonly string[] Names;

        [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_binding_rules")]
        private static extern int Init(ref byte rules, int size, ref byte names, int capacity);

        static BindingRules()
        {
            byte[] pool = new byte[8192];
            int used = Init(ref Rules[0], Rules.Length, ref pool[0], pool.Length);
            if (used <= 0 || used > pool.Length) throw new InvalidOperationException("Invalid binding rules");
            Names = System.Text.Encoding.ASCII.GetString(pool, 0, used).Split('\0');
            if (Names.Length != Memories + 31 + 1) throw new InvalidOperationException("Invalid resource names");
        }

        public static byte HandleMode(TextureHandleType type) => Rules[Kinds + (int)type];
        public static int Uniform(int slot) => Rules[Banks + slot] - 1;
        public static int TableVectors(int slot) => Rules[Vectors + slot];
        public static int ComputeUniform(int word) => (uint)word < 193 ? Rules[Compute + word] - 1 : -1;
        public static string Memory(int name) => Names[Memories + name];
        public static string Format(TextureFormat format) => (uint)format < 40 ? Names[Formats + (int)format] : string.Empty;

        public static int Dimensions(SamplerType type)
        {
            int kind = (int)(type & SamplerType.Mask);
            if (kind is < 1 or >= Kinds) throw new ArgumentException($"Invalid sampler type \"{type}\".");
            return Rules[kind];
        }

        public static string Name(SamplerType type, int column)
        {
            int kind = (int)(type & SamplerType.Mask);
            if (kind >= Kinds || (kind == 0 && column != 1))
                throw new ArgumentException($"Invalid {(column == 2 ? "texture" : "sampler")} type \"{type}\".");
            int index = (((int)type >> 8) & 7) * Kinds + kind;
            return Names[index * NamesPerType + column];
        }

        public static byte Usage(Instruction inst, TextureFlags flags, bool scale, int length, int dimensions)
        {
            int op = (int)(inst & Instruction.Mask);
            int variant = ((flags & TextureFlags.IntCoords) != 0 ? 1 : 0)
                | ((flags & TextureFlags.Coherent) != 0 ? 2 : 0)
                | (scale && length == 1 && dimensions == 2 ? 4 : 0);
            return Rules[Kinds + 16 + (op < Opcodes ? op : 0) * Variants + variant];
        }
    }

    static class SamplerTypeExtensions
    {
        extension(SamplerType type)
        {
            public int Dimensions => BindingRules.Dimensions(type);
            public string ShortTypeName => BindingRules.Name(type, 0);
            public string GlslSamplerTypeName => BindingRules.Name(type, 1);
            public string GlslTextureTypeName => BindingRules.Name(type, 2);
            public string GetGlslImageTypeName(AggregateType componentType) =>
                BindingRules.Name(type, componentType == AggregateType.S32 ? 4 : componentType == AggregateType.U32 ? 5 : 3);
        }
    }
}
"#;

const FORMAT: &str = r#"        public static string ToGlslFormat(this TextureFormat format) => BindingRules.Format(format);

"#;

const HANDLE: &str = r#"            (int texture, int sampler, TextureHandleType type) = UnpackOffsets(wordOffset);
            int handle = texture < cachedTextureBuffer.Length ? cachedTextureBuffer[texture] : 0;
            byte mode = BindingRules.HandleMode(type);
            if (mode == byte.MaxValue) return handle;
            int value = (mode & 32) != 0 ? sampler : sampler < cachedSamplerBuffer.Length ? cachedSamplerBuffer[sampler] : 0;
            return handle | (value << (mode & 31));
"#;

const VERTEX_IDS: &str = r#"        private int[] _vertexIds;
        public int LocalVertexDataMemoryId => _vertexIds?[0] ?? 0;
        public int LocalVertexIndexVertexRateMemoryId => _vertexIds?[1] ?? 0;
        public int LocalVertexIndexInstanceRateMemoryId => _vertexIds?[2] ?? 0;
        public int LocalTopologyRemapMemoryId => _vertexIds?[3] ?? 0;
        public int LocalGeometryOutputVertexCountMemoryId => _vertexIds?[4] ?? 0;
        public int LocalGeometryOutputIndexCountMemoryId => _vertexIds?[5] ?? 0;
        public int LocalGeometryPrimitiveOpenMemoryId => _vertexIds?[6] ?? 0;

"#;

const MEMORIES: &str = r#"        private enum Group { Local, Shared, Hmma, Stage, Vertex, Cache, Cache2, Base, Vector, Ttu }

        [StructLayout(LayoutKind.Sequential)]
        private readonly record struct Allocation(int Name, AggregateType Type, int Words, int Flags);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_memory_plan")]
        private static extern int Plan(ref Allocation rows, int capacity, Group group, int value, int vertices, int stage);

        private int Allocate(Group group, int value, Span<int> ids, int vertices = 0, int stage = 0)
        {
            Span<Allocation> rows = stackalloc Allocation[6];
            rows.Clear();
            int count = Plan(ref rows[0], rows.Length, group, value, vertices, stage);
            if (count <= 0 || count > rows.Length) throw new InvalidOperationException("Invalid memory layout");
            for (int i = 0; i < count; i++)
            {
                var row = rows[i];
                MemoryDefinition memory = new(BindingRules.Memory(row.Name), row.Type, row.Words, (row.Flags & 2) != 0);
                int id = (row.Flags & 1) != 0 ? Properties.AddSharedMemory(memory) : Properties.AddLocalMemory(memory);
                ids[group == Group.Vertex ? row.Name - 4 : i] = id;
            }
            return count;
        }

        private int Single(Group group, int value = 0)
        {
            Span<int> id = stackalloc int[1];
            Allocate(group, value, id);
            return id[0];
        }

        public void SetCurrentLocalMemory(int size, bool isUsed) =>
            LocalMemoryId = isUsed ? Single(Group.Local, size) : -1;

        public void SetCurrentSharedMemory(int size, bool isUsed) =>
            SharedMemoryId = isUsed ? Single(Group.Shared, size) : -1;

        public int HmmaScratchMemoryId { get; private set; } = -1;
        public int StageInputMemoryId { get; private set; } = -1;

        public int GetHmmaScratchMemoryId(int subgroups) =>
            HmmaScratchMemoryId < 0 ? HmmaScratchMemoryId = Single(Group.Hmma, subgroups) : HmmaScratchMemoryId;

        public int GetStageInputMemoryId(int words) =>
            StageInputMemoryId < 0 ? StageInputMemoryId = Single(Group.Stage, words) : StageInputMemoryId;

        public void SetVertexAsComputeLocalMemories(ShaderStage stage, InputTopology inputTopology)
        {
            Allocate(Group.Vertex, Reservations.OutputSizePerInvocation, _vertexIds ??= new int[7],
                inputTopology.InputVertexCount, (int)stage | (Reservations.GeometryInputFixed ? 256 : 0));
        }

        // A cache is allocated only at first use. All later operations reuse its IDs.
        private int[] _rawCacheMemoryIds, _rawCacheMemory2Ids, _rawBaseMemoryIds;
        private int _rawVectorMemoryId = -1;

        private int[] Cache(Group group, bool withIndex)
        {
            Span<int> ids = stackalloc int[6];
            int count = Allocate(group, withIndex ? 1 : 0, ids);
            return ids[..count].ToArray();
        }

        public int[] GetRawCacheMemory(bool withIndex) => _rawCacheMemoryIds ??= Cache(Group.Cache, withIndex);
        public int[] GetRawCacheMemory2(bool withIndex) => _rawCacheMemory2Ids ??= Cache(Group.Cache2, withIndex);
        public int[] GetRawBaseMemory() => _rawBaseMemoryIds ??= Cache(Group.Base, false);
        public int GetRawVectorMemory() => _rawVectorMemoryId < 0 ? _rawVectorMemoryId = Single(Group.Vector) : _rawVectorMemoryId;
        public int GetTtuStateMemoryId() => _ttuStateMemoryId < 0 ? _ttuStateMemoryId = Single(Group.Ttu) : _ttuStateMemoryId;

"#;

const CONSTANTS: &str = r#"        public int GetConstantBufferBinding(int slot) => BindConstant(slot, false);

        // Fixed metadata tables are declared once. The image bias table grows
        // with the shader's first use of each new buffer image or texture.
        private int BindConstant(int slot, bool table)
        {
            var pair = _cbSlotToBindingMap[slot];
            bool create = pair.Binding < 0;
            if (create)
            {
                pair = _gpuAccessor.CreateConstantBufferBinding(slot);
                _cbSlotToBindingMap[slot] = pair;
            }
            else if (!table || slot != Constants.NxBufferImageBiasBank) return pair.Binding;

            int vectors = table ? BindingRules.TableVectors(slot) : Constants.ConstantBufferSize / 16;
            if (table && vectors == 0) vectors = (_bufferBiasEntries + 3) / 4;
            var element = table ? AggregateType.U32 : AggregateType.FP32;
            StructureType type = new([new StructureField(AggregateType.Array | AggregateType.Vector4 | element, "data", vectors)]);
            string name = $"{_stagePrefix}_c{slot.ToString(CultureInfo.InvariantCulture)}";
            Properties.AddOrUpdateConstantBuffer(new(BufferLayout.Std140, pair.SetIndex, pair.Binding, name, type));
            if (table)
            {
                if (create) SetUsedConstantBufferBinding(pair.Binding);
            }
            else if (UniformBounds)
            {
                int index = BindingRules.Uniform(slot);
                if (index >= 0) Properties.AddBoundedConstantBuffer(pair.Binding, index);
            }
            return pair.Binding;
        }

        public void NoteUniformRead(int binding, bool fixedOffset, int word)
        {
            if (!Properties.BoundedConstantBuffers.TryGetValue(binding, out int index)) return;
            if (fixedOffset) Properties.FixedUniformWords[index] = Math.Max(Properties.FixedUniformWords[index], word + 1);
            else Properties.UniformSizesBinding = BindConstant(Constants.NxUniformSizesBank, true);
        }

"#;

const COMPUTE: &str = r#"        public bool TryGetComputeUniformSlot(int binding, out int uniformSlot)
        {
            uniformSlot = _stage == ShaderStage.Compute &&
                TryGetStorageBufferDescriptor(binding, out int bank, out int word) && bank == 0
                ? BindingRules.ComputeUniform(word) : -1;
            return uniformSlot >= 0;
        }

"#;

const BINDINGS: &str = r#"            int dimensions = type == SamplerType.None ? 0 : type.Dimensions;
            byte rule = BindingRules.Usage(inst, flags, _stage.SupportsRenderScale, arrayLength, dimensions);
            bool image = (rule & 16) != 0;
            var usage = (TextureUsageFlags)(rule & 15);
            if (!image) format = TextureFormat.Unknown;
            var resources = image ? _usedImages : _usedTextures;
            TextureInfo key = new(cbufSlot, handle, arrayLength, separate,
                arrayLength > 1 ? type : SamplerType.None, format);

            bool create = !resources.TryGetValue(key, out TextureMeta meta);
            if (create)
            {
                int extra = arrayLength > 1 ? _gpuAccessor.CreateExtraSet() : -1;
                bool buffer = (type & SamplerType.Mask) == SamplerType.TextureBuffer;
                SetBindingPair pair = extra >= 0 ? new(extra, 0)
                    : image ? _gpuAccessor.CreateImageBinding(arrayLength, buffer)
                    : _gpuAccessor.CreateTextureBinding(arrayLength, buffer);
                meta.Set = pair.SetIndex;
                meta.Binding = pair.Binding;
            }

            // The descriptor keeps the first accurate type and accumulated flags.
            // The declaration reflects the current operation, including its query type.
            if (!meta.AccurateType) meta.Type = type;
            meta.AccurateType |= (rule & 32) != 0;
            meta.UsageFlags |= usage;
            if (create) resources.Add(key, meta);
            else resources[key] = meta;

            string prefix = image ? "i" : type == SamplerType.None ? "s" : "t";
            if (arrayLength != 1 && type != SamplerType.None) prefix += type.ShortTypeName;
            string bank = cbufSlot < 0 ? "tcb" : $"cb{cbufSlot}";
            string name = $"{_stagePrefix}_{prefix}_{bank}_{handle:X}";
            if (image) name += "_" + format.ToGlslFormat();
            TextureDefinition definition = new(meta.Set, meta.Binding, arrayLength, separate, name, type, format, usage);
            if (image) Properties.AddOrUpdateImage(definition);
            else Properties.AddOrUpdateTexture(definition);
            _gpuAccessor.RegisterTexture(handle, cbufSlot);
            return new(meta.Set, meta.Binding);
        }

"#;

const QUERY: &str = r#"        public void SetUsageFlagsForTextureQuery(int binding, SamplerType type)
        {
            foreach (var (info, meta) in _usedTextures)
            {
                if (meta.Binding != binding) continue;
                var updated = meta;
                byte rule = BindingRules.Usage(Instruction.TextureQuerySize, TextureFlags.None,
                    _stage.SupportsRenderScale, info.ArrayLength, type.Dimensions);
                updated.UsageFlags |= (TextureUsageFlags)(rule & 15);
                _usedTextures[info] = updated;
                break;
            }
        }

"#;

const DESCRIPTORS: &str = r#"        [DllImport("feo_ryu", EntryPoint = "feo_ryu_texture_positions")]
        private static extern int Positions(ref int lengths, int count);

        public TextureDescriptor[] GetTextureDescriptors(bool includeArrays = true) => Descriptors(false, includeArrays);
        public TextureDescriptor[] GetImageDescriptors(bool includeArrays = true) => Descriptors(true, includeArrays);

        private TextureDescriptor[] Descriptors(bool image, bool includeArrays)
        {
            var resources = image ? _usedImages : _usedTextures;
            var biases = image ? Properties.BufferImageBiases : Properties.BufferTextureBiases;
            int total = resources.Count;
            if (total == 0) return [];
            int slots = includeArrays ? total : 0;
            Span<int> order = slots <= 128 ? stackalloc int[slots] : new int[slots];
            int count = 0;
            foreach (var info in resources.Keys)
            {
                if (includeArrays) order[count++] = info.ArrayLength;
                else if (info.ArrayLength <= 1) count++;
            }
            // TexturePass asks only for the scalar table. The final full table
            // is ordered in one native batch, with complemented array positions.
            if (includeArrays && Positions(ref order[0], total) != 0)
                throw new InvalidOperationException("Invalid texture descriptor table");
            var result = new TextureDescriptor[count];
            int i = 0;
            foreach (var (info, meta) in resources)
            {
                if (!includeArrays && info.ArrayLength > 1) continue;
                int position = includeArrays ? order[i] : i;
                i++;
                SetBindingPair pair = new(meta.Set, meta.Binding);
                bool c2 = position < 0 && !image && _c2SlotArrays.TryGetValue(pair, out bool proven) && proven;
                int bias = biases.TryGetValue(pair, out int entry) ? entry : -1;
                result[position < 0 ? ~position : position] = new(meta.Set, meta.Binding, meta.Type, info.Format,
                    info.CbufSlot, info.Handle, info.ArrayLength, info.Separate, meta.UsageFlags, bias, c2, meta.AccurateType);
            }
            return result;
        }

"#;

const INDEX: &str = r#"        // Scale helpers need an index during translation, before the final table exists.
        private static int FindDescriptorIndex(Dictionary<TextureInfo, TextureMeta> resources, int binding)
        {
            int singles = 0, arrays = 0, firstArray = -1;
            foreach (var (info, meta) in resources)
            {
                if (info.ArrayLength <= 1)
                {
                    if (meta.Binding == binding) return singles;
                    singles++;
                }
                else
                {
                    if (meta.Binding == binding && firstArray < 0) firstArray = arrays;
                    arrays++;
                }
            }
            return firstArray < 0 ? -1 : singles + firstArray;
        }

        public int FindTextureDescriptorIndex(int binding) => FindDescriptorIndex(_usedTextures, binding);
        public int FindImageDescriptorIndex(int binding) => FindDescriptorIndex(_usedImages, binding);

"#;

fn replace(source: &mut String, start: &str, end: &str, body: &str) -> Result<()> {
    let at = source
        .find(start)
        .with_context(|| format!("Missing binding section {start}"))?;
    let len = source[at..]
        .find(end)
        .with_context(|| format!("Missing binding boundary {end}"))?;
    source.replace_range(at..at + len, body);
    Ok(())
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (file, digest) in [
        (
            "Constants.cs",
            "935cb3ad5c0023e3441c9d0845090ed4be7bfff8fbdba58287929cc3c61a0c5e",
        ),
        (
            "IntermediateRepresentation/Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "IntermediateRepresentation/TextureFlags.cs",
            "aa22b565cb2057812569c102ece2fcf9658c8f936ae6beb4d46d0feb4f3a5427",
        ),
        (
            "Translation/AggregateType.cs",
            "0dc4a1eca954c38efdd8c43f2db606803aa283af043f852f4c6251e047406eb7",
        ),
        (
            "TextureUsageFlags.cs",
            "4526e5f4fa048afdc1b7c3da31d4c4c89f32b52f75858a5676842774b1340c1d",
        ),
        (
            "ShaderStage.cs",
            "638b5c4b3c28b3ac4268ac4f2fb067d82eef662866b81f56bd83d062363709ed",
        ),
    ] {
        crate::pinned(&shader.join(file), digest)?;
    }
    let types = shader.join("SamplerType.cs");
    let formats = shader.join("TextureFormat.cs");
    let handles = shader.join("TextureHandle.cs");
    let manager = shader.join("Translation/ResourceManager.cs");
    let mut sampler = crate::pinned(
        &types,
        "37ea0446fac9f1d8bc500f7e06e2b71bbd643969535330e0fb98104d179f962b",
    )?;
    let mut format = crate::pinned(
        &formats,
        "e6d140246e688190c335f2c0603de4ff3f47f7c16a1fb510bdd036ac1641e155",
    )?;
    let mut handle = crate::pinned(
        &handles,
        "e72ac096d6dddcb57db0831fbf2e6d1269708f6e08446cc5f0ac5b9815c931d3",
    )?;
    let mut resources = crate::pinned(
        &manager,
        "6be73fb1e13fd0d68b5c2650bc2cea681bc3f1ac501ac0fbb4e113e18ddbedbe",
    )?;
    let at = sampler
        .find("    static class SamplerTypeExtensions")
        .context("Missing sampler extensions")?;
    sampler.truncate(at);
    sampler.insert_str(
        0,
        "using Ryujinx.Graphics.Shader.IntermediateRepresentation;\n",
    );
    sampler.push_str(TYPES);
    replace(
        &mut format,
        "        public static string ToGlslFormat(",
        "        public static AggregateType GetComponentType(",
        FORMAT,
    )?;
    replace(
        &mut handle,
        "            (int textureWordOffset, int samplerWordOffset, TextureHandleType handleType)",
        "        }\n    }\n}",
        HANDLE,
    )?;
    resources = resources
        .replace("using Ryujinx.Common;\n", "")
        .replace(
            "GetBufferImageBiasBinding();",
            "BindConstant(Constants.NxBufferImageBiasBank, true);",
        )
        .replace(
            "GetStorageLengthsBinding();",
            "BindConstant(Constants.NxStorageLengthsBank, true);",
        );
    for (start, end, body) in [
        (
            "        public int GetConstantBufferBinding(",
            "        // nxnative: each operation on a buffer image",
            CONSTANTS,
        ),
        (
            "        // nxnative: the offset table, bank Constants.NxBufferImageBiasBank",
            "        // nxnative: the constant buffer word that holds",
            COMPUTE,
        ),
        (
            "        // nxnative: bank 27 holds",
            "        private bool TryGetSbSlot(",
            "",
        ),
        (
            "        private void AddNewConstantBuffer(",
            "        private void AddNewStorageBuffer(",
            "",
        ),
        (
            "        // Those values are used",
            "        private static readonly string[] _stagePrefixes",
            "",
        ),
        (
            "        public int LocalVertexDataMemoryId",
            "        public ShaderProperties Properties",
            VERTEX_IDS,
        ),
        (
            "        public void SetCurrentLocalMemory(",
            "        public int GetConstantBufferBinding(",
            MEMORIES,
        ),
        (
            "        // nxnative: private state array for Ampere TTU",
            "        // nxnative: register an NVN2 stage",
            "",
        ),
        (
            "            inst &= Instruction.Mask;",
            "        // nxnative: the types other instructions",
            BINDINGS,
        ),
        (
            "        private static TextureMeta MergeTextureMeta(",
            "        public void SetUsedConstantBufferBinding(",
            QUERY,
        ),
        (
            "        public TextureDescriptor[] GetTextureDescriptors(",
            "        public bool TryGetCbufSlotAndHandleForTexture(",
            DESCRIPTORS,
        ),
        (
            "        private static int FindDescriptorIndex(",
            "        public bool IsArrayOfTexturesOrImages(",
            INDEX,
        ),
    ] {
        replace(&mut resources, start, end, body)?;
    }
    fs::write(types, sampler)?;
    fs::write(formats, format)?;
    fs::write(handles, handle)?;
    fs::write(manager, resources)?;
    Ok(())
}
