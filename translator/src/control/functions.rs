// SPDX-License-Identifier: MIT
//! Function IDs and Maxwell fragment interlock recognition. Adapted from
//! Ryujinx.Graphics.Shader/Translation/{FunctionMatch,Translator}.cs.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

use crate::{
    decode_native::Function,
    matchers::{self, Instruction, MAX_NODES},
};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Target {
    Function(i32),
    // The index selects the lowering in the Maxwell CAL plan.
    Helper(u8),
}

pub(super) struct Functions<'a> {
    pub order: Vec<&'a Function>,
    pub targets: HashMap<u64, Target>,
}

impl<'a> Functions<'a> {
    pub fn new(decoded: &'a [Function], ampere: bool, ray: bool) -> Self {
        let helpers = if ampere || decoded.len() < 2 {
            Vec::new()
        } else {
            interlocks(decoded)
        };
        let mut targets = HashMap::with_capacity(decoded.len());
        let mut order = Vec::with_capacity(decoded.len());
        for (i, function) in decoded.iter().enumerate() {
            match helpers.get(i).copied().unwrap_or(0) {
                0 => order.push(function),
                kind => {
                    targets.insert(function.address, Target::Helper(kind));
                }
            }
        }
        // Function 0 belongs to the synthetic driver for a ray pipeline.
        order.sort_unstable_by_key(|f| f.address);
        for (id, function) in order.iter().enumerate() {
            targets.insert(
                function.address,
                Target::Function(id as i32 + i32::from(ray)),
            );
        }
        Self { order, targets }
    }
}

// The helper matcher only consumes short functions. Like the decoder, count
// an extra label node at each merge, and discard the entire row group when
// the pattern cannot fit. Do this before assigning IDs to user functions.
fn interlocks(decoded: &[Function]) -> Vec<u8> {
    let mut rows = Vec::new();
    let mut functions = Vec::with_capacity(decoded.len());
    for (index, f) in decoded.iter().enumerate() {
        let start = rows.len();
        for b in &f.blocks {
            let merged = b.predecessors.len() > 1;
            if rows.len() - start + b.ops.len() + usize::from(merged) > MAX_NODES {
                rows.truncate(start);
                break;
            }
            if merged {
                rows.push(Instruction {
                    address: b.address,
                    label: 1,
                    ..Default::default()
                });
            }
            rows.extend(b.ops.iter().map(|op| Instruction {
                raw: op.lo,
                address: op.pc,
                props: op.props,
                name: op.name,
                label: 0,
            }));
        }
        let last = f.blocks.first().and_then(|b| b.ops.last());
        functions.push(matchers::Function {
            address: f.address,
            target: last.map_or(0, |op| op.target()),
            end: rows.len() as i32,
            main: u8::from(index == 0),
            first_call: u8::from(last.is_some_and(|op| op.row == 21)),
            ..Default::default()
        });
    }
    if matchers::classify(&mut functions, &rows) == 0 {
        return Vec::new();
    }

    // Replacing an interlock call with FSI Begin/End removes the call
    // to its warp helper. Keep the helper if it still has another caller.
    let mut kinds: Vec<u8> = functions.iter().map(|f| f.result).collect();
    for (i, f) in decoded.iter().enumerate() {
        if !f.callers.is_empty()
            && f.callers.iter().all(|&j| {
                let caller = &functions[j];
                caller.result > 1 && caller.target == f.address
            })
        {
            kinds[i] = 1;
        }
    }
    kinds
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode_native::{Block, Op};

    #[test]
    fn stable_ids_follow_address_order_and_reserve_driver() {
        for seed in 0..256 {
            let mut functions: Vec<_> = (0..=seed % 57)
                .map(|i| Function {
                    address: i * 0x1000 + 16 * seed,
                    blocks: vec![Block {
                        ops: vec![Op::default(); (seed % 25) as usize],
                        ..Default::default()
                    }],
                    ..Default::default()
                })
                .collect();
            let offset = seed as usize % functions.len();
            functions.rotate_left(offset);
            for (ampere, ray) in [(false, false), (true, false), (true, true)] {
                let table = Functions::new(&functions, ampere, ray);
                assert_eq!(table.targets.len(), functions.len());
                for (index, f) in table.order.iter().enumerate() {
                    assert_eq!(f.address, index as u64 * 0x1000 + 16 * seed);
                    assert_eq!(
                        table.targets[&f.address],
                        Target::Function(index as i32 + i32::from(ray))
                    );
                }
            }
        }
    }
}
