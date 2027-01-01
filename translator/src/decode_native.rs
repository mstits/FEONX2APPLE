// SPDX-License-Identifier: MIT
//! Decode Maxwell and Ampere shader images into the same ordered control-flow
//! graph. Adapted from Ryujinx.Graphics.Shader/Decoders and InstEmitAmpere.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

use crate::{
    amp_decode, amp_table, decode_cfg,
    decode_graph::Scan,
    decode_table,
    dispatch_roots::{CALLBACKS, MAXWELL},
};
use anyhow::{Result, anyhow, ensure};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Op {
    pub pc: u64,
    pub lo: u64,
    pub hi: u64,
    pub row: u16,
    pub name: u8,
    pub props: u16,
    pub emitter: &'static str,
    pub pred: i32,
    pub inverted: bool,
    pub ampere: bool,
    pub has_uniform_guard: bool,
}

impl Op {
    fn maxwell(op: &decode_cfg::Op) -> Self {
        Self {
            pc: op.pc,
            lo: op.raw,
            row: op.row,
            name: op.name,
            props: op.props,
            emitter: CALLBACKS[MAXWELL[op.row as usize] as usize].0,
            pred: (op.raw >> 16) as i32 & 7,
            inverted: op.raw & (1 << 19) != 0,
            ..Self::default()
        }
    }

    fn ampere(pc: u64, raw: amp_decode::Op) -> Self {
        let lo = raw.0 as u64;
        let slot = amp_table::DISPATCH.slots[(lo & 0xfff) as usize];
        let row = slot & 255;
        let meta = amp_table::DISPATCH.metadata[row as usize];
        Self {
            pc,
            lo,
            hi: (raw.0 >> 64) as u64,
            row,
            name: meta as u8,
            props: (meta >> 8) as u16,
            emitter: CALLBACKS[(meta >> 24) as usize].0,
            pred: (lo >> 12) as i32 & 7,
            inverted: lo & (1 << 15) != 0,
            ampere: true,
            has_uniform_guard: slot & amp_table::GUARD != 0,
        }
    }

    pub(crate) fn reads_constant_bank(self) -> bool {
        self.ampere && amp_table::DISPATCH.slots[(self.lo & 0xfff) as usize] & amp_table::BANK != 0
    }

    pub(crate) fn target(self) -> u64 {
        if self.ampere {
            let raw = amp_decode::Op(u128::from(self.lo) | u128::from(self.hi) << 64);
            self.pc.wrapping_add(16).wrapping_add_signed(raw.offset())
        } else {
            decode_cfg::target(self.pc, self.lo)
        }
    }

