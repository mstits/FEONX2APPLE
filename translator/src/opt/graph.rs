// SPDX-License-Identifier: MIT
//! Linear shader IR control flow and SSA. Adapted from the Ryujinx
//! ControlFlowGraph, Ssa, BranchElimination and PhiFunctions passes.
//! Copyright (c) Ryujinx Team and Contributors and 2026 seedds.
use super::*;

#[derive(Default, Debug)]
pub(crate) struct Block {
    pub start: usize,
    pub end: usize,
    pub pred: Vec<usize>,
    pub next: Option<usize>,
    pub branch: Option<usize>,
    pub dom: usize,
    frontier: Vec<usize>,
}

#[derive(Default, Debug)]
pub(crate) struct Graph {
    pub blocks: Vec<Block>,
    pub index: Vec<usize>,
    pub postorder: Vec<usize>,
}

fn branch(op: i32) -> bool {
    matches!(op, op::BRANCH | op::BRANCH_IF_TRUE | op::BRANCH_IF_FALSE)
}

fn split(op: i32) -> bool {
    branch(op) || matches!(op, op::DISCARD | op::RETURN)
}

fn label(inst: &Inst) -> Result<V> {
    match inst.dst.first() {
        Some(&v @ V::Label(_)) => Ok(v),
        _ => bail!("Missing label for shader opcode {}", inst.op),
    }
}

impl Graph {
    /// Keep even empty labelled blocks. A block's half-open instruction range
    /// includes its label. Edges enter each join in predecessor order, with
    /// fallthrough first if both edges originate in the same block.
    pub(crate) fn new(code: &[Inst]) -> Result<Self> {
        let mut g = Self::default();
        if code.is_empty() {
            return Ok(g);
        }
        let mut labels = HashMap::new();
        let mut boundary = true;
        g.index.reserve(code.len());
        for (i, inst) in code.iter().enumerate() {
            if inst.op == op::MARK_LABEL {
                let name = label(inst)?;
                ensure!(
                    labels.insert(name, g.blocks.len()).is_none(),
                    "Duplicate shader label {name:?}"
                );
                boundary = true;
            }
            if boundary {
                g.blocks.push(Block {
                    start: i,
                    ..Block::default()
                });
            }
            g.index.push(g.blocks.len() - 1);
            boundary = split(inst.op);
        }
        let n = g.blocks.len();
        let mut edges = Vec::with_capacity(n);
        for i in 0..n {
            let end = g.blocks.get(i + 1).map_or(code.len(), |b| b.start);
            let last = &code[end - 1];
            let next = (i + 1 < n && !matches!(last.op, op::BRANCH | op::DISCARD | op::RETURN))
                .then_some(i + 1);
            let jump = if branch(last.op) {
                let id = label(last)?;
                Some(
                    *labels
                        .get(&id)
                        .ok_or_else(|| anyhow!("Missing shader branch target {id:?}"))?,
                )
            } else {
                None
            };
            let block = &mut g.blocks[i];
            block.end = end;
            block.next = next;
            block.branch = jump;
            edges.push([next, jump].map(|x| x.map_or(u32::MAX, |k| k as u32)));
            for pred in [next, jump].into_iter().flatten() {
                g.blocks[pred].pred.push(i);
            }
        }
        if n == 1 {
            g.postorder.push(0);
            return Ok(g);
        }
        let mut out = vec![0i32; n * 4];
        loop {
            let capacity = i32::try_from(out.len())?;
            // SAFETY: the edge and output vectors have disjoint allocations
            // of these lengths. Every i32 bit pattern is a valid result.
            let len = unsafe {
                crate::optimizer::feo_ryu_analyze_cfg(
                    edges.as_ptr(),
                    n as i32,
                    1,
                    out.as_mut_ptr().cast(),
                    capacity,
                )
            };
            ensure!(len > 0, "Invalid shader control-flow graph");
            out.resize(len as usize, 0);
            if len <= capacity {
                break;
            }
        }
        for (block, &dom) in g.blocks.iter_mut().zip(&out) {
            block.dom = dom as usize;
        }
        let (order, frontier) = out[n + 1..].split_at(out[n] as usize);
        g.postorder.extend(order.iter().map(|&v| v as usize));
        for &[owner, join] in frontier.as_chunks::<2>().0 {
            g.blocks[owner as usize].frontier.push(join as usize);
        }
        Ok(g)
    }
}

