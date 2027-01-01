// SPDX-License-Identifier: MIT
//! Form the predicated preamble and def-use edges consumed by FirstStoreHoist
//! directly from the native IR. Leave arbitrary control flow in the tail.
use super::*;
use crate::ir::{Context, Inst, V, op};
use std::collections::HashMap;
use std::ops::Range;

#[derive(Default)]
struct Record {
    kind: i32,
    a: i32,
    b: i32,
    args: Vec<i32>,
    span: Range<usize>,
}

#[derive(Default)]
struct Tree {
    records: Vec<Record>,
    operands: HashMap<V, i32>,
    targets: HashMap<V, usize>,
}

impl Tree {
    fn record(&mut self, kind: i32, a: i32, b: i32, args: Vec<i32>) -> i32 {
        let id = self.records.len() as i32;
        self.records.push(Record {
            kind,
            a,
            b,
            args,
            ..Default::default()
        });
        id
    }

    fn value(&mut self, v: V) -> i32 {
        if let Some(&id) = self.operands.get(&v) {
            return id;
        }
        let (kind, n) = match v {
            V::Const(n) => (CONSTANT, n),
            V::Local(_) => (LOCAL, 0),
            _ => (OPERAND, 0),
        };
        let id = self.record(kind, n, 0, Vec::new());
        self.operands.insert(v, id);
        id
    }

    fn use_value(&mut self, v: V, parent: i32) -> i32 {
        let id = self.value(v);
        let node = &mut self.records[id as usize];
        if node.kind == SINGLE {
            node.args.push(parent);
        }
        id
    }

    fn operation(&mut self, inst: &Inst) -> i32 {
        let kind = match inst.op {
            op::COMMENT | op::MARK_LABEL => COMMENT,
            _ => OP,
        };
        let id = self.record(kind, inst.op, inst.storage, Vec::new());
        self.records[id as usize].args = inst.src.iter().map(|&v| self.use_value(v, id)).collect();
        if let [v @ V::Local(_)] = inst.dst[..] {
            let dst = self.value(v);
            self.record(ASSIGN, dst, id, Vec::new())
        } else {
            id
        }
    }

    fn encode(&mut self, code: &[Inst], binding: i32) -> Option<()> {
        self.record(0, 0, 0, Vec::new());
        let main = self.record(BLOCK, 0, 0, Vec::new());
        let mut counts = HashMap::<V, usize>::new();
        for (i, inst) in code.iter().enumerate() {
            if inst.op == op::MARK_LABEL {
                self.targets.insert(*inst.dst.first()?, i);
            }
            for &dst in &inst.dst {
                if let V::Local(_) = dst {
                    *counts.entry(dst).or_default() += 1;
                }
            }
            if binding >= 0 {
                for &src in &inst.src {
                    if let V::Cbuf(1, word) = src
                        && !self.operands.contains_key(&src)
                    {
                        let args =
                            [binding, 0, word >> 2, word & 3].map(|n| self.value(V::Const(n)));
                        let id = self.record(OP, LOAD, CBUF, args.to_vec());
                        self.operands.insert(src, id);
                    }
                }
            }
        }
        for (v, count) in counts {
            if count == 1 {
                let id = self.value(v);
                self.records[id as usize].kind = SINGLE;
            }
        }
        // In a straight-line preamble a conditional branch skips exactly one
        // body. No branch may enter, or escape through the middle of, a
        // removable body. Retain a record of every other condition for the
        // planner's later-guard veto.
        let mut incoming = vec![0usize; code.len()];
        for inst in code {
            if matches!(
                inst.op,
                op::BRANCH | op::BRANCH_IF_TRUE | op::BRANCH_IF_FALSE
            ) {
                let to = self.targets.get(inst.dst.first()?)?;
                incoming[*to] += 1;
            }
        }
        let mut i = 0;
        while i < code.len() {
            let inst = &code[i];
            if matches!(inst.op, op::BRANCH_IF_FALSE | op::BRANCH_IF_TRUE) {
                let end = self.targets[inst.dst.first()?];
                let id = self.record(BLOCK, IF, 0, Vec::new());
                let mut cond = self.use_value(*inst.src.first()?, id);
                if inst.op == op::BRANCH_IF_TRUE {
                    cond = self.record(OP, LOGICAL_NOT, 0, vec![cond]);
                }
                self.records[id as usize].b = cond;
                let simple = end > i
                    && !code[i + 1..end].iter().enumerate().any(|(j, op)| {
                        incoming[i + 1 + j] != 0
                            || matches!(
                                op.op,
                                op::BRANCH
                                    | op::BRANCH_IF_FALSE
                                    | op::BRANCH_IF_TRUE
                                    | op::RETURN
                                    | op::DISCARD
                            )
                    });
                if simple {
                    let body = code[i + 1..end]
                        .iter()
                        .map(|op| self.operation(op))
                        .collect();
                    self.records[id as usize].args = body;
                    self.records[id as usize].span = i..end;
                    i = end;
                    incoming[end] -= 1;
                } else {
                    // An unstructured edge terminates preamble matching.
                    let stop = self.record(0, 0, 0, Vec::new());
                    self.records[main as usize].args.push(stop);
                    i += 1;
                }
                self.records[main as usize].args.push(id);
            } else {
                let id = if incoming[i] != 0 {
                    self.record(0, 0, 0, Vec::new())
                } else {
                    self.operation(inst)
                };
                self.records[main as usize].args.push(id);
                i += 1;
            }
        }
        Some(())
    }
}

