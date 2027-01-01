// SPDX-License-Identifier: MIT
//! Bridge the translator's managed GPU accessor and property objects to
//! Rust-owned resource decisions. Runs after the initial layout adapters.

use anyhow::{Context, Result};
use std::{fs, path::Path};

const TABLES: &str = r#"        [StructLayout(LayoutKind.Sequential)]
        private record struct StorageState(int Count, uint Written, uint Bounded);
        private StorageState _storage;
        private readonly ResourceRow[] _storageRows = new ResourceRow[32];

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_storage_slot"), SuppressGCTransition]
        private static extern int StorageSlot(ref StorageState state, ref ResourceRow rows, int capacity,
            int bank, int word, int write, int bounds, out int action);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_storage_info"), SuppressGCTransition]
        private static extern int StorageInfo(ref ResourceRow rows, int count, int binding, out int bank, out int word);

"#;

const TEXTURES: &str = r#"        [StructLayout(LayoutKind.Sequential)]
        private record struct TextureRow(int Slot, int Handle, int Length, int Separate, SamplerType KeyType,
            TextureFormat Format, int Set, int Binding, SamplerType Type, TextureUsageFlags Flags, int Accurate, int Bias);
        private readonly List<TextureRow> _usedTextures;
        private readonly List<TextureRow> _usedImages;
        private enum Query { First, Descriptor, Array, Promote }

        private static ref TextureRow First(List<TextureRow> rows) =>
            ref MemoryMarshal.GetReference(CollectionsMarshal.AsSpan(rows));

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_texture_merge")]
        private static extern int Merge(ref TextureRow rows, int count, ref TextureRow candidate, int rule);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_texture_lookup")]
        private static extern int Lookup(ref TextureRow rows, int count, Query query, int binding, int set = 0);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_texture_order")]
        private static extern int Order(ref TextureRow rows, int count, int arrays, ref int positions);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_texture_types")]
        private static extern int Types(ref TextureRow rows, int count, int slot, int offset, ref SamplerType types);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_texture_bias")]
        private static extern int Bias(ref TextureRow rows, int count, int set, int binding,
            int length, int image, int wrap, ref int entries);

"#;

const BIAS: &str = r#"        private int _bufferBiasEntries;

        public void NoteBufferResource(bool isImage, int setIndex, int binding, bool rowWrap = false)
        {
            SetBindingPair pair = new(setIndex, binding);
            var noted = isImage ? Properties.BufferImageBiases : Properties.BufferTextureBiases;
            if (!BufferImageBias || noted.ContainsKey(pair) ||
                !(isImage ? Properties.Images : Properties.Textures).TryGetValue(pair, out var definition)) return;
            var rows = isImage ? _usedImages : _usedTextures;
            int index = Bias(ref First(rows), rows.Count, setIndex, binding, definition.ArrayLength,
                isImage ? 1 : 0, rowWrap ? 1 : 0, ref _bufferBiasEntries);
            if (index < 0) return;
            if (isImage) Properties.AddBufferImageBias(pair, index);
            else
            {
                Properties.AddBufferTextureBias(pair, index);
                if (rowWrap) Properties.BufferRowWidths[pair] = index + definition.ArrayLength;
            }
            Properties.BufferImageBiasBinding = BindConstant(Constants.NxBufferImageBiasBank, true);
        }

"#;

const STORAGE: &str = r#"        public bool TryGetStorageBufferBinding(int sbCbSlot, int sbCbOffset, bool write, out int binding)
        {
            int slot = StorageSlot(ref _storage, ref _storageRows[0], _storageRows.Length,
                sbCbSlot, sbCbOffset, write ? 1 : 0, StorageBounds ? 1 : 0, out int action);
            binding = 0;
            if (slot < 0) return false;
            ref var row = ref _storageRows[slot];
            if (row.Binding < 0)
            {
                var pair = _gpuAccessor.CreateStorageBufferBinding(slot);
                row = row with { Set = pair.SetIndex, Binding = pair.Binding };
                string number = slot.ToString(CultureInfo.InvariantCulture);
                AddNewStorageBuffer(pair.SetIndex, pair.Binding, $"{_stagePrefix}_s{number}");
            }
            binding = row.Binding;
            if (action != 0)
            {
                Properties.AddBoundedStorageBuffer(binding, slot);
                if (action == 2) Properties.SparseStorageBuffers.Add(binding);
                Properties.StorageLengthsBinding = BindConstant(Constants.NxStorageLengthsBank, true);
            }
            return true;
        }

