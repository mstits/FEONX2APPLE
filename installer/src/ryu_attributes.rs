// SPDX-License-Identifier: MIT
//! Import the Rust attribute map at type initialization. Managed code
//! attaches Ryujinx operands and handles the accessor's checks and logs.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

const BRIDGE: &str = r#"        [StructLayout(LayoutKind.Sequential)]
        readonly struct Entry
        {
            public readonly byte Variable, Storage, HostCheck, Invocation, Location, Index;

            public bool Supported(IGpuAccessor gpu) => HostCheck switch
            {
                1 => gpu.QueryHostSupportsViewportIndexVertexTessellation(),
                2 => gpu.QueryHostSupportsViewportMask(),
                _ => true,
            };

            public Operand[] Sources(ShaderDefinitions definitions, bool output, Operand vertex, bool store, Operand value)
            {
                bool located = Location != byte.MaxValue;
                // Resolve vertex input formats even for a constant location, preserving
                // format validation. Indexed arrays put the vertex before the location.
                bool array = located && definitions.GetUserDefinedType(Location, output).HasFlag(AggregateType.Array);
                Operand[] args = new Operand[1 + (located ? 1 : 0) + (vertex != null ? 1 : 0)
                    + (Index != byte.MaxValue ? 1 : 0) + (store ? 1 : 0)];
                int n = 0;
                args[n++] = Const(Variable);
                if (located && !array) args[n++] = Const(Location);
                if (vertex != null) args[n++] = vertex;
                if (array) args[n++] = Const(Location);
                if (Index != byte.MaxValue) args[n++] = Const(Index);
                if (store) args[n] = value;
                return args;
            }
        }

        const int Words = (0x400 + 0x200) / 4;
        static readonly Entry[] Entries = new Entry[(int)ShaderStage.Count * 2 * Words];

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_attributes")]
        static extern int Init(ref byte table, int bytes);

        static AttributeMap()
        {
            Span<byte> table = MemoryMarshal.AsBytes(Entries.AsSpan());
            if (Init(ref MemoryMarshal.GetReference(table), table.Length) != 0)
                throw new InvalidOperationException("Invalid shader attribute table");
        }

        static Entry Lookup(ShaderStage stage, int offset, bool output, bool patch)
        {
            if ((offset & 3) != 0 || (uint)offset >= (patch ? 0x200u : 0x400u)) return default;
            // Invalid header stages have the same empty stage masks as Compute.
            int group = stage < ShaderStage.Count ? (int)stage * 2 + (output ? 1 : 0) : 0;
            return Entries[group * Words + (patch ? 0x100 : 0) + offset / 4];
        }

        static Operand Emit(EmitterContext context, int offset, bool output, bool patch,
                            Operand vertex, Instruction inst, Operand value)
        {
            var definitions = context.TranslatorContext.Definitions;
            var gpu = context.TranslatorContext.GpuAccessor;
            var stage = definitions.Stage;
            Entry entry = Lookup(stage, offset, output, patch);
            if (entry.Variable == 0)
                gpu.Log($"Attribute offset 0x{offset:X} is not valid.");
            else if (entry.Storage == 0)
                gpu.Log($"Attribute offset 0x{offset:X} ({(IoVariable)entry.Variable}) is not valid for stage {stage}.");
            else if (!entry.Supported(gpu))
                gpu.Log($"Attribute offset 0x{offset:X} ({(IoVariable)entry.Variable}) is not supported by the host for stage {stage}.");
            else
            {
                if (entry.Invocation != 0) vertex = context.Load(StorageKind.Input, IoVariable.InvocationId);
                var args = entry.Sources(definitions, output, vertex, inst == Instruction.Store, value);
                return context.Add(inst, (StorageKind)entry.Storage, inst == Instruction.Load ? Local() : null, args);
            }
            return inst == Instruction.Load ? Const(0) : null;
        }

        public static Operand GenerateAttributeLoad(EmitterContext context, Operand primVertex, int offset, bool isOutput, bool isPerPatch)
            => Emit(context, offset, isOutput, isPerPatch, primVertex, Instruction.Load, null);

        public static void GenerateAttributeStore(EmitterContext context, int offset, bool isPerPatch, Operand value)
            => Emit(context, offset, true, isPerPatch, null, Instruction.Store, value);

        public static Operation CreateOutputStore(ShaderDefinitions definitions, IGpuAccessor gpuAccessor, int offset, Operand invocationId, Operand value, out string reason)
        {
            Entry entry = Lookup(definitions.Stage, offset, true, false);
            if (entry.Variable == 0)
                reason = $"attribute offset 0x{offset:X} is not valid";
            else if (entry.Storage == 0 || !entry.Supported(gpuAccessor))
                reason = $"attribute offset 0x{offset:X} ({(IoVariable)entry.Variable}) is not an output of stage {definitions.Stage} here";
            else
            {
                reason = null;
                var args = entry.Sources(definitions, true, entry.Invocation != 0 ? invocationId : null, true, value);
                return new Operation(Instruction.Store, StorageKind.Output, null, args);
            }
            return null;
        }

        public static IoVariable GetIoVariable(ShaderDefinitions definitions, int offset, out int location)
        {
            Entry entry = Lookup(definitions.Stage, offset, true, false);
            location = entry.Storage != 0 && entry.Location != byte.MaxValue && !definitions.OaIndexing ? entry.Location : 0;
            return entry.Storage == 0 ? IoVariable.Invalid : (IoVariable)entry.Variable;
        }

