//! Batch the disposable translator's control-flow analysis by graph.
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const BRIDGE: &str = r#"using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using System;
using System.Runtime.InteropServices;

namespace Ryujinx.Graphics.Shader.Translation
{
    static class Dominance
    {
        [DllImport("feo_ryu", EntryPoint = "feo_ryu_analyze_cfg")]
        static extern int AnalyzeGraph(ref int edges, int count, int full, ref int output, int capacity);

        // Initial SSA construction needs all three results. Branch pruning
        // only needs new dominators and must leave the old frontiers alone.
        public static BasicBlock[] Analyze(BasicBlock[] blocks, bool full)
        {
            int n = blocks.Length;
            // Dominators, count, postorder and room for three frontier pairs per block.
            int words = full ? checked(8 * n + 1) : n;
            Span<int> edges = n <= 64 ? stackalloc int[2 * n] : new int[checked(2 * n)];
            Span<int> output = n <= 64 ? stackalloc int[words] : new int[words];
            for (int i = 0; i < n; i++)
            {
                edges[2 * i] = blocks[i].Next?.Index ?? -1;
                edges[2 * i + 1] = blocks[i].Branch?.Index ?? -1;
            }

            int used = AnalyzeGraph(ref MemoryMarshal.GetReference(edges), n, full ? 1 : 0,
                                    ref MemoryMarshal.GetReference(output), output.Length);
            // Frontier size is not bounded by the number of edges.
            if (used > output.Length)
            {
                output = new int[used];
                used = AnalyzeGraph(ref MemoryMarshal.GetReference(edges), n, full ? 1 : 0,
                                    ref MemoryMarshal.GetReference(output), output.Length);
            }
            if (used < n || used > output.Length)
                throw new InvalidOperationException("Invalid shader control-flow graph");

            for (int i = 0; i < n; i++)
                blocks[i].ImmediateDominator = output[i] < 0 ? null : blocks[output[i]];

            if (!full) return [];
            int pos = n;
            BasicBlock[] order = new BasicBlock[output[pos++]];
            for (int i = 0; i < order.Length; i++)
                order[i] = blocks[output[pos++]];
            for (; pos < used; pos += 2)
                blocks[output[pos]].DominanceFrontiers.Add(blocks[output[pos + 1]]);
            return order;
        }
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let dir = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader/Translation");
    let dominance = dir.join("Dominance.cs");
    let graph = dir.join("ControlFlowGraph.cs");
    let context = dir.join("TranslatorContext.cs");
    let optimizer = dir.join("Optimizations/Optimizer.cs");
    crate::pinned(
        &dominance,
        "3b27c330cdd5af10db5b027750be66e6a017951b0f0dc5e02e55109ace40a429",
    )?;
    let mut cfg = crate::pinned(
        &graph,
        "a41e3f4e1b3fd45d3afd535f22a16d407c1337370fafc41e73cc407a3753fb2d",
    )?;
    let ctx = crate::pinned(
        &context,
        "d4bd0b0bf3af40a9c87a35aae90a10271c2b1be8f2e8c77983d1eda46a191b09",
    )?;
    let opt = crate::pinned(
        &optimizer,
        "71e64e64de366a916d85dad835478296f3506b3b9e00364592f4d17edc1df656",
    )?;

    // RegisterUsage only edits operations before SSA, never CFG edges.
    let start = cfg
        .find("        public int[] PostOrderMap")
        .context("Missing shader CFG postorder map")?;
    let end = cfg
        .find("        public static ControlFlowGraph Create")
        .context("Missing shader CFG factory")?;
    cfg.replace_range(
        start..end,
        r#"
        private ControlFlowGraph(BasicBlock[] blocks)
        {
            Blocks = blocks;
            PostOrderBlocks = Dominance.Analyze(blocks, full: true);
        }

"#,
    );
    let calls = [
        "Dominance.FindDominators(cfg);",
        "Dominance.FindDominanceFrontiers(cfg.Blocks);",
    ];
    ensure!(
        calls.iter().all(|call| ctx.matches(call).count() == 2),
        "Unexpected SSA dominance call sites"
    );
    let ctx: String = ctx
        .split_inclusive('\n')
        .filter(|line| !calls.contains(&line.trim()))
        .collect();
    // Native analysis starts with fresh state and replaces every parent.
    let refresh = r#"for (int blkIndex = 0; blkIndex < blocks.Length; blkIndex++)
            {
                blocks[blkIndex].ImmediateDominator = null;
            }

            Dominance.FindDominators(new ControlFlowGraph(blocks));"#;
    ensure!(
        opt.matches(refresh).count() == 1,
        "Missing CFG refresh after pruning"
    );
    let opt = opt.replace(refresh, "Dominance.Analyze(blocks, full: false);");

    fs::write(dominance, BRIDGE)?;
    fs::write(graph, cfg)?;
    fs::write(context, ctx)?;
    fs::write(optimizer, opt)?;
    Ok(())
}