/// Give each fallthrough block a stable identity so phi operands survive
/// insertion and deletion of instructions by the memory and texture passes.
fn normalize(ctx: &mut Context, code: &mut Vec<Inst>) -> Result<Graph> {
    if let Some(entry) = code.first().filter(|op| op.op == op::MARK_LABEL) {
        let id = label(entry)?;
        if code
            .iter()
            .any(|inst| branch(inst.op) && inst.dst.first() == Some(&id))
        {
            code.insert(0, Inst::new(op::MARK_LABEL, [ctx.label()], []));
        }
    }
    let graph = Graph::new(code)?;
    if graph
        .blocks
        .iter()
        .all(|b| b.dom != usize::MAX && code[b.start].op == op::MARK_LABEL)
    {
        return Ok(graph);
    }
    let mut result = Vec::with_capacity(code.len() + graph.blocks.len());
    for (i, inst) in code.drain(..).enumerate() {
        let block = &graph.blocks[graph.index[i]];
        if block.dom != usize::MAX {
            if i == block.start && inst.op != op::MARK_LABEL {
                result.push(Inst::new(op::MARK_LABEL, [ctx.label()], []));
            }
            result.push(inst);
        }
    }
    *code = result;
    Graph::new(code)
}

fn promote(ctx: &mut Context, code: &mut Vec<Inst>) -> Result<()> {
    let graph = normalize(ctx, code)?;
    let mut input = Vec::new();
    let mut sites = Vec::new();
    for b in &graph.blocks {
        input.push(b.dom as u32);
        for items in [&b.pred, &b.frontier] {
            input.push(items.len() as u32);
            input.extend(items.iter().map(|&id| id as u32));
        }
        let pos = input.len();
        input.push(0);
        for (offset, inst) in code[b.start..b.end].iter().enumerate() {
            for (write, operands) in [(false, &inst.src), (true, &inst.dst)] {
                for (slot, &value) in operands.iter().enumerate() {
                    if let V::Reg(index, bank) = value {
                        sites.push((b.start + offset, write, slot));
                        input.push(((bank << 24 | index) as u32) | (u32::from(write) << 31));
                    }
                }
            }
        }
        input[pos] = (input.len() - pos - 1) as u32;
    }
    if sites.is_empty() {
        return Ok(());
    }
    let words = crate::ssa_defs::renames(&input, graph.blocks.len())
        .ok_or_else(|| anyhow!("Invalid SSA register graph"))?;
    let mut locals = vec![V::Undef; words[0] as usize];
    let mut phis = HashMap::new();
    let mut heads = vec![Vec::new(); graph.blocks.len()];
    let mut rest = &words[1..];
    while let [action, arg, tail @ ..] = rest {
        rest = tail;
        match *action {
            -1 => {
                let block = *arg as usize;
                let id = rest[0] as usize;
                rest = &rest[1..];
                locals[id] = ctx.local();
                phis.insert(id, (block, heads[block].len()));
                heads[block].push(Inst::new(PHI, [locals[id]], []));
            }
            -2 => {
                // The planner reports the dominating producer block. Our
                // inline phis use the actual incoming edge, including cases
                // where distinct edges carry the very same definition.
                let value = rest[1];
                rest = &rest[2..];
                let (block, offset) = phis[&(*arg as usize)];
                let phi = &mut heads[block][offset];
                let from = graph.blocks[block].pred[phi.src.len()];
                phi.phi.push(label(&code[graph.blocks[from].start])?);
                phi.src.push(if value < 0 {
                    V::Undef
                } else {
                    locals[value as usize]
                });
            }
            site => {
                let (index, write, slot) = sites[site as usize];
                if write {
                    let dst = ctx.local();
                    locals[*arg as usize] = dst;
                    code[index].dst[slot] = dst;
                } else {
                    code[index].src[slot] = if *arg < 0 {
                        V::Undef
                    } else {
                        locals[*arg as usize]
                    };
                }
            }
        }
    }
    if !phis.is_empty() {
        let mut out = Vec::with_capacity(code.len() + phis.len());
        for (i, inst) in code.drain(..).enumerate() {
            out.push(inst);
            let b = graph.index[i];
            if graph.blocks[b].start == i {
                out.append(&mut heads[b]);
            }
        }
        *code = out;
    }
    Ok(())
}

pub(crate) fn ssa(ctx: &mut Context) -> Result<()> {
    for index in 0..ctx.functions.len() {
        let mut code = std::mem::take(&mut ctx.functions[index].ops);
        promote(ctx, &mut code)?;
        ctx.functions[index].ops = code;
    }
    Ok(())
}