pub(crate) fn extract(ctx: &mut Context) {
    let Some(main) = ctx.functions.first_mut() else {
        return;
    };
    if required(ctx.defs.local) == 0
        || !main
            .ops
            .iter()
            .any(|op| op.op == STORE && op.storage == SSBO)
        || !main
            .ops
            .iter()
            .any(|op| matches!(op.op, op::BRANCH_IF_FALSE | op::BRANCH_IF_TRUE))
    {
        return;
    }
    let binding = ctx.resources.constant_binding(1).unwrap_or(-1);
    let buffers: Vec<_> = ctx
        .resources
        .storage_buffers
        .iter()
        .filter_map(|buffer| {
            let (bank, word) = ctx.resources.storage_descriptor(buffer.binding)?;
            Some([buffer.binding, bank, word])
        })
        .collect();
    if buffers.is_empty() {
        return;
    }
    let mut tree = Tree::default();
    if tree.encode(&main.ops, binding).is_none() {
        return;
    }
    let nodes: Vec<_> = tree
        .records
        .iter()
        .map(|r| Node {
            kind: r.kind,
            a: r.a,
            b: r.b,
            args: &r.args,
        })
        .collect();
    let pass = Pass {
        sizes: ctx.defs.local,
        required: required(ctx.defs.local),
        binding,
        literals: &ctx
            .c1
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(i32::from_le_bytes)
            .collect::<Vec<_>>(),
        buffers: &buffers,
        locals: vec![Local::default(); nodes.len()],
        nodes,
    };
    let mut stores = [[0; 4]; MAX_STORES];
    let Some(n) = pass.plan(&mut stores) else {
        return;
    };
    let mut remove = vec![false; main.ops.len()];
    for &[id, reg, word, value] in &stores[..n] {
        remove[tree.records[id as usize].span.clone()].fill(true);
        ctx.first_stores.push((reg, word, value));
    }
    let mut it = remove.into_iter();
    main.ops.retain(|_| !it.next().unwrap());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::Function;

    #[test]
    fn first_invocation_moves_one_ordered_write_only_when_values_cannot_escape() {
        for i in 0..512 {
            let mut ctx = Context::default();
            ctx.defs.local = [32, 1, 1];
            let binding = ctx.resources.storage(0, 196 + 4 * (i % 16), true).unwrap();
            let gid = ctx.load(INPUT, [V::Const(GLOBAL), V::Const(0)]);
            let test = ctx.add(if i % 2 == 0 { EQ } else { NE }, [gid, V::Const(0)]);
            let label = ctx.label();
            ctx.write(
                if i % 2 == 0 {
                    op::BRANCH_IF_FALSE
                } else {
                    op::BRANCH_IF_TRUE
                },
                [label],
                [test],
            );
            let offset = ctx.add(ADD, [V::Const(i), V::Const(4)]);
            ctx.store(SSBO, [V::Const(binding), V::Const(0), offset, V::Const(!i)]);
            ctx.write(op::MARK_LABEL, [label], []);
            let escapes = i % 4 >= 2;
            if escapes {
                ctx.store(SSBO, [V::Const(binding), V::Const(0), offset, V::Const(i)]);
            }
            ctx.write(op::RETURN, [], []);
            ctx.functions.push(Function {
                ops: std::mem::take(&mut ctx.ops),
                ..Default::default()
            });
            extract(&mut ctx);
            if escapes {
                assert!(ctx.first_stores.is_empty());
                assert_eq!(ctx.functions[0].ops.len(), 8);
            } else {
                assert_eq!(ctx.first_stores, [(i % 16, i + 4, !i)]);
                assert_eq!(ctx.functions[0].ops.len(), 4);
            }
        }
    }
}