"#;

const MERGE: &str = r#"            TextureRow row = new(cbufSlot, handle, arrayLength, separate ? 1 : 0,
                default, format, 0, 0, type, default, 0, -1);
            int index = Merge(ref First(resources), resources.Count, ref row, rule);
            if (index == -1)
            {
                int extra = arrayLength > 1 ? _gpuAccessor.CreateExtraSet() : -1;
                bool buffer = (type & SamplerType.Mask) == SamplerType.TextureBuffer;
                SetBindingPair pair = extra >= 0 ? new(extra, 0)
                    : image ? _gpuAccessor.CreateImageBinding(arrayLength, buffer)
                    : _gpuAccessor.CreateTextureBinding(arrayLength, buffer);
                row.Set = pair.SetIndex;
                row.Binding = pair.Binding;
                resources.Add(row);
            }
            else resources[index] = row;

"#;

const TYPES: &str = r#"        public List<SamplerType> GetTextureTypes(int cbufSlot, int textureOffset, bool isImage)
        {
            var rows = isImage ? _usedImages : _usedTextures;
            if (rows.Count == 0) return [];
            Span<SamplerType> types = rows.Count <= 128 ? stackalloc SamplerType[rows.Count] : new SamplerType[rows.Count];
            int n = Types(ref First(rows), rows.Count, cbufSlot, textureOffset, ref types[0]);
            return [.. types[..n]];
        }

"#;

const PROMOTE: &str = r#"                Lookup(ref First(_usedTextures), _usedTextures.Count, Query.Promote, pair.Binding, pair.SetIndex);
            }
        }

        public void SetUsageFlagsForTextureQuery(int binding, SamplerType type)
        {
            int index = Lookup(ref First(_usedTextures), _usedTextures.Count, Query.First, binding);
            if (index < 0) return;
            ref var row = ref CollectionsMarshal.AsSpan(_usedTextures)[index];
            byte rule = BindingRules.Usage(Instruction.TextureQuerySize, TextureFlags.None,
                _stage.SupportsRenderScale, row.Length, type.Dimensions);
            row.Flags |= (TextureUsageFlags)(rule & 15);
        }

"#;

const DESCRIPTORS: &str = r#"        public TextureDescriptor[] GetTextureDescriptors(bool includeArrays = true) => Descriptors(false, includeArrays);
        public TextureDescriptor[] GetImageDescriptors(bool includeArrays = true) => Descriptors(true, includeArrays);

        private TextureDescriptor[] Descriptors(bool image, bool includeArrays)
        {
            var rows = image ? _usedImages : _usedTextures;
            var biases = image ? Properties.BufferImageBiases : Properties.BufferTextureBiases;
            if (rows.Count == 0) return [];
            Span<int> positions = rows.Count <= 128 ? stackalloc int[rows.Count] : new int[rows.Count];
            int count = Order(ref First(rows), rows.Count, includeArrays ? 1 : 0, ref positions[0]);
            var result = new TextureDescriptor[count];
            for (int i = 0; i < rows.Count; i++)
            {
                int pos = positions[i];
                if (pos == int.MinValue) continue;
                var row = rows[i];
                SetBindingPair pair = new(row.Set, row.Binding);
                bool c2 = pos < 0 && !image && _c2SlotArrays.TryGetValue(pair, out bool proven) && proven;
                int bias = biases.TryGetValue(pair, out int entry) ? entry : -1;
                result[pos < 0 ? ~pos : pos] = new(row.Set, row.Binding, row.Type, row.Format, row.Slot,
                    row.Handle, row.Length, row.Separate != 0, row.Flags, bias, c2, row.Accurate != 0);
            }
            return result;
        }

        public bool TryGetCbufSlotAndHandleForTexture(int binding, out int cbufSlot, out int handle)
        {
            int index = Lookup(ref First(_usedTextures), _usedTextures.Count, Query.First, binding);
            var row = index < 0 ? default : _usedTextures[index];
            cbufSlot = row.Slot;
            handle = row.Handle;
            return index >= 0;
        }

        public int FindTextureDescriptorIndex(int binding) =>
            Lookup(ref First(_usedTextures), _usedTextures.Count, Query.Descriptor, binding);

        public int FindImageDescriptorIndex(int binding) =>
            Lookup(ref First(_usedImages), _usedImages.Count, Query.Descriptor, binding);

        public bool IsArrayOfTexturesOrImages(int binding, bool isImage)
        {
            var rows = isImage ? _usedImages : _usedTextures;
            return Lookup(ref First(rows), rows.Count, Query.Array, binding) != 0;
        }

