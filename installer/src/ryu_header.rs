//! Adapt only the disposable Ryujinx source used for the native translator.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let path =
        tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader/Translation/ShaderHeader.cs");
    let mut source = pinned(
        &path,
        "0e9a03a4c768d22fd3bd18ca68177f5832ec3c7cf550e7603716597cbfbeb356",
    )?;
    let start = source
        .find("    readonly struct ImapPixelType")
        .context("Missing interpolation constructor")?;
    let end = source
        .find("    class ShaderHeader")
        .context("Missing graphics header")?;
    source.replace_range(
        start..end,
        r#"    [StructLayout(LayoutKind.Explicit, Size = 8)]
    readonly struct ImapPixelType
    {
        [FieldOffset(0)] readonly byte _x;
        [FieldOffset(1)] readonly byte _y;
        [FieldOffset(2)] readonly byte _z;
        [FieldOffset(3)] readonly byte _w;
        [FieldOffset(4)] readonly PixelImap _first;

        public PixelImap X => (PixelImap)_x;
        public PixelImap Y => (PixelImap)_y;
        public PixelImap Z => (PixelImap)_z;
        public PixelImap W => (PixelImap)_w;
        public PixelImap GetFirstUsedType() => _first;
    }

"#,
    );
    let start = source
        .find("        public ShaderHeader(IGpuAccessor")
        .context("Missing graphics header constructor")?;
    source.truncate(start);
    source.push_str(
        r#"        [DllImport("feo_ryu", EntryPoint = "feo_ryu_shader_header")]
        [SuppressGCTransition]
        static extern int Decode(ref byte src, int length, ref int output, int capacity);

        public ShaderHeader(IGpuAccessor gpuAccessor, ulong address)
        {
            const int Attributes = 23, Outputs = Attributes + 32 * 2;
            var bytes = MemoryMarshal.AsBytes(gpuAccessor.GetCode(address, 0x50));
            Span<int> fields = stackalloc int[Outputs + 240];
            int count = Decode(ref MemoryMarshal.GetReference(bytes), bytes.Length,
                               ref MemoryMarshal.GetReference(fields), fields.Length);
            if ((uint)count > 240) throw new IndexOutOfRangeException();

            SphType = fields[0];
            Version = fields[1];
            Stage = (ShaderStage)fields[2];
            MrtEnable = fields[3] != 0;
            KillsPixels = fields[4] != 0;
            DoesGlobalStore = fields[5] != 0;
            SassVersion = fields[6];
            GpPassthrough = fields[7] != 0;
            DoesLoadOrStore = fields[8] != 0;
            DoesFp64 = fields[9] != 0;
            StreamOutMask = fields[10];
            ShaderLocalMemoryLowSize = fields[11];
            PerPatchAttributeCount = fields[12];
            ShaderLocalMemoryHighSize = fields[13];
            ThreadsPerInputPrimitive = fields[14];
            ShaderLocalMemoryCrsSize = fields[15];
            OutputTopology = (OutputTopology)fields[16];
            MaxOutputVertexCount = fields[17];
            StoreReqStart = fields[18];
            StoreReqEnd = fields[19];
            OmapTargets = fields[20];
            OmapSampleMask = fields[21] != 0;
            OmapDepth = fields[22] != 0;
            ImapTypes = MemoryMarshal.Cast<int, ImapPixelType>(fields[Attributes..Outputs]).ToArray();
            if (Stage != ShaderStage.Fragment)
                OutputWords = fields.Slice(Outputs, count).ToArray();
        }
    }
}
"#,
    );
    fs::write(path, source)?;
    Ok(())
}
