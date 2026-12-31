//! Bridge the pinned dmsh_xlate accessor to the native resource query pass.
//! Apply immediately after ryu_program on the disposable translator tree.
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const QUERIES: &str = r#"        // Blittable records shared with translator/src/job.rs. Rust returns
        // resolved slots in the same span after consuming the observations.
        const int Image = 0, Texture = 1, Metadata = 2, Guess = 3;

        [StructLayout(LayoutKind.Sequential)]
        struct Query
        {
            public int Kind, Value, Bank, Type, Length, Accurate;

            public Query(int kind, TextureDescriptor t)
            {
                Kind = kind;
                Value = t.HandleIndex;
                Bank = t.CbufSlot;
                Type = (int)t.Type;
                Length = t.ArrayLength;
                Accurate = t.AccurateType ? 1 : 0;
            }
        }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_resolve_queries")]
        static extern int ResolveNative(ref Query rows, int count, int rt, int offset, int guessedImage);

        public void ResolveQueries(ShaderProgram p, out Dictionary<int, SamplerType> imageTypes, out Dictionary<int, SamplerType> textureTypes, out HashSet<int> metaQuerySlots)
        {
            imageTypes = null;
            textureTypes = null;
            metaQuerySlots = null;
            var rt = _job["rt"];
            if (_queriedSlots.Count == 0 && _guessedHandles.Count == 0 && !(ImageQueryGuessed && rt != null)) return;
            int count = checked(p.Info.Images.Count + p.Info.Textures.Count + _queriedSlots.Count + _guessedHandles.Count);
            Span<Query> rows = count <= 64 ? stackalloc Query[count] : new Query[count];
            int n = 0;
            foreach (var im in p.Info.Images) rows[n++] = new Query(Image, im);
            foreach (var t in p.Info.Textures) rows[n++] = new Query(Texture, t);
            foreach (int s in _queriedSlots) rows[n++] = new Query { Kind = Metadata, Value = s };
            foreach (int h in _guessedHandles) rows[n++] = new Query { Kind = Guess, Value = h };

            int used = ResolveNative(ref MemoryMarshal.GetReference(rows), n, rt != null ? 1 : 0,
                                     rt != null ? (int)rt["descriptor_offset"] : 0, ImageQueryGuessed ? 1 : 0);
            if ((uint)used > (uint)n) throw new InvalidOperationException("Invalid resource query batch");
            foreach (var row in rows[..used])
            {
                switch (row.Kind)
                {
                    case Image: (imageTypes ??= new()).Add(row.Value, (SamplerType)row.Type); break;
                    case Texture: (textureTypes ??= new()).Add(row.Value, (SamplerType)row.Type); break;
                    case Metadata: (metaQuerySlots ??= new()).Add(row.Value); break;
                    default: throw new InvalidOperationException("Invalid resource query result");
                }
            }
        }
"#;

const SLOT: &str = r#"        [DllImport("feo_ryu", EntryPoint = "feo_ryu_slot")]
        [SuppressGCTransition]
        static extern int SlotNative(int handle, int bank, int image, int rt, int offset);

        int Slot(int handle, int cbufSlot, bool image)
        {
            var rt = _job["rt"];
            return SlotNative(handle, cbufSlot, image ? 1 : 0, rt != null ? 1 : 0,
                              rt != null ? (int)rt["descriptor_offset"] : 0);
        }
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let path = tree.join("dm/gfx/tools/dmsh_xlate/Program.cs");
    let mut source = crate::pinned(
        &path,
        "62dab93091bac252f71e6b5bce46d3c0ca1631f9d0644af17b4248c3a1946695",
    )?;
    for (start, end, replacement) in [
        (
            "        public void ResolveQueries(",
            "        // c1 constant segment",
            QUERIES,
        ),
        (
            "        int Slot(",
            "        public int QueryTextureMetadataSlot(",
            SLOT,
        ),
    ] {
        let from = source
            .find(start)
            .context("Missing resource query method")?;
        let to = source
            .find(end)
            .context("Missing resource query boundary")?;
        ensure!(from < to, "Unexpected resource query layout");
        source.replace_range(from..to, replacement);
    }
    fs::write(path, source)?;
    Ok(())
}