"#;

const OFFSETS: &str = r#"        [StructLayout(LayoutKind.Sequential)]
        internal readonly record struct OffsetEntry(IoDefinition Key, int Value);
        private readonly OffsetEntry[] _offsets;
        private readonly int _count;
        private readonly byte[] _reverse;
        internal ReadOnlySpan<OffsetEntry> Offsets => _offsets.AsSpan(0, _count);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_io_entries")]
        private static extern int Entries(ref int maps, int words, int input, int output,
            ref OffsetEntry rows, ref byte reverse);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_io_offset"), SuppressGCTransition]
        private static extern int Offset(ref byte reverse, StorageKind storage, IoVariable variable, int location, int component);

"#;

const LOOKUP: &str = r#"        internal static bool IsVectorOrArrayVariable(IoVariable variable) =>
            variable is IoVariable.ClipDistance or IoVariable.Position;

        public int GetTfeBufferStorageBufferBinding(int bufferIndex) => _tfeBufferSbBaseBinding + bufferIndex;
        public int GetVertexBufferTextureBinding(int vaLocation) => _vertexBufferTextureBaseBinding + vaLocation;
        public SetBindingPair GetVertexBufferTextureSetAndBinding(int vaLocation) =>
            new(TextureSetIndex, GetVertexBufferTextureBinding(vaLocation));
        public SetBindingPair GetIndexBufferTextureSetAndBinding() => new(TextureSetIndex, IndexBufferTextureBinding);
        public SetBindingPair GetTopologyRemapBufferTextureSetAndBinding() => new(TextureSetIndex, TopologyRemapBufferTextureBinding);

        internal bool TryGetOffset(StorageKind storageKind, int location, int component, out int offset) =>
            TryGetOffset(storageKind, IoVariable.UserDefined, location, component, out offset);

        internal bool TryGetOffset(StorageKind storageKind, IoVariable ioVariable, int component, out int offset) =>
            TryGetOffset(storageKind, ioVariable, 0, component, out offset);

        internal bool TryGetOffset(StorageKind storageKind, IoVariable ioVariable, out int offset) =>
            TryGetOffset(storageKind, ioVariable, 0, 0, out offset);

        internal bool TryGetOffset(StorageKind storageKind, IoVariable ioVariable, int location, int component, out int offset)
        {
            int index = Offset(ref _reverse[0], storageKind, ioVariable, location, component);
            offset = Math.Max(index, 0);
            return index >= 0;
        }
"#;

fn replace(s: &mut String, first: &str, next: &str, new: &str) -> Result<()> {
    let at = s
        .find(first)
        .with_context(|| format!("Missing resource field {first}"))?;
    let len = s[at..]
        .find(next)
        .with_context(|| format!("Missing resource boundary {next}"))?;
    s.replace_range(at..at + len, new);
    Ok(())
}