/// Use a separate temporary for each merge. All inputs are saved before
/// any destinations are overwritten, including swaps on a loop back-edge.
pub(super) fn remove_phis(ctx: &mut Context, code: &mut Vec<Inst>) -> Result<()> {
    if !code.iter().any(|inst| inst.op == PHI) {
        return Ok(());
    }
    let graph = Graph::new(code)?;
    let mut copies: HashMap<usize, Vec<Inst>> = HashMap::new();
    let labels = graph
        .blocks
        .iter()
        .filter_map(|b| {
            let index = b.end - usize::from(split(code[b.end - 1].op));
            label(&code[b.start]).ok().map(|l| (l, index))
        })
        .collect::<HashMap<_, _>>();
    for inst in &mut *code {
        if inst.op != PHI {
            continue;
        }
        ensure!(
            inst.src.len() == inst.phi.len(),
            "Inconsistent phi source count"
        );
        let temp = ctx.local();
        for (&src, from) in inst.src.iter().zip(&inst.phi) {
            let &index = labels
                .get(from)
                .ok_or_else(|| anyhow!("Missing phi predecessor {from:?}"))?;
            copies
                .entry(index)
                .or_default()
                .push(Inst::new(op::COPY, [temp], [src]));
        }
        *inst = Inst::new(op::COPY, std::mem::take(&mut inst.dst), [temp]);
    }
    let len = code.len();
    let mut out = Vec::with_capacity(len + copies.len());
    for (i, inst) in code.drain(..).enumerate() {
        if let Some(mut assignments) = copies.remove(&i) {
            out.append(&mut assignments);
        }
        out.push(inst);
    }
    if let Some(mut assignments) = copies.remove(&len) {
        out.append(&mut assignments);
    }
    ensure!(copies.is_empty(), "Invalid merge placement");
    *code = out;
    Ok(())
}

/// A conditional jump can be removed when falling through reaches the
/// same block with the same values at every live merge.
fn redundant(code: &[Inst], graph: &Graph, b: &Block) -> bool {
    let (Some(mut next), Some(target)) = (b.next, b.branch) else {
        return false;
    };
    if next == target {
        return true;
    }
    loop {
        let path = &graph.blocks[next];
        if code[path.start].op != op::MARK_LABEL {
            return false;
        }
        let destination = match &code[path.start + 1..path.end] {
            [] => path.next,
            [jump] if jump.op == op::BRANCH => path.branch,
            _ => return false,
        };
        if destination == Some(target) {
            let join = &graph.blocks[target];
            let Ok(incoming) = label(&code[b.start]) else {
                return false;
            };
            let Ok(other) = label(&code[path.start]) else {
                return false;
            };
            return code[join.start..join.end]
                .iter()
                .filter(|inst| inst.op == PHI)
                .all(|phi| {
                    let at = |name| {
                        phi.phi
                            .iter()
                            .position(|&v| v == name)
                            .and_then(|i| phi.src.get(i))
                    };
                    at(incoming).is_some() && at(incoming) == at(other)
                });
        }
        if destination != path.next || destination.is_none() {
            return false;
        }
        next += 1;
    }
}

/// Fold guards before deleting unreachable blocks. Each phi is filtered by
/// surviving predecessor labels, so a dead back-edge never keeps a definition.
pub(super) fn prune(code: &mut Vec<Inst>) -> Result<bool> {
    if !code.iter().any(|inst| branch(inst.op)) {
        return Ok(false);
    }
    let graph = Graph::new(code)?;
    let mut drop = vec![false; code.len()];
    let mut changed = false;
    for (i, b) in graph.blocks.iter().enumerate() {
        let j = b.end - 1;
        let last = &code[j];
        if !branch(last.op) {
            continue;
        }
        let take = if last.op == op::BRANCH {
            Some(true)
        } else {
            last.src
                .first()
                .and_then(|v| v.constant())
                .map(|x| (x != 0) == (last.op == op::BRANCH_IF_TRUE))
        };
        if take == Some(false)
            || b.branch == Some(i + 1)
            || (take.is_none() && redundant(code, &graph, b))
        {
            drop[j] = true;
            changed = true;
        } else if take == Some(true) && last.op != op::BRANCH {
            code[j].op = op::BRANCH;
            code[j].src.clear();
            changed = true;
        }
    }
    if !changed {
        return Ok(false);
    }
    let mut keep = drop.into_iter();
    code.retain(|_| !keep.next().unwrap());
    let graph = Graph::new(code)?;
    let mut retain = vec![true; code.len()];
    for b in &graph.blocks {
        if b.dom == usize::MAX {
            retain[b.start..b.end].fill(false);
            continue;
        }
        if !code[b.start..b.end].iter().any(|inst| inst.op == PHI) {
            continue;
        }
        let incoming = b
            .pred
            .iter()
            .map(|&pred| &graph.blocks[pred])
            .filter(|pred| pred.dom != usize::MAX)
            .map(|pred| label(&code[pred.start]))
            .collect::<Result<Vec<_>>>()?;
        for inst in code[b.start..b.end]
            .iter_mut()
            .filter(|inst| inst.op == PHI)
        {
            if inst.phi == incoming {
                continue;
            }
            inst.src = incoming
                .iter()
                .map(|name| {
                    inst.phi
                        .iter()
                        .position(|v| v == name)
                        .and_then(|i| inst.src.get(i).copied())
                        .ok_or_else(|| anyhow!("Missing value for surviving shader edge {name:?}"))
                })
                .collect::<Result<_>>()?;
            inst.phi.clone_from(&incoming);
        }
    }
    let mut keep = retain.into_iter();
    code.retain(|_| keep.next().unwrap());
    Ok(true)
}
