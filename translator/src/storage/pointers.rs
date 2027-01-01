// SPDX-License-Identifier: MIT
//! Record host pointer sources after the producing loads have been lowered.
//! Adapted from Ryujinx.Graphics.Shader GlobalToStorage.PointerBatch.
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.

use super::*;

#[derive(Default)]
pub(super) struct Pointers {
    data: Vec<i32>,
    note_positions: Vec<usize>,
    ids: HashMap<V, i32>,
    values: Vec<(V, usize)>,
}

impl Pointers {
    fn id(&mut self, value: V, depth: usize) -> i32 {
        *self.ids.entry(value).or_insert_with(|| {
            self.values.push((value, depth));
            self.values.len() as i32
        })
    }

    pub fn record(
        &mut self,
        ctx: &mut Context,
        trace: &Trace<'_>,
        edits: &Edits,
        inst: &Inst,
    ) -> Result<()> {
        if ctx.resources.pointer_sites.len() >= 64 || inst.op != op::LOAD {
            return Ok(());
        }
        self.ids.clear();
        self.values.clear();
        let start = self.data.len();
        let lo = self.id(inst.src[0], 0);
        let hi = self.id(inst.src[1], 0);
        self.data.extend([0, lo, hi]);
        let mut has_read = false;
        let mut i = 0;
        while i < self.values.len() {
            let (v, depth) = self.values[i];
            i += 1;
            if let V::Const(word) = v {
                self.data.extend([-2, word]);
                continue;
            }
            let source = if depth < 34 {
                edits.definition(v).or_else(|| trace.defs.producer(v))
            } else {
                None
            };
            let Some(source) = source else {
                self.data.extend([0, 0]);
                continue;
            };
            if source.op == op::LOAD
                && source.storage == kind::STORAGE_BUFFER
                && let &[V::Const(binding), _, word] = source.src.as_slice()
            {
                has_read = true;
                let (bank, offset) = ctx.resources.storage_descriptor(binding).unwrap_or((-1, 0));
                let index = self.id(word, depth + 1);
                self.data.extend([op::LOAD, binding, bank, offset, index]);
            } else if matches!(
                source.op,
                PHI | op::COPY
                    | op::ADD
                    | op::SUBTRACT
                    | op::MULTIPLY
                    | op::SHIFT_LEFT
                    | op::SHIFT_RIGHT_U32
                    | op::BITWISE_AND
                    | op::BITWISE_OR
            ) {
                self.data.extend([source.op, source.src.len() as i32]);
                for &arg in &source.src {
                    let id = self.id(arg, depth + 1);
                    self.data.push(id);
                }
            } else {
                self.data.extend([0, 0]);
            }
        }
        if !has_read {
            self.data.truncate(start);
        } else {
            self.data[start] = self.values.len() as i32;
            // The pin logs a new site immediately after the load that exposed
            // it. Keep that position while analyzing the address graphs in bulk.
            self.note_positions.push(ctx.notes.len());
            if self.data.len() >= 65536 {
                self.flush(ctx)?;
            }
        }
        Ok(())
    }

    pub fn flush(&mut self, ctx: &mut Context) -> Result<()> {
        if self.data.is_empty() {
            return Ok(());
        }
        let sites = &mut ctx.resources.pointer_sites;
        let previous = sites.len();
        gmem_access::visit_pointer_sites(&self.data, |graph, [slot, word, offset]| {
            let key = (slot, word, offset);
            let id = sites.len();
            if id < 64 && !sites.contains(&key) {
                sites.push(key);
                // Earlier insertions in this batch have shifted later notes.
                let position = self.note_positions[graph] + (id - previous);
                ctx.notes.insert(
                    position,
                    format!("translator: gptr site {id}: c{slot}[{word}] +{offset}"),
                );
            }
        })
        .ok_or_else(|| anyhow!("Invalid global pointer site graph"))?;
        self.note_positions.clear();
        self.data.clear();
        Ok(())
    }
}