pub fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (path, digest) in [
        (
            "Constants.cs",
            "935cb3ad5c0023e3441c9d0845090ed4be7bfff8fbdba58287929cc3c61a0c5e",
        ),
        (
            "TextureHandle.cs",
            "e5fc51f970730e249fa9e5de4329e06a301fa8852639365106af3194c363dcfb",
        ),
        (
            "IntermediateRepresentation/StorageKind.cs",
            "a64a5d7df5e72a0a52fca0c711a9cf50d155fae0a17a7ba15593b8eac95036e4",
        ),
        (
            "IntermediateRepresentation/IoVariable.cs",
            "1140a39f1aed25d2944196d3967418484cb89802d1928d4aeb134dba8d472bc2",
        ),
        (
            "StructuredIr/IoDefinition.cs",
            "f1577af6848212cf4e5497206dba1c0ca4b81f833c0174b2346e21a23a1035fd",
        ),
        (
            "SamplerType.cs",
            "7f286efc940956892c0ab13d291b7b1d799740bf58f8ce375353427f82fd3ddf",
        ),
    ] {
        crate::pinned(&shader.join(path), digest)?;
    }
    let manager = shader.join("Translation/ResourceManager.cs");
    let reservations = shader.join("Translation/ResourceReservations.cs");
    let mut m = crate::pinned(
        &manager,
        "8af2117b44b57284e4ea2fcd3bc039eb279b688e945d481c417bbebff38f7724",
    )?;
    let mut r = crate::pinned(
        &reservations,
        "2c68d3656fd2862444283de87db5fd1cb7210f9420fd9af574fd558111f447b5",
    )?;
    for (first, next, new) in [
        (
            "        private readonly SetBindingPair[] _sbSlot",
            "        private int _textureQueryBinding",
            TABLES,
        ),
        (
            "        private readonly Dictionary<int, int> _sbSlots;",
            "        private readonly HashSet<int>",
            "",
        ),
        (
            "        private readonly record struct TextureInfo",
            "        private readonly Dictionary<SetBindingPair, bool>",
            TEXTURES,
        ),
        (
            "            // Storage buffers the global-to-storage",
            "            _usedConstantBufferBindings = new();",
            "            _cbSlotToBindingMap.AsSpan().Fill(new(-1, -1));\n",
        ),
        (
            "        // nxnative: each operation on a buffer image",
            "        public bool TryGetComputeUniformSlot",
            BIAS,
        ),
        (
            "        public bool TryGetStorageBufferDescriptor",
            "        // nxnative: the shader's raw pointer sources",
            r#"        public bool TryGetStorageBufferDescriptor(int binding, out int sbCbSlot, out int sbCbOffset) =>
            StorageInfo(ref _storageRows[0], _storage.Count, binding, out sbCbSlot, out sbCbOffset) == 1;

"#,
        ),
        (
            "        public bool TryGetStorageBufferBinding",
            "        public bool TryGetConstantBufferSlot",
            STORAGE,
        ),
        (
            "            TextureInfo key = new",
            "            string prefix = image",
            MERGE,
        ),
        (
            "        public List<SamplerType> GetTextureTypes",
            "        // nxnative: one texture read",
            TYPES,
        ),
        (
            "            }\n            if (changed == null) return;",
            "        public void SetUsedConstantBufferBinding",
            PROMOTE,
        ),
        (
            "            if (storage)\n            {\n                int i = 0;",
            "            else\n            {\n                for (int slot",
            "            if (storage) _storageRows.AsSpan(0, count).CopyTo(rows);\n",
        ),
        (
            "        [DllImport(\"feo_ryu\", EntryPoint = \"feo_ryu_texture_positions\")]",
            "        private void AddNewStorageBuffer",
            DESCRIPTORS,
        ),
        (
            "\n        private static int PackSbCbInfo",
            "\n    }\n}",
            "",
        ),
    ] {
        replace(&mut m, first, next, new)?;
    }
    m = m
        .replace("meta.Set, meta.Binding", "row.Set, row.Binding")
        .replace("_sbSlots.Count", "_storage.Count")
        .replace(
            "_sbSlotWritten, _sbSlotBounded",
            "_storage.Written, _storage.Bounded",
        );
    replace(
        &mut r,
        "        private readonly Dictionary<IoDefinition",
        "        [DllImport",
        OFFSETS,
    )?;
    replace(
        &mut r,
        "            _offsets = new(",
        "        private static void Gather",
        r#"            _offsets = new OffsetEntry[InputSizePerInvocation + OutputSizePerInvocation];
            _reverse = new byte[2 * Map];
            _count = Entries(ref plan[Header], 2 * Map, InputSizePerInvocation, OutputSizePerInvocation,
                ref _offsets[0], ref _reverse[0]);
            if (_count < 0) throw new InvalidOperationException("Invalid resource map");
        }

"#,
    )?;
    replace(
        &mut r,
        "        private void AddOffsets",
        "    }\n}",
        LOOKUP,
    )?;
    r = r.replace("using System.Collections.Generic;\n", "");
    fs::write(manager, m)?;
    fs::write(reservations, r)?;
    Ok(())
}
