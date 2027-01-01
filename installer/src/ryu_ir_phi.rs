// SPDX-License-Identifier: MIT
//! Bind phi cleanup to Rust and share its instruction table for block appends.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

const IR: &str = "dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader/IntermediateRepresentation";

// Only integer IDs cross the boundary. Local identity is by object reference,
// and predecessor membership must not depend on the current block index.
// The bounded scan avoids a dictionary for small joins. Larger joins use
// a single identity lookup per local, even when many sources are removed.
const RETAIN: &str = r#"        [DllImport("feo_ryu", EntryPoint = "feo_ryu_phi_retain")]
        private static extern int Retain(ref int rows, int count);

        public bool RetainBlocks(HashSet<BasicBlock> liveBlocks)
        {
            var sources = CollectionsMarshal.AsSpan(_sources);
            int count = sources.Length;
            if (count == 0 || (count <= liveBlocks.Count && _blocks.IsSubsetOf(liveBlocks))) return false;
            Span<int> rows = count <= 128 ? stackalloc int[count] : new int[count];
            Dictionary<Operand, int> ids = null;
            for (int i = 0; i < count; i++)
            {
                var source = sources[i];
                int id = 0;
                if (source.Operand is { Type: OperandType.LocalVariable } local)
                {
                    if (count <= 32)
                    {
                        int first = 0;
                        while (!ReferenceEquals(sources[first].Operand, local)) first++;
                        id = first + 1;
                    }
                    else
                    {
                        ids ??= new(count, ReferenceEqualityComparer.Instance);
                        ref int slot = ref CollectionsMarshal.GetValueRefOrAddDefault(ids, local, out bool found);
                        if (!found) slot = i + 1;
                        id = slot;
                    }
                }
                rows[i] = liveBlocks.Contains(source.Block) ? id : ~id;
            }

            int kept = Retain(ref rows[0], count);
            if ((uint)kept > count) throw new InvalidOperationException("Invalid phi source IDs");
            for (int i = 0; i < count; i++)
            {
                var source = sources[i];
                if (rows[i] >= 0) sources[rows[i]] = source;
                else
                {
                    _blocks.Remove(source.Block);
                    if (rows[i] == -2) source.Operand.UseOps.Remove(this);
                }
            }
            _sources.RemoveRange(kept, count - kept);
            return kept != count;
        }
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let dir = tree.join(IR);
    pinned(
        &dir.join("Operand.cs"),
        "b9a82b4d57695b7e19d85dc4a119878ceabe7e997e4d54848ad90024bf914507",
    )?;
    let phi = dir.join("PhiNode.cs");
    let phi_source = pinned(
        &phi,
        "013661e3defae525ac2ebadca72b99154203af7ba274767de64251d94c216f81",
    )?;
    let block = dir.join("BasicBlock.cs");
    let block_source = pinned(
        &block,
        "282e347df3155609bf80e5bc612e7988845deeebf96bf2fd52694b6fbbc91eb9",
    )?;

    let (prefix, _) = phi_source
        .split_once("        public bool RetainBlocks(")
        .context("Missing phi predecessor pruning")?;
    // The private wrapper never escapes PhiNode. Keep each pair inline
    // in its list so inserting an edge needs no separate heap object.
    let (header, pairs) = prefix
        .split_once("        private class PhiSource")
        .context("Missing phi source wrapper")?;
    let (_, methods) = pairs
        .split_once("private readonly List<PhiSource> _sources;")
        .context("Missing phi sources")?;
    let methods = methods
        .replace("new PhiSource(block, operand)", "(block, operand)")
        .replace(
            "_sources[index].Operand = source;",
            "_sources[index] = (_sources[index].Block, source);",
        );
    let pairs = "        private readonly List<(BasicBlock Block, Operand Operand)> _sources;";
    let (body, _) = block_source
        .split_once("\n        private static bool IsControlFlowInst(")
        .context("Missing basic block terminator classification")?;
    let body = body.replace(
        "IsControlFlowInst(operation.Inst)",
        "operation.Inst.IsControlFlow()",
    );
    fs::write(
        phi,
        format!("using System.Runtime.InteropServices;\n{header}{pairs}{methods}{RETAIN}"),
    )?;
    fs::write(block, format!("{body}    }}\n}}\n"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires pinned Ryujinx shader IR"]
    fn check_all_phi_inputs_before_rewriting() -> Result<()> {
        let pin = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../engine")
            .join(IR);
        let stage = tempfile::tempdir()?;
        let dir = stage.path().join(IR);
        fs::create_dir_all(&dir)?;
        let files = ["Operand.cs", "PhiNode.cs", "BasicBlock.cs"];
        for name in files {
            fs::copy(pin.join(name), dir.join(name))?;
        }
        for drift in files {
            fs::write(dir.join(drift), "changed")?;
            assert!(apply(stage.path()).is_err());
            fs::copy(pin.join(drift), dir.join(drift))?;
            for name in files {
                assert_eq!(fs::read(pin.join(name))?, fs::read(dir.join(name))?);
            }
        }
        apply(stage.path())?;
        let phi = fs::read_to_string(dir.join("PhiNode.cs"))?;
        assert!(phi.contains("feo_ryu_phi_retain"));
        assert!(!phi.contains("PhiSource") && !phi.contains("RemoveAt("));
        let block = fs::read_to_string(dir.join("BasicBlock.cs"))?;
        assert!(block.contains("operation.Inst.IsControlFlow()"));
        assert!(!block.contains("IsControlFlowInst"));
        Ok(())
    }
}