"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (file, digest) in [
        (
            "ShaderStage.cs",
            "638b5c4b3c28b3ac4268ac4f2fb067d82eef662866b81f56bd83d062363709ed",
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
            "Translation/AttributeConsts.cs",
            "b791b5a5145f2868b7207b458d8680981f1ee50cf6bbd024aaa4a3e60d65c3a9",
        ),
        (
            "Translation/ShaderDefinitions.cs",
            "51f1211b671014454543e28b6076f038c82c95ae4a31941844f86ba68b9ee3a2",
        ),
    ] {
        pinned(&shader.join(file), digest)?;
    }
    let path = shader.join("Instructions/AttributeMap.cs");
    let src = pinned(
        &path,
        "6fd64f8f7282e27295e83fdf4ba938a511ae791ceaf2dcea3ce16c76515bfd23",
    )?;
    let at = |pattern| {
        src.find(pattern)
            .context("Unexpected Ryujinx attribute map")
    };
    let mut out = src[..at("        private enum StagesMask")?].replace(
        "using System.Collections.Generic;\nusing System.Collections.ObjectModel;",
        "using System;\nusing System.Runtime.InteropServices;",
    );
    out.push_str(BRIDGE);
    out.push_str(
        &src[at("        public static bool HasPrimitiveVertex")?
            ..at("        private static int GetElementCount")?],
    );
    out.push_str("    }\n}\n");
    fs::write(path, out)?;
    usage(&shader.join("Translation/AttributeUsage.cs"))?;
    Ok(())
}

const LINK: &str = r#"        [InlineArray(32)]
        struct Slots { private sbyte _slot; }
        [StructLayout(LayoutKind.Sequential)]
        struct Layout
        {
            public int Outputs, Passthrough;
            public Slots Inputs, Next, Patch;
        }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_attribute_layout")]
        static extern int Link(int outputs, int previousPassthrough, int explicitInputs, int nextInputs,
                              int passthrough, ref Layout layout, int bytes);

        private Layout _layout;
        private bool _ranked;

        private void Rank(bool passthrough)
        {
            if (Link(UsedOutputAttributes, PassthroughAttributes, _thisUsedInputAttributes,
                     _nextUsedInputAttributes, passthrough ? 1 : 0, ref _layout, Unsafe.SizeOf<Layout>()) != 0)
                throw new InvalidOperationException("Invalid shader attribute layout");
            _ranked = true;
        }

        public void MergeFromtNextStage(bool gpPassthrough, bool nextUsesFixedFunctionAttributes, AttributeUsage nextStage)
        {
            NextInputAttributesComponents = nextStage.ThisInputAttributesComponents;
            NextUsedInputAttributesPerPatch = nextStage.UsedInputAttributesPerPatch;
            NextUsesFixedFuncAttributes = nextUsesFixedFunctionAttributes;
            _nextUsedInputAttributes = nextStage.UsedInputAttributes;
            Rank(gpPassthrough);
            UsedOutputAttributes = _layout.Outputs;
            PassthroughAttributes = _layout.Passthrough;
            if (!gpPassthrough) UsedOutputAttributesPerPatch.UnionWith(NextUsedInputAttributesPerPatch);

            if (UsedOutputAttributesPerPatch.Count == 0) return;
            Dictionary<int, int> locations = new();
            foreach (int attr in UsedOutputAttributesPerPatch)
            {
                if (locations.Count >= 32 || _layout.Patch[locations.Count] < 0)
                {
                    _gpuAccessor.Log($"No enough free locations for patch input/output 0x{attr:X}.");
                    break;
                }
                locations.Add(attr, _layout.Patch[locations.Count]);
            }
            _perPatchAttributeLocations = nextStage._perPatchAttributeLocations = locations;
        }

"#;

fn usage(path: &Path) -> Result<()> {
    let src = pinned(
        path,
        "0d4b6f35b79524a9c7e3e775cdb74005655b59eb9b8f99dbf8b6e03dd8e75259",
    )?;
    let at = |pattern| {
        src.find(pattern)
            .context("Unexpected Ryujinx attribute usage")
    };
    let mut out = src[..at("        public void MergeFromtNextStage")?]
        .replace(
            "using System.Numerics;",
            "using System.Runtime.CompilerServices;\nusing System.Runtime.InteropServices;",
        )
        .replace(
            "            _thisUsedInputAttributes |= mask;",
            "            _thisUsedInputAttributes |= mask;\n            _ranked = false;",
        );
    out.push_str(LINK);
    out.push_str(
        &src[at("        public int GetPerPatchAttributeLocation")?
            ..at("        public int GetFreeUserAttribute")?],
    );
    out.push_str(
        r#"        public int GetFreeUserAttribute(bool isOutput, int index)
        {
            // An unlinked stage can also read fixed-function inputs.
            if (!_ranked) Rank(false);
            index = Math.Clamp(index, 0, 31);
            return isOutput ? _layout.Next[index] : _layout.Inputs[index];
        }

"#,
    );
    out.push_str(&src[at("        public void SetAllInputUserAttributes")?..]);
    fs::write(path, out)?;
    Ok(())
}
