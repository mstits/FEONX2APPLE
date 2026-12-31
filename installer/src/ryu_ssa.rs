//! Batch SSA phi placement on the frontiers computed by the Rust CFG pass.
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const BRIDGE: &str = r#"        [DllImport("feo_ryu", EntryPoint = "feo_ryu_place_phis")]
        static extern int PlaceNative(ref int graph, int graphLength, ref long masks, int maskLength, int blocks);

        static void PlacePhis(BasicBlock[] blocks, long[] masks)
        {
            int count = checked(blocks.Length + 1);
            foreach (var block in blocks)
                count = checked(count + block.DominanceFrontiers.Count);

            if (count == blocks.Length + 1)
            {
                Array.Clear(masks);
                return;
            }

            Span<int> graph = count <= 256 ? stackalloc int[count] : new int[count];
            int next = blocks.Length + 1;
            for (int i = 0; i < blocks.Length; i++)
            {
                graph[i] = next;
                foreach (var join in blocks[i].DominanceFrontiers)
                    graph[next++] = join.Index;
            }
            graph[blocks.Length] = next;

            if (PlaceNative(ref MemoryMarshal.GetReference(graph), graph.Length,
                            ref MemoryMarshal.GetArrayDataReference(masks), masks.Length, blocks.Length) != 0)
                throw new InvalidOperationException("Invalid shader dominance frontiers");
        }

"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let path = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader/Translation/Ssa.cs");
    let mut source = crate::pinned(
        &path,
        "6f872f0a9281616caa6577adaa159f67938308c4cff8e8964406f27c80dd3a61",
    )?;
    source.insert_str(0, "using System;\nusing System.Runtime.InteropServices;\n");
    for (start, end, replacement) in [
        (
            "            private readonly long[] _phiMasks;",
            "            public bool TryAddOperand(",
            r#"            private readonly ReadOnlyMemory<long> _phiMasks;

            public DefMap(ReadOnlyMemory<long> masks)
            {
                _map = new Dictionary<Register, Operand>();
                _phiMasks = masks;
            }

"#,
        ),
        (
            "            public bool AddPhi(",
            "        private class LocalDefMap",
            r#"            public bool HasPhi(Register reg)
            {
                int key = GetKeyFromRegister(reg);
                return (_phiMasks.Span[key / 64] & (1L << (key & 63))) != 0;
            }
        }

"#,
        ),
        (
            "            for (int blkIndex = 0; blkIndex < blocks.Length; blkIndex++)\n            {\n                globalDefs",
            "            // First pass,",
            r#"            int stride = (keys + 63) / 64;
            long[] masks = new long[checked(blocks.Length * stride)];
            for (int i = 0; i < blocks.Length; i++)
                globalDefs[i] = new DefMap(masks.AsMemory(i * stride, stride));

"#,
        ),
        (
            "                    dfPhiBlocks.Enqueue(block);",
            "            // Second pass,",
            r#"                    masks[block.Index * stride + key / 64] |= 1L << (key & 63);
                }

                localDefs.Clear();
            }

            PlacePhis(blocks, masks);

"#,
        ),
    ] {
        let from = source.find(start).context("Missing SSA pass start")?;
        let to = source.find(end).context("Missing SSA pass end")?;
        ensure!(from < to, "Unexpected SSA pass layout");
        source.replace_range(from..to, replacement);
    }
    let pos = source
        .find("        public static void Rename(")
        .context("Missing SSA rename")?;
    source.insert_str(pos, BRIDGE);
    fs::write(path, source)?;
    Ok(())
}