    pub(crate) fn name_str(self) -> &'static str {
        decode_table::Name::as_str(self.name)
    }

    pub(crate) fn plan_input(self) -> [u64; 3] {
        let row = if self.ampere {
            u64::MAX
        } else {
            u64::from(self.row)
        };
        [row, self.lo, self.hi]
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Block {
    pub address: u64,
    pub end: u64,
    pub falls_through: bool,
    pub ops: Vec<Op>,
    // Byte addresses preserve distinct parallel edges and their order.
    pub predecessors: Vec<u64>,
    pub successors: Vec<u64>,
    // (push PC, ID at this consumer, branch destination)
    pub sync_targets: Vec<(u64, i32, u64)>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Function {
    pub address: u64,
    pub callers: Vec<usize>,
    pub blocks: Vec<Block>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Decoded {
    pub functions: Vec<Function>,
    pub features: i32,
    pub clip_distances: u8,
    // On Ampere, a discarded CALL graph still enables descriptor indexing
    // but only the final graph marks user attributes as used.
    pub indexing: i32,
    pub usage_indexing: i32,
    // Inputs are component indices; the other three lists are locations.
    pub inputs: Vec<i32>,
    pub outputs: Vec<i32>,
    pub patch_inputs: Vec<i32>,
    pub patch_outputs: Vec<i32>,
    pub cb1_size: i32,
    // Offset in bytes and run length in words for C1 read diagnostics.
    pub missing: Vec<(i32, i32)>,
}

fn maxwell_error(e: decode_cfg::Error) -> anyhow::Error {
    use decode_cfg::Error;
    anyhow!(match e {
        Error::Input => "Invalid Maxwell graph.",
        Error::Split => "Can't split at right block address.",
        Error::Missing => "Index was outside the bounds of the array.",
    })
}

fn ampere_error(e: amp_decode::Error) -> anyhow::Error {
    use amp_decode::Error;
    anyhow!(match e {
        Error::Input => "Invalid Ampere graph.",
        Error::Split => "Can't split at right block address.",
        Error::Address => "An RT instruction address is unaligned or overflowing.",
        Error::Missing => "An RT control-flow path reaches missing or truncated code.",
        Error::Overflow => "An RT direct branch address overflows.",
        Error::Alignment => "An RT direct branch target is unaligned.",
        Error::Entries => "RT decoding needs aligned native entry points.",
    })
}

fn maxwell(image: decode_cfg::Image<'_>, scan: &mut Scan<'_>) -> Result<Decoded> {
    let graph = decode_cfg::discover(&image, scan).map_err(maxwell_error)?;
    let mut functions = Vec::with_capacity(graph.keys.len());
    for (address, f) in graph.keys.into_iter().zip(graph.functions) {
        let mut blocks = Vec::with_capacity(f.sorted.len());
        let address_of = |&id: &usize| f.blocks[id].addr;
        for &id in f.sorted.values() {
            let b = &f.blocks[id];
            let ops = b.ops.iter().map(Op::maxwell).collect();
            let mut sync_targets = Vec::with_capacity(b.links.len());
            for &link in &b.links {
                let (pc, consumer) = f.links[link];
                debug_assert_eq!(id, consumer);
                let push = image.op(pc).map_err(maxwell_error)?;
                sync_targets.push((pc, sync_targets.len() as i32, push.target()));
            }
            blocks.push(Block {
                address: b.addr,
                end: b.end,
                falls_through: b.has_next(),
                ops,
                predecessors: b.pred.iter().map(address_of).collect(),
                successors: b.succ.iter().map(address_of).collect(),
                sync_targets,
            });
        }
        functions.push(Function {
            address,
            callers: f.callers,
            blocks,
        });
    }
    Ok(Decoded {
        functions,
        cb1_size: graph.reads.size as i32,
        missing: graph
            .reads
            .misses
            .into_iter()
            .map(|(offset, count)| (offset as i32, count as i32))
            .collect(),
        ..Decoded::default()
    })
}

fn ampere(image: amp_decode::Image<'_>, entries: &[u64], scan: &mut Scan<'_>) -> Result<Decoded> {
    let graph = amp_decode::discover(&image, entries, scan).map_err(ampere_error)?;
    let mut functions = Vec::with_capacity(graph.keys.len());
    for (address, f) in graph.keys.into_iter().zip(graph.functions) {
        let mut blocks = Vec::with_capacity(f.sorted.len());
        let address_of = |&id: &usize| f.nodes[id].addr;
        for &id in f.sorted.values() {
            let b = &f.nodes[id];
            // Ampere instructions have no scheduling holes. Check the
            // original span once, then read even unaligned input by value.
            let bytes: &[u8] = if b.count == 0 {
                &[]
            } else {
                let start = image.start.wrapping_add(b.first) as usize;
                image
                    .code
                    .get(start..)
                    .and_then(|rest| rest.get(..b.count * 16))
                    .ok_or_else(|| ampere_error(amp_decode::Error::Missing))?
            };
            let raw = bytes.as_chunks::<16>().0;
            let ops = raw
                .iter()
                .enumerate()
                .map(|(i, &word)| {
                    Op::ampere(
                        b.first.wrapping_add((i * 16) as u64),
                        amp_decode::Op(u128::from_le_bytes(word)),
                    )
                })
                .collect();
            // CALL has logical fallthrough even when it was discovered
            // to be a tail jump with just the jump edge.
            let falls_through = raw.last().is_some_and(|&word| {
                amp_decode::Op(u128::from_le_bytes(word)).falls_through(false)
            });
            blocks.push(Block {
                address: b.addr,
                end: b.end,
                falls_through,
                ops,
                predecessors: b.pred.iter().map(address_of).collect(),
                successors: b.succ.iter().map(address_of).collect(),
                ..Block::default()
            });
        }
        functions.push(Function {
            address,
            callers: f.callers,
            blocks,
        });
    }
    Ok(Decoded {
        functions,
        indexing: i32::from(graph.prior_indexing),
        cb1_size: graph.read as i32,
        ..Decoded::default()
    })
}

fn bit_indices(mut bits: u128) -> Vec<i32> {
    let mut indices = Vec::with_capacity(bits.count_ones() as usize);
    while bits != 0 {
        indices.push(bits.trailing_zeros() as i32);
        bits &= bits - 1;
    }
    indices
}

/// Addresses are relative to the first byte after the program header. RT
/// modules use their native entry addresses instead of the implicit zero.
pub(crate) fn decode(
    code: &[u8],
    start: u64,
    constants: &[u8],
    stage: i32,
    outputs: &[i32],
    is_ampere: bool,
    rt: Option<&[u64]>,
) -> Result<Decoded> {
    let mut scan = Scan {
        stage: stage as u32,
        outputs,
        ..Scan::default()
    };
    let mut decoded = if is_ampere {
        let image = amp_decode::Image {
            code,
            start,
            constants,
            slots: &amp_table::DISPATCH.slots,
            rt: rt.is_some(),
        };
        ampere(image, rt.unwrap_or_default(), &mut scan)?
    } else {
        ensure!(
            rt.is_none(),
            "Ray tracing requires an Ampere compute image."
        );
        let image = decode_cfg::Image {
            code,
            start,
            constants,
            slots: &decode_table::TABLE.slots,
            rows: &decode_table::TABLE.metadata,
        };
        maxwell(image, &mut scan)?
    };
    // Only a static Maxwell jump table may read through the end of C1.
    // Every unavailable word in such a table has an accessor diagnostic.
    debug_assert_eq!(
        (decoded.cb1_size as usize) > constants.len(),
        !decoded.missing.is_empty()
    );
    let usage = scan.usage;
    decoded.features = usage.features as i32;
    decoded.clip_distances = usage.clip;
    decoded.usage_indexing = i32::from(usage.indexed);
    decoded.indexing |= decoded.usage_indexing;
    let [low, high] = usage.inputs;
    decoded.inputs = bit_indices(u128::from(low) | u128::from(high) << 64);
    decoded.outputs = bit_indices(u128::from(usage.outputs));
    decoded.patch_inputs = usage
        .patch_inputs
        .locations()
        .iter()
        .copied()
        .map(i32::from)
        .collect();
    decoded.patch_outputs = usage
        .patch_outputs
        .locations()
        .iter()
        .copied()
        .map(i32::from)
        .collect();
    Ok(decoded)
}

impl Decoded {
    // Indexed reads/writes conservatively include all 16 hardware locations,
    // in addition to the explicit attributes tracked across 32 locations.
    pub(crate) fn input_mask(&self) -> i32 {
        let indexed = i32::from(self.usage_indexing & 1 != 0) * 0xffff;
        self.inputs
            .iter()
            .fold(indexed, |mask, bit| mask | (1 << (bit / 4)))
    }

    pub(crate) fn output_mask(&self) -> i32 {
        let indexed = i32::from(self.usage_indexing & 2 != 0) * 0xffff;
        self.outputs
            .iter()
            .fold(indexed, |mask, slot| mask | (1 << slot))
    }
}

#[cfg(test)]
mod tests;
